//! Experimental LSF + Apptainer (aka Singularity) task execution backend.
//!
//! This experimental backend submits each task as an LSF job which invokes
//! Apptainer to provide the appropriate container environment for the WDL
//! command to execute.

use std::fmt;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt as _;
#[cfg(windows)]
use std::os::windows::process::ExitStatusExt as _;
use std::path::Path;
use std::process::ExitStatus;
use std::process::Stdio;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::Context as _;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use bytesize::ByteSize;
use crankshaft::events::TaskResourceUsage;
use futures::FutureExt;
use futures::future::BoxFuture;
use serde::Deserialize;
use tokio::process::Command;
use tracing::debug;
use tracing::error;
use tracing::trace;
use tracing::warn;

use super::SCHEDULER_COMMAND_TIMEOUT;
use super::TaskExecutionBackend;
use super::hpc::BatchScheduler;
use super::hpc::DEFAULT_MAX_CONCURRENCY;
use super::hpc::DEFAULT_MONITOR_INTERVAL;
use super::hpc::HpcApptainerBackend;
use super::hpc::JobCompletion;
use super::hpc::JobStateKind;
use super::hpc::MonitorState;
use super::hpc::TerminatedJob;
use super::hpc::append_additional_args;
use super::hpc::format_job_name;
use super::output_with_timeout;
use crate::ContainerImageOverrides;
use crate::Object;
use crate::TaskInputs;
use crate::backend::ExecuteTaskRequest;
use crate::backend::TaskExecutionConstraints;
use crate::backend::TaskExecutionResult;
use crate::config::ApptainerConfig;
use crate::config::BackendConfig;
use crate::config::Config;
use crate::config::LsfApptainerBackendConfig;
use crate::v1::requirements;

/// The name of the file which stores the full command used to enqueue the task.
const BSUB_COMMAND_FILE_NAME: &str = "bsub_command";

/// The maximum length of an LSF job name, in *bytes*.
///
/// See <https://www.ibm.com/docs/en/spectrum-lsf/10.1.0?topic=o-j>.
const LSF_JOB_NAME_MAX_LENGTH: usize = 4094;

/// The maximum number of jobs to request per `bjobs` invocation.
const MAX_JOBS_PER_QUERY: usize = 1000;

/// Truncates an LSF job name if the size of the job name exceeds the maximum.
///
/// Note: LSF job names do not need to be unique.
fn truncate_job_name(name: &str) -> &str {
    if name.len() < LSF_JOB_NAME_MAX_LENGTH {
        return name;
    }

    // Find the index of the character that won't fit
    let index = name
        .char_indices()
        .find_map(|(i, c)| {
            if (i + c.len_utf8()) >= LSF_JOB_NAME_MAX_LENGTH {
                Some(i)
            } else {
                None
            }
        })
        .expect("should have index");

    &name[0..index]
}

/// Represents an LSF job state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum JobState {
    /// The job is pending.
    Pending,
    /// The job is running.
    Running,
    /// The job is done (i.e. exited zero).
    Done,
    /// The job is suspended.
    Suspended,
    /// The job exited with a non-zero status.
    Exited,
}

impl JobState {
    /// Determines if the job is in a terminated state.
    fn terminated(&self) -> bool {
        matches!(self, Self::Done | Self::Exited)
    }
}

impl JobStateKind for JobState {
    const SCHEDULER_NAME: &'static str = "LSF";

    fn pending() -> Self {
        Self::Pending
    }

    fn is_running(self) -> bool {
        self == Self::Running
    }

    fn is_terminated(self) -> bool {
        self.terminated()
    }
}

impl fmt::Display for JobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => write!(f, "pending"),
            Self::Running => write!(f, "running"),
            Self::Done => write!(f, "done"),
            Self::Suspended => write!(f, "suspended"),
            Self::Exited => write!(f, "exited"),
        }
    }
}

impl FromStr for JobState {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        // See: https://www.ibm.com/docs/en/spectrum-lsf/10.1.0?topic=execution-about-job-states
        match s {
            "PEND" => Ok(Self::Pending),
            "RUN" => Ok(Self::Running),
            "DONE" => Ok(Self::Done),
            "PSUSP" | "USUSP" | "SSUSP" => Ok(Self::Suspended),
            "EXIT" => Ok(Self::Exited),
            _ => bail!("unknown LSF job state `{s}`"),
        }
    }
}

