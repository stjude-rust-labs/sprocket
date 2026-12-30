//! Experimental LSF + Apptainer (aka Singularity) task execution backend.
//!
//! This experimental backend submits each task as an LSF job which invokes
//! Apptainer to provide the appropriate container environment for the WDL
//! command to execute.

use std::collections::HashMap;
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
use std::time::Duration;

use anyhow::Context as _;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use bytesize::ByteSize;
use crankshaft::events::Event as CrankshaftEvent;
use crankshaft::events::TaskId;
use crankshaft::events::TaskResourceUsage;
use crankshaft::events::send_event;
use futures::FutureExt;
use futures::future::BoxFuture;
use nonempty::NonEmpty;
use serde::Deserialize;
use tokio::fs;
use tokio::fs::File;
use tokio::process::Command;
use tokio::select;
use tokio::sync::Semaphore;
use tokio::sync::oneshot;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use tracing::error;
use tracing::trace;
use tracing::warn;

use super::SCHEDULER_COMMAND_TIMEOUT;
use super::TaskExecutionBackend;
use super::output_with_timeout;
use crate::ContainerImageOverrides;
use crate::EvaluationPath;
use crate::Events;
use crate::ImageSource;
use crate::ONE_GIBIBYTE;
use crate::Object;
use crate::PrimitiveValue;
use crate::TaskInputs;
use crate::backend::ApptainerRuntime;
use crate::backend::ExecuteTaskRequest;
use crate::backend::TaskExecutionConstraints;
use crate::backend::TaskExecutionResult;
use crate::backend::apptainer::merge_hosts;
use crate::backend::apptainer::record_hosts;
use crate::backend::apptainer::record_job_id;
use crate::backend::apptainer::report_termination_reason;
use crate::config::Config;
use crate::config::LsfApptainerBackendConfig;
use crate::config::TaskResourceLimitBehavior;
use crate::slow::warn_if_slow;
use crate::v1::requirements;

/// The name of the file where the Apptainer command invocation will be written.
const APPTAINER_COMMAND_FILE_NAME: &str = "apptainer_command";

/// The name of the file which stores the full command used to enqueue the task.
const BSUB_COMMAND_FILE_NAME: &str = "bsub_command";

/// The maximum length of an LSF job name, in *bytes*.
///
/// See <https://www.ibm.com/docs/en/spectrum-lsf/10.1.0?topic=o-j>.
const LSF_JOB_NAME_MAX_LENGTH: usize = 4094;

/// The default monitor interval, in seconds.
const DEFAULT_MONITOR_INTERVAL: u64 = 30;

/// The default maximum concurrency for `bsub` and `bkill` operations.
const DEFAULT_MAX_CONCURRENCY: u32 = 10;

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