/// The expected job record structure output by `bjobs`.
#[derive(Default, Deserialize)]
struct JobRecord {
    /// The LSF job id.
    #[serde(rename = "JOBID")]
    job_id: String,
    /// The error message for the record.
    #[serde(default, rename = "ERROR")]
    error: String,
    /// The job state.
    #[serde(default, rename = "STAT")]
    state: String,
    /// The job exit code (may be empty).
    #[serde(default, rename = "EXIT_CODE")]
    exit_code: String,
    /// Why LSF ended the job, such as
    /// `TERM_MEMLIMIT: job killed after reaching LSF memory usage limit` (may
    /// be empty).
    #[serde(default, rename = "EXIT_REASON")]
    exit_reason: String,
    /// The average amount of memory used by the job.
    #[serde(default, rename = "AVG_MEM")]
    avg_memory: String,
    /// The maximum amount of memory used by the job.
    #[serde(default, rename = "MAX_MEM")]
    max_memory: String,
    /// The amount of CPU used time while executing the job.
    #[serde(default, rename = "CPU_USED")]
    cpu_used: String,
    /// CPU user time cost by executing the job.
    #[serde(default, rename = "RU_UTIME")]
    user_cpu_time: String,
    /// CPU system time cost by executing the job.
    #[serde(default, rename = "RU_STIME")]
    system_cpu_time: String,
    /// The hosts executing the job (e.g. `4*hostA:2*hostB`); empty or `-`
    /// until the job is dispatched.
    #[serde(default, rename = "EXEC_HOST")]
    exec_host: String,
}

impl JobRecord {
    /// Gets the code of the reason LSF gave for ending the job, such as
    /// `TERM_MEMLIMIT`, if any.
    ///
    /// LSF reports a code followed by a description; only the code is kept.
    /// Text that does not start with a `TERM_` code is not a termination
    /// reason, and is ignored.
    fn exit_reason(&self) -> Option<&str> {
        let reason = self.exit_reason.trim();
        let end = reason
            .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
            .unwrap_or(reason.len());
        let code = &reason[..end];

        if !code.starts_with("TERM_") {
            if !reason.is_empty() && reason != "-" {
                debug!("ignoring LSF exit reason `{reason}` without a `TERM_` code");
            }
            return None;
        }

        Some(code)
    }

    /// Builds a utilization snapshot from the record's measurement fields.
    ///
    /// Fields that are empty or unparsable contribute nothing to the
    /// snapshot.
    // `TaskResourceUsage` is `#[non_exhaustive]`, which prohibits both struct
    // literal construction and functional update syntax from another crate.
    #[allow(clippy::field_reassign_with_default)]
    fn utilization(&self) -> TaskResourceUsage {
        let mut usage = TaskResourceUsage::default();
        usage.max_memory = parse_lsf_memory(&self.max_memory);
        usage.avg_memory = parse_lsf_memory(&self.avg_memory);
        usage.cpu_time_ms = parse_lsf_seconds(&self.cpu_used);
        usage.user_cpu_time_ms = parse_lsf_seconds(&self.user_cpu_time);
        usage.system_cpu_time_ms = parse_lsf_seconds(&self.system_cpu_time);
        usage
    }
}

/// Parses an LSF `exec_host` value (e.g. `4*hostA:2*hostB`) into ordered,
/// de-duplicated plain hostnames.
///
/// Slot-count prefixes are dropped; empty and `-` values yield no hosts.
/// Entries that still contain `*` once any slot count is dropped are kept
/// as-is, with a warning.
fn parse_lsf_exec_host(value: &str) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for token in value.split(|c: char| c == ':' || c.is_whitespace()) {
        let host = match token.split_once('*') {
            Some((count, host)) if count.chars().all(|c| c.is_ascii_digit()) => host,
            _ => token,
        };
        if host.is_empty() || host == "-" || hosts.iter().any(|h| h == host) {
            continue;
        }
        if host.contains('*') {
            warn!("keeping unrecognized LSF execution host `{host}`");
        }
        hosts.push(host.to_string());
    }
    hosts
}

/// Parses an LSF memory measurement (e.g. `12.5 Gbytes`) into bytes.
///
/// Returns `None` for empty or unrecognized values, since utilization is
/// advisory.
fn parse_lsf_memory(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let amount: f64 = parts.next()?.parse().ok()?;
    let multiplier = match parts.next()? {
        u if u.eq_ignore_ascii_case("bytes") => 1.0,
        u if u.eq_ignore_ascii_case("kbytes") => 1024.0,
        u if u.eq_ignore_ascii_case("mbytes") => 1024.0 * 1024.0,
        u if u.eq_ignore_ascii_case("gbytes") => 1024.0 * 1024.0 * 1024.0,
        u if u.eq_ignore_ascii_case("tbytes") => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        unit => {
            debug!("unrecognized LSF memory unit `{unit}` in `{value}`");
            return None;
        }
    };
    let bytes = amount * multiplier;
    (bytes.is_finite() && bytes >= 0.0).then_some(bytes as u64)
}

/// Parses an LSF CPU time measurement (e.g. `324.00 second(s)` or a bare
/// number of seconds) into milliseconds.
///
/// Returns `None` for empty or unrecognized values, since utilization is
/// advisory.
fn parse_lsf_seconds(value: &str) -> Option<u64> {
    let seconds: f64 = value.split_whitespace().next()?.parse().ok()?;
    let ms = seconds * 1_000.0;
    (ms.is_finite() && ms >= 0.0).then_some(ms as u64)
}

impl MonitorState<JobState> {
    /// Update the jobs based on the current job records.
    fn update_jobs(&mut self, records: Vec<JobRecord>) {
        for record in records {
            let Ok(job_id) = record.job_id.parse() else {
                warn!(
                    "LSF task monitor encountered invalid job identifier `{id}`",
                    id = record.job_id
                );
                continue;
            };

            if !self.contains_job(job_id) {
                // Ignore unknown jobs
                continue;
            }

            if !record.error.is_empty() {
                self.fail_job(
                    job_id,
                    anyhow!(
                        "LSF job `{id}` encountered an error: {error}",
                        id = record.job_id,
                        error = record.error
                    ),
                );
                continue;
            }

            // Report the execution hosts; this must precede the parsing of the
            // job state and the transition of a terminated job below
            self.observe_hosts(job_id, &record.exec_host, |hosts| {
                Some(parse_lsf_exec_host(hosts))
            });

            match record.state.parse::<JobState>() {
                Ok(job_state) => self.transition(job_id, job_state, || {
                    let exit_code = job_exit_code(job_state, &record.exit_code);

                    debug!(
                        "LSF job `{job_id}` has exited with code `{exit_code}`: average memory \
                         `{avg_mem}`, maximum memory `{max_mem}`,  CPU used `{cpu_used}`, user \
                         CPU time `{user_cpu_time}`, system CPU time `{system_cpu_time}`",
                        job_id = record.job_id,
                        avg_mem = record.avg_memory,
                        max_mem = record.max_memory,
                        cpu_used = record.cpu_used,
                        user_cpu_time = record.user_cpu_time,
                        system_cpu_time = record.system_cpu_time
                    );

                    TerminatedJob {
                        completion: JobCompletion {
                            code: exit_code,
                            status: exit_status_from_code(exit_code),
                        },
                        usage: record.utilization(),
                        termination_reason: record.exit_reason().map(str::to_string),
                    }
                }),
                Err(e) => self.fail_job(job_id, e),
            }
        }
    }
}

/// Handles the result of querying job status with `bjobs`.
fn handle_query_result(state: &Mutex<MonitorState<JobState>>, result: Result<Vec<JobRecord>>) {
    match result {
        Ok(records) => state
            .lock()
            .expect("failed to lock state")
            .update_jobs(records),
        Err(error) => {
            error!("failed to query job status using `bjobs`: {error:#}");
        }
    }
}

/// Queries the given jobs in chunks of at most `chunk_size` jobs using `read`,
/// updating the monitor state with the result of each chunk.
///
/// A failed chunk is logged and does not prevent later chunks from being
/// queried.
async fn poll_job_chunks<F, Fut>(
    state: &Mutex<MonitorState<JobState>>,
    job_ids: &[u64],
    chunk_size: usize,
    mut read: F,
) where
    F: FnMut(Vec<u64>) -> Fut,
    Fut: Future<Output = Result<Vec<JobRecord>>>,
{
    for ids in job_ids.chunks(chunk_size) {
        handle_query_result(state, read(ids.to_vec()).await);
    }
}