/// Writes a `bsub_command` file with the given `bsub` command.
async fn write_bsub_command_file(dir: &Path, command: &Command) -> Result<()> {
    let path = dir.join(BSUB_COMMAND_FILE_NAME);
    fs::write(&path, format!("{command:?}\n", command = command.as_std()))
        .await
        .with_context(|| format!("failed to write file `{path}`", path = path.display()))?;
    Ok(())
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

/// Represents information about an LSF job.
#[derive(Debug)]
struct Job {
    /// The Crankshaft identifier for the job.
    crankshaft_id: TaskId,
    /// The unique name of the task attempt the job runs.
    name: String,
    /// The last known state of the job.
    state: JobState,
    /// The events associated with the job.
    events: Events,
    /// The `exec_host` value LSF last reported for the job, so an unchanged
    /// value is not parsed (or warned about) again.
    exec_host: String,
    /// Every execution host reported for the job, in first-seen order; empty
    /// until reported.
    ///
    /// A requeued job keeps its job ID, so the hosts it ran on before a
    /// requeue are kept, as one of them may be at fault.
    hosts: Vec<String>,
    /// The channel to notify of the completion of the job; provides the job's
    /// exit code.
    completed: oneshot::Sender<Result<u8>>,
}

/// State used by the LSF task monitor.
#[derive(Default, Debug)]
struct MonitorState {
    /// The map of jobs being monitored.
    ///
    /// The key is the LSF job identifier.
    jobs: HashMap<u64, Job>,
}

impl MonitorState {
    /// Adds a new job to the monitor state.
    fn add_job(
        &mut self,
        job_id: u64,
        crankshaft_id: u64,
        name: &str,
        events: &Events,
        completed: oneshot::Sender<Result<u8>>,
    ) {
        let prev = self.jobs.insert(
            job_id,
            Job {
                crankshaft_id,
                name: name.to_string(),
                state: JobState::Pending,
                events: events.clone(),
                exec_host: String::new(),
                hosts: Vec::new(),
                completed,
            },
        );

        if prev.is_some() {
            warn!(
                "encountered duplicate LSF job id `{job_id}`: tasks may not be monitored correctly"
            );
        }
    }

    /// Update the jobs based on the current job records.
    ///
    /// This is also responsible for sending "task started" events.
    fn update_jobs(&mut self, records: Vec<JobRecord>) {
        for record in records {
            let Ok(job_id) = record.job_id.parse() else {
                warn!(
                    "LSF task monitor encountered invalid job identifier `{id}`",
                    id = record.job_id
                );
                continue;
            };

            let Some(job) = self.jobs.get_mut(&job_id) else {
                // Ignore unknown jobs
                continue;
            };

            if !record.error.is_empty() {
                let job = self.jobs.remove(&job_id).unwrap();
                let _ = job.completed.send(Err(anyhow!(
                    "LSF job `{id}` encountered an error: {error}",
                    id = record.job_id,
                    error = record.error
                )));
                continue;
            }

            // Report the execution hosts when LSF first reports them, and again
            // when a requeue adds a host; this must precede the removal of a
            // terminated job below. Only a changed value is parsed, so an
            // unrecognized entry is warned about once
            if record.exec_host != job.exec_host {
                job.exec_host = record.exec_host.clone();
                let hosts = parse_lsf_exec_host(&record.exec_host);
                if merge_hosts(&mut job.hosts, hosts) {
                    record_hosts(&job.events, &job.name, job.hosts.clone());
                }
            }

            match record.state.parse::<JobState>() {
                Ok(job_state) => {
                    if job.state != job_state {
                        // If the job state is now running, send the started
                        // event
                        if job_state == JobState::Running {
                            send_event!(
                                job.events.crankshaft(),
                                CrankshaftEvent::TaskStarted {
                                    id: job.crankshaft_id
                                },
                            );
                        }

                        if job_state.terminated() {
                            // If the job was not already in a running state,
                            // send the
                            // started event now
                            if job.state != JobState::Running {
                                send_event!(
                                    job.events.crankshaft(),
                                    CrankshaftEvent::TaskStarted {
                                        id: job.crankshaft_id
                                    },
                                );
                            }

                            let exit_code = job_exit_code(job_state, &record.exit_code);

                            debug!(
                                "LSF job `{job_id}` has exited with code `{exit_code}`: average \
                                 memory `{avg_mem}`, maximum memory `{max_mem}`,  CPU used \
                                 `{cpu_used}`, user CPU time `{user_cpu_time}`, system CPU time \
                                 `{system_cpu_time}`",
                                job_id = record.job_id,
                                avg_mem = record.avg_memory,
                                max_mem = record.max_memory,
                                cpu_used = record.cpu_used,
                                user_cpu_time = record.user_cpu_time,
                                system_cpu_time = record.system_cpu_time
                            );

                            let job = self.jobs.remove(&job_id).unwrap();

                            // Report the utilization measured by LSF for the
                            // attempt; this occurs for any termination —
                            // successful, failed, or canceled alike.
                            let usage = record.utilization();
                            if !usage.is_empty() {
                                send_event!(
                                    job.events.crankshaft(),
                                    CrankshaftEvent::TaskResourceUsage {
                                        id: job.crankshaft_id,
                                        usage,
                                    },
                                );
                            }

                            if let Some(reason) = record.exit_reason() {
                                report_termination_reason(&job.events, &job.name, reason);
                            }

                            let _ = job.completed.send(Ok(exit_code));
                            continue;
                        } else {
                            debug!("LSF job `{job_id}` is now in the `{job_state}` state");
                        }

                        job.state = job_state;
                    }
                }
                Err(e) => {
                    let job = self.jobs.remove(&job_id).unwrap();
                    let _ = job.completed.send(Err(e));
                }
            }
        }
    }
}

/// Represents a submitted LSF job.
#[derive(Debug)]
struct SubmittedJob {
    /// The identifier for the LSF job.
    id: u64,
    /// The receiver for when the job completes.
    completed: oneshot::Receiver<Result<u8>>,
}

/// The monitor is responsible for periodically querying LSF for job state and
/// sending task events.
#[derive(Debug, Clone)]
struct Monitor {
    /// The state of the monitor.
    state: Arc<Mutex<MonitorState>>,
    /// A sender for notifying that the monitor has been dropped.
    _drop: Arc<oneshot::Sender<()>>,
}

impl Monitor {
    /// Constructs a new LSF monitor using the given update interval.
    fn new(interval: Duration) -> Self {
        let (tx, rx) = oneshot::channel();
        let state = Arc::new(Mutex::new(MonitorState::default()));
        tokio::spawn(Self::monitor(state.clone(), interval, rx));

        Self {
            state,
            _drop: Arc::new(tx),
        }
    }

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
        command.args(&config.bsub.args);

        // Evaluate the conditional args
        // First one that evaluates to `true` wins
        for conditional in &config.bsub.conditional {
            if conditional.condition.evaluate(request).await? {
                command.args(&conditional.args);
                break;
            }
        }

        // Format a name for the LSF job; job names do not have to be unique,
        // but we should not truncate the prefix
        let job_name = format!(
            "{prefix}{sep}{task_name}",
            task_name = request.name,
            prefix = config.job_name_prefix.as_deref().unwrap_or(""),
            sep = if config.job_name_prefix.is_some() {
                "-"
            } else {
                ""
            }
        );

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

    /// Submits a new LSF job with the monitor by spawning `bsub`.
    ///
    /// Upon success, returns information about the submitted job.
    async fn submit_job(
        &self,
        config: &LsfApptainerBackendConfig,
        request: &ExecuteTaskRequest<'_>,
        crankshaft_id: TaskId,
        command_path: &Path,
    ) -> Result<SubmittedJob> {
        let task_name = request.name;
        let mut command = Self::build_bsub_command(config, request, command_path).await?;
        trace!(
            "spawning `bsub` to queue task: `{command:?}`",
            command = command.as_std()
        );

        // Write the full `bsub` command to the attempt directory
        write_bsub_command_file(request.attempt_dir, &command).await?;

        // `bsub` is not given a timeout as killing it may leave a submitted
        // job running that is not being monitored; instead, warn if it is slow
        let child = command.spawn().context("failed to spawn `bsub`")?;
        let output = warn_if_slow(child.wait_with_output(), || {
            format!("submitting task `{task_name}` with `bsub`")
        })
        .await
        .context("failed to wait for `bsub` to exit")?;
        if !output.status.success() {
            bail!(
                "failed to submit LSF job with `bsub` ({status})\n{stderr}",
                status = output.status,
                stderr = str::from_utf8(&output.stderr)
                    .unwrap_or("<output not UTF-8>")
                    .trim()
            );
        }

        let stdout =
            str::from_utf8(&output.stdout).map_err(|_| anyhow!("`bsub` output was not UTF-8"))?;

        // Parse out the job id from the output, which is surrounded by `<` and
        // `>`
        let job_id: u64 = stdout
            .split(' ')
            .nth(1)
            .and_then(|id| {
                id.trim_start_matches('<')
                    .trim_end_matches('>')
                    .parse()
                    .ok()
            })
            .context("`bsub` output did not contain the job identifier")?;

        // Write out the job id to the attempt directory
        debug!("task `{task_name}` was queued as LSF job `{job_id}`");
        record_job_id(
            request.context.events(),
            request.attempt_dir,
            task_name,
            job_id,
        )
        .await;

        let (tx, rx) = oneshot::channel();
        let mut state = self.state.lock().expect("failed to lock state");
        state.add_job(
            job_id,
            crankshaft_id,
            task_name,
            request.context.events(),
            tx,
        );
        drop(state);

        Ok(SubmittedJob {
            id: job_id,
            completed: rx,
        })
    }

    /// Runs the monitoring loop
    async fn monitor(
        state: Arc<Mutex<MonitorState>>,
        interval: Duration,
        mut drop: oneshot::Receiver<()>,
    ) {
        debug!(
            "LSF task monitor is starting with polling interval of {interval} seconds",
            interval = interval.as_secs()
        );

        // The timer for reading LSF task state
        let mut timer = tokio::time::interval(interval);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            select! {
                _ = &mut drop => break,
                _ = timer.tick() => {
                    let jobs: Vec<u64> = {
                        let state = state.lock().expect("failed to lock state");

                        // If there are no jobs to monitor, do nothing
                        if state.jobs.is_empty() {
                            continue;
                        }

                        // Collect the current set of job ids
                        state.jobs.keys().copied().collect()
                    };

                    // Read the records in chunks using `bjobs` and then update the state
                    for ids in jobs.chunks(MAX_JOBS_PER_QUERY) {
                        Self::handle_query_result(
                            state.as_ref(),
                            Self::read_job_records(ids).await,
                        );
                    }
                }
            }
        }

        debug!("LSF task monitor has shut down");
    }

    /// Handles the result of querying job status with bjobs.
    fn handle_query_result(state: &Mutex<MonitorState>, result: Result<Vec<JobRecord>>) {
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

    /// Reads the current job records using `bjobs`.
    async fn read_job_records(jobs: &[u64]) -> Result<Vec<JobRecord>> {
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
                "jobid stat exit_code exit_reason max_mem avg_mem cpu_used ru_utime ru_stime \
                 exec_host",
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
}

/// The experimental LSF + Apptainer backend.
///
/// See the module-level documentation for details.
pub struct LsfApptainerBackend {
    /// The shared engine configuration.
    config: Arc<Config>,
    /// The Apptainer runtime.
    apptainer: ApptainerRuntime,
    /// The LSF task monitor.
    monitor: Monitor,
    /// The permits for `bsub` and `bkill` operations.
    permits: Semaphore,
}

impl LsfApptainerBackend {
    /// Create a new backend.
    ///
    /// The `run_root_dir` argument should be a directory that exists for the
    /// duration of the entire top-level evaluation. It is used to store
    /// Apptainer images which should only be created once per container per
    /// run.
    pub async fn new(config: Arc<Config>) -> Result<Self> {
        // Ensure the configured backend is LSF Apptainer
        let backend_config = config.backend()?;

        let backend_config = backend_config
            .as_lsf_apptainer()
            .context("configured backend is not LSF Apptainer")?;

        let monitor = Monitor::new(Duration::from_secs(
            backend_config.interval.unwrap_or(DEFAULT_MONITOR_INTERVAL),
        ));

        let permits = Semaphore::new(
            backend_config
                .max_concurrency
                .unwrap_or(DEFAULT_MAX_CONCURRENCY) as usize,
        );

        let apptainer =
            ApptainerRuntime::new(backend_config.apptainer.image_cache_dir(&config.output_dir))
                .await?;

        Ok(Self {
            config,
            apptainer,
            monitor,
            permits,
        })
    }

    /// Kills the given LSF job.
    async fn kill_job(&self, job_id: u64) -> Result<()> {
        let mut command = Command::new("bkill");
        let command = command
            .arg("-C")
            .arg("task was cancelled")
            .arg(job_id.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let _permit = self
            .permits
            .acquire()
            .await
            .context("failed to acquire permit for canceling job")?;

        trace!(
            "spawning `bkill` to cancel task: `{command:?}`",
            command = command.as_std()
        );

        let output = output_with_timeout(command, SCHEDULER_COMMAND_TIMEOUT)
            .await
            .with_context(|| format!("failed to run `bkill` for LSF job `{job_id}`"))?;
        if !output.status.success() {
            bail!(
                "`bkill` failed for LSF job `{job_id}`: {status}",
                status = output.status
            );
        }

        Ok(())
    }
}

impl TaskExecutionBackend for LsfApptainerBackend {
    fn name(&self) -> &'static str {
        "lsf_apptainer"
    }

    fn constraints(
        &self,
        inputs: &TaskInputs,
        requirements: &Object,
        image_overrides: &ContainerImageOverrides,
        hints: &Object,
    ) -> Result<TaskExecutionConstraints> {
        let mut required_cpu = requirements::cpu(inputs, requirements);
        let mut required_memory = ByteSize::b(requirements::memory(inputs, requirements)? as u64);

        let backend_config = self.config.backend()?;
        let backend_config = backend_config
            .as_lsf_apptainer()
            .expect("configured backend is not LSF Apptainer");

        // Determine whether CPU or memory limits are set for this queue, and
        // clamp or deny them as appropriate if the limits are exceeded
        if let Some(queue) = backend_config.lsf_queue_for_task(requirements, hints) {
            if let Some(max_cpu) = queue.max_cpu_per_task
                && required_cpu > max_cpu as f64
            {
                let env_specific = if self.config.suppress_env_specific_output {
                    String::new()
                } else {
                    format!(", but the execution backend has a maximum of {max_cpu}",)
                };
                match self.config.task.cpu_limit_behavior {
                    TaskResourceLimitBehavior::TryWithMax => {
                        warn!(
                            "task requires at least {required_cpu} CPU{s}{env_specific}",
                            s = if required_cpu == 1.0 { "" } else { "s" },
                        );
                        // clamp the reported constraint to what's available
                        required_cpu = max_cpu as f64;
                    }
                    TaskResourceLimitBehavior::Deny => {
                        bail!(
                            "task requires at least {required_cpu} CPU{s}{env_specific}",
                            s = if required_cpu == 1.0 { "" } else { "s" },
                        );
                    }
                }
            }

            if let Some(max_memory) = queue.max_memory_per_task
                && required_memory > max_memory
            {
                let env_specific = if self.config.suppress_env_specific_output {
                    String::new()
                } else {
                    format!(
                        ", but the execution backend has a maximum of {max_memory} GiB",
                        max_memory = max_memory.as_u64() as f64 / ONE_GIBIBYTE
                    )
                };
                match self.config.task.memory_limit_behavior {
                    TaskResourceLimitBehavior::TryWithMax => {
                        warn!(
                            "task requires at least {required_memory} GiB of memory{env_specific}",
                            required_memory = required_memory.as_u64() as f64 / ONE_GIBIBYTE
                        );
                        // clamp the reported constraint to what's available
                        required_memory = max_memory;
                    }
                    TaskResourceLimitBehavior::Deny => {
                        bail!(
                            "task requires at least {required_memory} GiB of memory{env_specific}",
                            required_memory = required_memory.as_u64() as f64 / ONE_GIBIBYTE
                        );
                    }
                }
            }
        }

        let sources = requirements::container(
            inputs,
            requirements,
            image_overrides,
            &self.config.task.container,
        )?;

        Ok(TaskExecutionConstraints {
            sources,
            cpu: required_cpu,
            memory: required_memory.as_u64(),
            // TODO ACF 2025-10-16: these are almost certainly wrong
            gpu: Default::default(),
            fpga: Default::default(),
            disks: Default::default(),
        })
    }

    /// Prefetches an image using the shared Apptainer cache.
    ///
    /// Returns an error if configuration lookup or image preparation fails.
    fn prefetch_image<'a>(
        &'a self,
        image: &'a ImageSource,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let config = self.config.backend()?;
            let config = config
                .as_lsf_apptainer()
                .expect("configured backend is not LSF Apptainer");

            self.apptainer
                .prefetch_image(&config.apptainer.executable, image, cancellation)
                .await
        })
    }

    fn execute<'a>(
        &'a self,
        request: &'a ExecuteTaskRequest<'a>,
    ) -> BoxFuture<'a, Result<Option<TaskExecutionResult>>> {
        async move {
            let backend_config = self.config.backend()?;
            let backend_config = backend_config
                .as_lsf_apptainer()
                .expect("configured backend is not LSF Apptainer");

            let crankshaft_id = crankshaft::events::next_task_id();
            let name = request.name.to_string();

            // Create a task-specific cancellation token that is independent of the overall
            // cancellation context
            let task_token = CancellationToken::new();
            send_event!(
                request.context.events().crankshaft(),
                CrankshaftEvent::TaskCreated {
                    id: crankshaft_id,
                    name: name.clone(),
                    tes_id: None,
                    token: task_token.clone(),
                },
            );

            let run = async {
                // Create the host directory that will be mapped to the working directory.
                let work_dir = request.work_dir();
                fs::create_dir_all(&work_dir).await.with_context(|| {
                    format!(
                        "failed to create working directory `{path}`",
                        path = work_dir.display()
                    )
                })?;

                // Create an empty file for the task's stdout.
                let stdout_path = request.stdout_path();
                let _ = File::create(&stdout_path).await.with_context(|| {
                    format!(
                        "failed to create stdout file `{path}`",
                        path = stdout_path.display()
                    )
                })?;

                // Create an empty file for the task's stderr
                let stderr_path = request.stderr_path();
                let _ = File::create(&stderr_path).await.with_context(|| {
                    format!(
                        "failed to create stderr file `{path}`",
                        path = stderr_path.display()
                    )
                })?;

                // Write the evaluated command section to a host file.
                let command_path = request.command_path();
                fs::write(&command_path, request.command)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to write command contents to `{path}`",
                            path = command_path.display()
                        )
                    })?;

                let Some((apptainer_script, image)) = self
                    .apptainer
                    .generate_script(
                        &backend_config.apptainer,
                        &self.config.task.shell,
                        request,
                        crankshaft_id,
                    )
                    .await?
                else {
                    send_event!(
                        request.context.events().crankshaft(),
                        CrankshaftEvent::TaskCanceled {
                            id: crankshaft_id,
                        },
                    );

                    return Ok(None);
                };

                let apptainer_command_path = request.attempt_dir.join(APPTAINER_COMMAND_FILE_NAME);
                fs::write(&apptainer_command_path, apptainer_script)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to write Apptainer command file `{}`",
                            apptainer_command_path.display()
                        )
                    })?;

                // Ensure the command files are executable
                #[cfg(unix)]
                {
                    use std::fs::Permissions;
                    use std::os::unix::fs::PermissionsExt;

                    fs::set_permissions(&command_path, Permissions::from_mode(0o770)).await?;
                    fs::set_permissions(&apptainer_command_path, Permissions::from_mode(0o770)).await?;
                }

                let permit = self
                    .permits
                    .acquire()
                    .await
                    .context("failed to acquire permit for submitting job")?;

                let job = self.monitor.submit_job(backend_config, request, crankshaft_id, &apptainer_command_path).await?;
                drop(permit);

                let job_id = job.id;

                let cancelled = async {
                    send_event!(
                        request.context.events().crankshaft(),
                        CrankshaftEvent::TaskCanceled { id: crankshaft_id },
                    );

                    self.kill_job(job_id).await
                };

                let token = request.context.cancellation().second();
                let exit_code = tokio::select! {
                    _ = task_token.cancelled() => {
                        if let Err(e) = cancelled.await {
                            error!("failed to cancel task `{name}`: {e:#}");
                        }

                        return Ok(None);
                    }
                    _ = token.cancelled() => {
                        if let Err(e) = cancelled.await {
                            error!("failed to cancel task `{name}`: {e:#}");
                        }

                        return Ok(None);
                    }
                    result = job.completed => match result.context("failed to wait for task to complete")? {
                        Ok(exit_code) => {
                            let status = exit_status_from_code(exit_code);
                            send_event!(
                                request.context.events().crankshaft(),
                                CrankshaftEvent::TaskCompleted {
                                    id: crankshaft_id,
                                    exit_statuses: NonEmpty::new(status),
                                }
                            );

                            exit_code
                        },
                        Err(e) => {
                            return Err(e);
                        }
                    }
                };

                Ok(Some(TaskExecutionResult {
                    execution_name_override: None,
                    image: Some(image),
                    exit_code: exit_code as i32,
                    work_dir: EvaluationPath::from_local_path(work_dir),
                    stdout: PrimitiveValue::new_file(
                        stdout_path
                            .into_os_string()
                            .into_string()
                            .expect("path should be UTF-8"),
                    )
                        .into(),
                    stderr: PrimitiveValue::new_file(
                        stderr_path
                            .into_os_string()
                            .into_string()
                            .expect("path should be UTF-8"),
                    )
                        .into(),
                    preemptions: 0,
                }))
            };

            let result = run.await;
            if let Err(e) = &result {
                send_event!(
                    request.context.events().crankshaft(),
                    CrankshaftEvent::TaskFailed {
                        id: crankshaft_id,
                        message: e.to_string(),
                    },
                );
            }

            result
        }.boxed()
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
    use tokio::sync::oneshot::error::TryRecvError;
    use tracing_test::traced_test;

    use super::*;
    use crate::EngineEvent;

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

        Monitor::handle_query_result(
            &state,
            Err(anyhow!("Permission denied (os error 13)")
                .context("failed to spawn `bjobs` command")),
        );

        assert!(matches!(completed_rx.try_recv(), Err(TryRecvError::Empty)));
        assert!(
            state
                .lock()
                .expect("failed to lock state")
                .jobs
                .contains_key(&42)
        );
        assert!(logs_contain(
            "failed to query job status using `bjobs`: failed to spawn `bjobs` command: \
             Permission denied (os error 13)"
        ));

        Monitor::handle_query_result(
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
                .expect("job should complete successfully"),
            0
        );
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
        assert!(
            state
                .lock()
                .expect("failed to lock state")
                .jobs
                .contains_key(&42)
        );

        Monitor::handle_query_result(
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

        assert_eq!(completed_rx.try_recv().unwrap().unwrap(), 130);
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