/// Reads the current job records using `bjobs`.
async fn read_job_records(jobs: Vec<u64>) -> Result<Vec<JobRecord>> {
    /// The expected output of `bjobs`.
    #[derive(Deserialize)]
    struct Output {
        /// The output records.
        #[serde(rename = "RECORDS")]
        records: Vec<JobRecord>,
    }

    let mut command = Command::new("bjobs");
    let mut command = command
        .arg("-json") // JSON output
        .arg("-o") // output specified fields
        .arg(
            "jobid stat exit_code exit_reason max_mem avg_mem cpu_used ru_utime ru_stime exec_host",
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    for id in jobs {
        command = command.arg(id.to_string());
    }

    trace!(
        "spawning `bjobs` to monitor tasks: `{command:?}`",
        command = command.as_std()
    );

    let output = output_with_timeout(command, SCHEDULER_COMMAND_TIMEOUT).await?;
    if !output.status.success() {
        bail!(
            "`bjobs` failed: {status}: {stderr}",
            status = output.status,
            stderr = str::from_utf8(&output.stderr)
                .unwrap_or("<output not UTF-8>")
                .trim()
        );
    }

    Ok(serde_json::from_str::<Output>(
        str::from_utf8(&output.stdout).map_err(|_| anyhow!("`bjobs` output was not UTF-8"))?,
    )
    .context("failed to deserialize `bjobs` output")?
    .records)
}

/// The LSF batch scheduler.
struct LsfScheduler;

impl LsfScheduler {
    /// Builds the submission command without contacting LSF.
    async fn build_bsub_command(
        config: &LsfApptainerBackendConfig,
        request: &ExecuteTaskRequest<'_>,
        command_path: &Path,
    ) -> Result<Command> {
        let mut command = Command::new("bsub");

        // Set the queue to use if specified in configuration
        if let Some(queue) = config.lsf_queue_for_task(request.requirements, request.hints) {
            command.arg("-q").arg(&queue.name);
        }

        // If GPUs are required, pass a basic `-gpu` flag to `bsub`.
        if let Some(gpu) = requirements::gpu(request.inputs, request.requirements, request.hints) {
            command.arg("-gpu").arg(format!("num={gpu}/host"));
        }

        // Add any user-configured extra arguments.
        append_additional_args(&mut command, &config.bsub, request).await?;

        // Format a name for the LSF job; job names do not have to be unique,
        // but we should not truncate the prefix
        let job_name = format_job_name(config.job_name_prefix.as_deref(), request.name);

        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // TODO ACF 2025-09-10: make this configurable; hardcode turning off LSF email spam
            // for now though.
            .env("LSB_JOB_REPORT_MAIL", "N")
            // Set the job name
            .arg("-J")
            .arg(truncate_job_name(&job_name))
            // Send LSF job stdout and stderr streams to these files. Since we redirect the
            // Apptainer invocation's stdio to separate files, this will typically amount to the
            // LSF job report.
            .arg("-oo")
            .arg(request.attempt_dir.join("job.%J.stdout"))
            .arg("-eo")
            .arg(request.attempt_dir.join("job.%J.stderr"))
            // CPU request is rounded up to the nearest whole CPU
            .arg("-R")
            .arg(format!(
                "affinity[cpu({cpu})]",
                cpu = request.constraints.cpu.ceil() as u64
            ))
            // Memory request is specified per job to avoid ambiguity on clusters which may be
            // configured to interpret memory requests as per-core or per-task. We also use an
            // explicit KB unit which LSF appears to interpret as base-2 kibibytes.
            .arg("-R")
            .arg(format!(
                "rusage[mem={memory_kb}KB/job]",
                memory_kb = request.constraints.memory / bytesize::KIB,
            ))
            .arg(command_path);

        Ok(command)
    }
}

impl BatchScheduler for LsfScheduler {
    type Config = LsfApptainerBackendConfig;
    type State = JobState;

    const BACKEND_NAME: &'static str = "lsf_apptainer";
    const CANCEL_PROGRAM: &'static str = "bkill";
    const DISPLAY_NAME: &'static str = "LSF";
    const SUBMIT_COMMAND_FILE: &'static str = BSUB_COMMAND_FILE_NAME;
    const SUBMIT_PROGRAM: &'static str = "bsub";

    fn extract_config(backend: &BackendConfig) -> Result<&Self::Config> {
        backend
            .as_lsf_apptainer()
            .context("configured backend is not LSF Apptainer")
    }

    fn monitor_interval(config: &Self::Config) -> u64 {
        config.interval.unwrap_or(DEFAULT_MONITOR_INTERVAL)
    }

    fn max_concurrency(config: &Self::Config) -> u32 {
        config.max_concurrency.unwrap_or(DEFAULT_MAX_CONCURRENCY)
    }

    fn apptainer_config(config: &Self::Config) -> &ApptainerConfig {
        &config.apptainer
    }

    fn task_resource_limits(
        config: &Self::Config,
        requirements: &Object,
        hints: &Object,
    ) -> Option<(Option<u64>, Option<ByteSize>)> {
        config
            .lsf_queue_for_task(requirements, hints)
            .map(|queue| (queue.max_cpu_per_task, queue.max_memory_per_task))
    }

    fn build_submit_command<'a>(
        config: &'a Self::Config,
        request: &'a ExecuteTaskRequest<'a>,
        command_path: &'a Path,
    ) -> BoxFuture<'a, Result<Command>> {
        Self::build_bsub_command(config, request, command_path).boxed()
    }

    fn parse_job_id(stdout: &str) -> Result<u64> {
        // Parse out the job id from the output, which is surrounded by `<` and
        // `>`
        stdout
            .split(' ')
            .nth(1)
            .and_then(|id| {
                id.trim_start_matches('<')
                    .trim_end_matches('>')
                    .parse()
                    .ok()
            })
            .context("`bsub` output did not contain the job identifier")
    }

    fn build_kill_command(job_id: u64) -> Command {
        let mut command = Command::new("bkill");
        command
            .arg("-C")
            .arg("task was cancelled")
            .arg(job_id.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn poll_jobs<'a>(
        state: &'a Mutex<MonitorState<Self::State>>,
        job_ids: Vec<u64>,
    ) -> BoxFuture<'a, ()> {
        async move {
            // Read the records in chunks using `bjobs` and then update the
            // state
            poll_job_chunks(state, &job_ids, MAX_JOBS_PER_QUERY, read_job_records).await;
        }
        .boxed()
    }
}

/// The experimental LSF + Apptainer backend.
///
/// See the module-level documentation for details.
pub struct LsfApptainerBackend(HpcApptainerBackend<LsfScheduler>);

impl LsfApptainerBackend {
    /// Create a new backend.
    pub async fn new(config: Arc<Config>) -> Result<Self> {
        Ok(Self(HpcApptainerBackend::new(config).await?))
    }
}

impl TaskExecutionBackend for LsfApptainerBackend {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn constraints(
        &self,
        inputs: &TaskInputs,
        requirements: &Object,
        image_overrides: &ContainerImageOverrides,
        hints: &Object,
    ) -> Result<TaskExecutionConstraints> {
        self.0
            .constraints(inputs, requirements, image_overrides, hints)
    }

    fn execute<'a>(
        &'a self,
        request: &'a ExecuteTaskRequest<'a>,
    ) -> BoxFuture<'a, Result<Option<TaskExecutionResult>>> {
        self.0.execute(request)
    }
}

/// Gets the exit code of a terminated LSF job from its `EXIT_CODE` field.
///
/// LSF may leave the field empty for a job in the `EXIT` state, such as one
/// killed before it started. Since `EXIT` means the job did not succeed, a
/// missing, invalid, or zero exit code is reported as exit code 1.
fn job_exit_code(state: JobState, exit_code: &str) -> u8 {
    let parsed = exit_code.trim().parse::<u8>().ok();
    match (state, parsed) {
        (JobState::Exited, None | Some(0)) => 1,
        (_, code) => code.unwrap_or_default(),
    }
}

/// Converts an LSF job exit code into an `ExitStatus`.
///
/// LSF reports only an exit code. Shells report a process terminated by a
/// signal with an exit code of 128 plus the signal number, so a code from 129
/// to 254 is treated as that signal. This is a guess: the job's command may
/// have exited with that code itself.
///
/// Codes 128 and 255 are kept as normal exits, as they map to no signal
/// (128 would be signal 0, and 255 would be signal 127, which `wait(2)`
/// reads as a stopped process).
fn exit_status_from_code(exit_code: u8) -> ExitStatus {
    // See WEXITSTATUS and WTERMSIG from wait(2) to explain the encoding here
    #[cfg(unix)]
    let status = if (129..=254).contains(&exit_code) {
        ExitStatus::from_raw(exit_code as i32 - 128)
    } else {
        ExitStatus::from_raw((exit_code as i32) << 8)
    };

    #[cfg(windows)]
    let status = ExitStatus::from_raw(exit_code as u32);

    status
}

#[cfg(all(test, unix))]
mod command_tests;

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use tokio::sync::oneshot;
    use tokio::sync::oneshot::error::TryRecvError;
    use tracing_test::traced_test;

    use super::*;
    use crate::EngineEvent;
    use crate::Events;

    /// Builds a job record with the given state and execution hosts.
    fn host_record(state: &str, exec_host: &str) -> JobRecord {
        JobRecord {
            job_id: "42".to_string(),
            state: state.to_string(),
            exit_code: "0".to_string(),
            exec_host: exec_host.to_string(),
            ..Default::default()
        }
    }

    /// Drains the engine events, returning the reported `TaskHosts` events.
    fn reported_hosts(
        receiver: &mut tokio::sync::broadcast::Receiver<crate::EngineEvent>,
    ) -> Vec<(String, Vec<String>)> {
        std::iter::from_fn(|| receiver.try_recv().ok())
            .filter_map(|event| match event {
                crate::EngineEvent::TaskHosts { name, hosts } => Some((name, hosts)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn exec_hosts_parse_to_plain_hostnames() {
        assert_eq!(parse_lsf_exec_host("nodeA"), ["nodeA"]);
        assert_eq!(parse_lsf_exec_host("4*nodeA:2*nodeB"), ["nodeA", "nodeB"]);
        assert_eq!(parse_lsf_exec_host("nodeA:nodeA:nodeB"), ["nodeA", "nodeB"]);
        assert!(parse_lsf_exec_host("").is_empty());
        assert!(parse_lsf_exec_host("-").is_empty());
    }

    #[test]
    fn hosts_are_reported_once_when_the_job_starts() {
        let events = Events::default().with_engine(10);
        let mut receiver = events.subscribe_engine().unwrap();
        let mut state = MonitorState::default();
        let (completed_tx, _completed_rx) = oneshot::channel();
        state.add_job(42, 0, "task-0", &events, completed_tx);

        state.update_jobs(vec![host_record("PEND", "")]);
        assert!(reported_hosts(&mut receiver).is_empty());

        state.update_jobs(vec![host_record("RUN", "2*node07")]);
        state.update_jobs(vec![host_record("RUN", "2*node07")]);
        state.update_jobs(vec![host_record("DONE", "2*node07")]);
        assert_eq!(
            reported_hosts(&mut receiver),
            [("task-0".to_string(), vec!["node07".to_string()])]
        );
    }

    #[test]
    fn hosts_are_reported_for_jobs_first_seen_terminated() {
        let events = Events::default().with_engine(10);
        let mut receiver = events.subscribe_engine().unwrap();
        let mut state = MonitorState::default();
        let (completed_tx, _completed_rx) = oneshot::channel();
        state.add_job(42, 0, "task-0", &events, completed_tx);

        state.update_jobs(vec![host_record("DONE", "node09")]);
        assert_eq!(
            reported_hosts(&mut receiver),
            [("task-0".to_string(), vec!["node09".to_string()])]
        );
    }

    #[test]
    fn hosts_are_reported_again_when_a_requeued_job_moves() {
        let events = Events::default().with_engine(10);
        let mut receiver = events.subscribe_engine().unwrap();
        let mut state = MonitorState::default();
        let (completed_tx, _completed_rx) = oneshot::channel();
        state.add_job(42, 0, "task-0", &events, completed_tx);

        // A requeue keeps the job ID; the job is redispatched elsewhere, and
        // the host it left is kept, as it may be the one at fault
        state.update_jobs(vec![host_record("RUN", "node03")]);
        state.update_jobs(vec![host_record("PEND", "")]);
        state.update_jobs(vec![host_record("RUN", "node11")]);
        state.update_jobs(vec![host_record("RUN", "node11")]);
        state.update_jobs(vec![host_record("PEND", "")]);
        state.update_jobs(vec![host_record("RUN", "node03")]);
        assert_eq!(
            reported_hosts(&mut receiver),
            [
                ("task-0".to_string(), vec!["node03".to_string()]),
                (
                    "task-0".to_string(),
                    vec!["node03".to_string(), "node11".to_string()]
                ),
            ]
        );
    }

    #[test]
    #[traced_test]
    fn unrecognized_exec_hosts_are_kept_and_warned_about_once() {
        assert_eq!(parse_lsf_exec_host("-*nodeA:2*nodeB"), ["-*nodeA", "nodeB"]);

        let events = Events::default().with_engine(10);
        let mut receiver = events.subscribe_engine().unwrap();
        let mut state = MonitorState::default();
        let (completed_tx, _completed_rx) = oneshot::channel();
        state.add_job(42, 0, "task-0", &events, completed_tx);

        state.update_jobs(vec![host_record("RUN", "x*nodeC")]);
        state.update_jobs(vec![host_record("RUN", "x*nodeC")]);
        assert_eq!(
            reported_hosts(&mut receiver),
            [("task-0".to_string(), vec!["x*nodeC".to_string()])]
        );
        logs_assert(|lines: &[&str]| {
            match lines
                .iter()
                .filter(|line| line.contains("unrecognized LSF execution host `x*nodeC`"))
                .count()
            {
                1 => Ok(()),
                n => Err(format!("expected one warning, found {n}")),
            }
        });
    }

    #[test]
    #[traced_test]
    fn monitor_continues_after_bjobs_error() {
        let mut state = MonitorState::default();
        let (completed_tx, mut completed_rx) = oneshot::channel();
        state.add_job(42, 0, "task", &Events::default(), completed_tx);
        let state = Mutex::new(state);

        handle_query_result(
            &state,
            Err(anyhow!("Permission denied (os error 13)")
                .context("failed to spawn `bjobs` command")),
        );

        assert!(matches!(completed_rx.try_recv(), Err(TryRecvError::Empty)));
        assert!(state.lock().expect("failed to lock state").contains_job(42));
        assert!(logs_contain(
            "failed to query job status using `bjobs`: failed to spawn `bjobs` command: \
             Permission denied (os error 13)"
        ));

        handle_query_result(
            &state,
            Ok(vec![JobRecord {
                job_id: "42".to_string(),
                state: "DONE".to_string(),
                exit_code: "0".to_string(),
                ..Default::default()
            }]),
        );

        assert_eq!(
            completed_rx
                .try_recv()
                .expect("job should be completed")
                .expect("job should complete successfully")
                .code,
            0
        );
    }

    #[test]
    fn hosts_are_reported_before_an_invalid_state_fails_the_job() {
        let events = Events::default().with_engine(10);
        let mut receiver = events.subscribe_engine().unwrap();
        let mut state = MonitorState::default();
        let (completed_tx, mut completed_rx) = oneshot::channel();
        state.add_job(42, 0, "task-0", &events, completed_tx);

        state.update_jobs(vec![host_record("BOGUS", "node05")]);
        assert!(!state.contains_job(42));
        assert_eq!(
            reported_hosts(&mut receiver),
            [("task-0".to_string(), vec!["node05".to_string()])]
        );
        assert_eq!(
            completed_rx
                .try_recv()
                .unwrap()
                .expect_err("job should have failed")
                .to_string(),
            "unknown LSF job state `BOGUS`"
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn failed_bjobs_chunks_do_not_prevent_later_chunks() {
        let mut state = MonitorState::default();
        let (completed_tx, mut first_rx) = oneshot::channel();
        state.add_job(1, 0, "first", &Events::default(), completed_tx);
        let (completed_tx, mut second_rx) = oneshot::channel();
        state.add_job(2, 1, "second", &Events::default(), completed_tx);
        let state = Mutex::new(state);

        let mut queried = Vec::new();
        poll_job_chunks(&state, &[1, 2], 1, |ids| {
            queried.push(ids.clone());
            async move {
                match ids.as_slice() {
                    [1] => Err(anyhow!("`bjobs` timed out")),
                    [id] => Ok(vec![JobRecord {
                        job_id: id.to_string(),
                        state: "DONE".to_string(),
                        exit_code: "0".to_string(),
                        ..Default::default()
                    }]),
                    _ => unreachable!("chunks should hold one job"),
                }
            }
        })
        .await;

        assert_eq!(queried, [vec![1], vec![2]]);
        assert!(logs_contain(
            "failed to query job status using `bjobs`: `bjobs` timed out"
        ));
        assert!(matches!(first_rx.try_recv(), Err(TryRecvError::Empty)));
        assert_eq!(second_rx.try_recv().unwrap().unwrap().code, 0);
        let state = state.lock().unwrap();
        assert!(state.contains_job(1));
        assert!(!state.contains_job(2));
    }

    #[test]
    fn job_name_truncates() {
        let name = "é".repeat(LSF_JOB_NAME_MAX_LENGTH);
        assert_eq!(name.len(), 8188);
        let name = truncate_job_name(&name);
        assert!(name.len() < LSF_JOB_NAME_MAX_LENGTH);
    }

    #[test]
    fn lsf_memory_measurements_parse_to_bytes() {
        assert_eq!(parse_lsf_memory("512 bytes"), Some(512));
        assert_eq!(parse_lsf_memory("100 Kbytes"), Some(100 * 1024));
        assert_eq!(parse_lsf_memory("230 Mbytes"), Some(230 * 1024 * 1024));
        assert_eq!(
            parse_lsf_memory("12.5 Gbytes"),
            Some((12.5 * 1024.0 * 1024.0 * 1024.0) as u64)
        );
        assert_eq!(parse_lsf_memory("1 Tbytes"), Some(1024u64.pow(4)));

        // Empty and unrecognized values are advisory and yield nothing.
        assert_eq!(parse_lsf_memory(""), None);
        assert_eq!(parse_lsf_memory("-"), None);
        assert_eq!(parse_lsf_memory("12.5 parsecs"), None);
        assert_eq!(parse_lsf_memory("lots"), None);
    }

    #[test]
    fn lsf_cpu_time_measurements_parse_to_milliseconds() {
        assert_eq!(parse_lsf_seconds("324.00 second(s)"), Some(324_000));
        assert_eq!(parse_lsf_seconds("0.098000"), Some(98));
        assert_eq!(parse_lsf_seconds("1.5"), Some(1_500));

        assert_eq!(parse_lsf_seconds(""), None);
        assert_eq!(parse_lsf_seconds("-"), None);
        assert_eq!(parse_lsf_seconds("soon"), None);
    }

    #[test]
    fn job_records_build_utilization_snapshots() {
        let record = JobRecord {
            job_id: "1234".to_string(),
            state: "DONE".to_string(),
            exit_code: "0".to_string(),
            avg_memory: "100 Mbytes".to_string(),
            max_memory: "230 Mbytes".to_string(),
            cpu_used: "324.00 second(s)".to_string(),
            user_cpu_time: "300.00".to_string(),
            system_cpu_time: "24.00".to_string(),
            ..Default::default()
        };

        let utilization = record.utilization();
        assert_eq!(utilization.max_memory, Some(230 * 1024 * 1024));
        assert_eq!(utilization.avg_memory, Some(100 * 1024 * 1024));
        assert_eq!(utilization.cpu_time_ms, Some(324_000));
        assert_eq!(utilization.user_cpu_time_ms, Some(300_000));
        assert_eq!(utilization.system_cpu_time_ms, Some(24_000));
        assert!(!utilization.is_empty());

        // A record with no measurements yields an empty snapshot.
        let record = JobRecord {
            job_id: "1234".to_string(),
            state: "EXIT".to_string(),
            exit_code: "1".to_string(),
            ..Default::default()
        };
        assert!(record.utilization().is_empty());
    }

    #[test]
    fn it_handles_a_record_error() {
        let mut state = MonitorState::default();
        let (completed_tx, mut completed_rx) = oneshot::channel();
        state.add_job(42, 0, "task", &Events::default(), completed_tx);
        let state = Mutex::new(state);

        assert!(matches!(completed_rx.try_recv(), Err(TryRecvError::Empty)));
        assert!(state.lock().expect("failed to lock state").contains_job(42));

        handle_query_result(
            &state,
            Ok(vec![JobRecord {
                job_id: "42".into(),
                error: "not found".into(),
                ..Default::default()
            }]),
        );

        let message = completed_rx
            .blocking_recv()
            .expect("job did not complete")
            .expect_err("job should have failed")
            .to_string();
        assert_eq!(message, "LSF job `42` encountered an error: not found");
    }

    #[test]
    fn exit_reasons_keep_only_the_code() {
        let reason = |text: &str| {
            JobRecord {
                exit_reason: text.to_string(),
                ..Default::default()
            }
            .exit_reason()
            .map(str::to_string)
        };

        assert_eq!(
            reason("TERM_MEMLIMIT: job killed after reaching LSF memory usage limit").as_deref(),
            Some("TERM_MEMLIMIT")
        );
        assert_eq!(reason(" TERM_RUNLIMIT ").as_deref(), Some("TERM_RUNLIMIT"));
        // A code LSF adds later is still reported.
        assert_eq!(
            reason("TERM_SOMETHING_NEW: new reason").as_deref(),
            Some("TERM_SOMETHING_NEW")
        );
        for text in ["", "-", "job exited with code 1", "TERMINATED"] {
            assert_eq!(reason(text), None, "{text:?}");
        }
    }

    #[test]
    fn exited_jobs_never_report_success() {
        assert_eq!(job_exit_code(JobState::Done, "0"), 0);
        assert_eq!(job_exit_code(JobState::Done, ""), 0);
        assert_eq!(job_exit_code(JobState::Exited, "130"), 130);
        assert_eq!(job_exit_code(JobState::Exited, " 2 "), 2);
        assert_eq!(job_exit_code(JobState::Exited, ""), 1);
        assert_eq!(job_exit_code(JobState::Exited, "-"), 1);
        assert_eq!(job_exit_code(JobState::Exited, "0"), 1);
        assert_eq!(job_exit_code(JobState::Exited, "256"), 1);
    }

    #[test]
    fn exit_codes_convert_to_exit_statuses() {
        for code in [0u8, 1, 127, 128, 255] {
            let status = exit_status_from_code(code);
            assert_eq!(status.code(), Some(code as i32), "exit code {code}");
            #[cfg(unix)]
            assert_eq!(status.signal(), None, "exit code {code}");
        }

        #[cfg(unix)]
        for (code, signal) in [(129u8, 1), (130, 2), (137, 9), (254, 126)] {
            let status = exit_status_from_code(code);
            assert_eq!(status.code(), None, "exit code {code}");
            assert_eq!(status.signal(), Some(signal), "exit code {code}");
        }
    }

    #[test]
    fn exit_reasons_are_reported() {
        let events = Events::default().with_engine(10);
        let mut receiver = events.engine().expect("engine events").subscribe();
        let mut state = MonitorState::default();
        let (completed_tx, mut completed_rx) = oneshot::channel();
        state.add_job(42, 0, "wf-t-x1", &events, completed_tx);
        let (completed_tx, _completed_rx) = oneshot::channel();
        state.add_job(43, 1, "wf-u-x1", &events, completed_tx);

        state.update_jobs(vec![
            JobRecord {
                job_id: "42".to_string(),
                state: "EXIT".to_string(),
                exit_code: "130".to_string(),
                exit_reason: "TERM_MEMLIMIT: job killed after reaching LSF memory usage limit"
                    .to_string(),
                ..Default::default()
            },
            JobRecord {
                job_id: "43".to_string(),
                state: "DONE".to_string(),
                exit_code: "0".to_string(),
                exit_reason: "-".to_string(),
                ..Default::default()
            },
        ]);

        assert_eq!(completed_rx.try_recv().unwrap().unwrap().code, 130);
        let EngineEvent::TaskTerminationReason { name, reason } = receiver.try_recv().unwrap()
        else {
            panic!("expected a `TaskTerminationReason` event");
        };
        assert_eq!(name, "wf-t-x1");
        assert_eq!(reason, "TERM_MEMLIMIT");
        // The job that completed normally reports no reason.
        assert!(receiver.try_recv().is_err());
    }
}
