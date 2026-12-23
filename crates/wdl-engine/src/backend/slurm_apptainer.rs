//! Experimental Slurm + Apptainer (aka Singularity) task execution backend.
//!
//! This experimental backend submits each task as an Slurm job which invokes
//! Apptainer to provide the appropriate container environment for the WDL
//! command to execute.
//!
//! Due to the difficulty of getting a Slurm test cluster spun up, and limited
//! ability to install Apptainer locally or in CI, this is currently tested by
//! hand; expect (and report) bugs! In follow-up work, we hope to build a
//! limited test suite based on mocking CLI invocations and/or golden testing of
//! generated `srun`/`apptainer` scripts.

use std::collections::HashMap;
use std::fmt;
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
use itertools::Itertools;
use nonempty::NonEmpty;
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

use super::ApptainerRuntime;
use super::SCHEDULER_COMMAND_TIMEOUT;
use super::TaskExecutionBackend;
use super::apptainer::merge_hosts;
use super::apptainer::record_hosts;
use super::apptainer::record_job_id;
use super::apptainer::report_termination_reason;
use super::output_with_timeout;
use crate::ContainerImageOverrides;
use crate::EvaluationPath;
use crate::Events;
use crate::ImageSource;
use crate::ONE_GIBIBYTE;
use crate::Object;
use crate::PrimitiveValue;
use crate::TaskInputs;
use crate::backend::ExecuteTaskRequest;
use crate::backend::TaskExecutionConstraints;
use crate::backend::TaskExecutionResult;
use crate::config::Config;
use crate::config::SlurmApptainerBackendConfig;
use crate::config::TaskResourceLimitBehavior;
use crate::slow::warn_if_slow;
use crate::v1::requirements;

/// The name of the file where the Apptainer command invocation will be written.
const APPTAINER_COMMAND_FILE_NAME: &str = "apptainer_command";

/// The name of the file which stores the full command used to enqueue the task.
const SBATCH_COMMAND_FILE_NAME: &str = "sbatch_command";

/// The default monitor interval, in seconds.
const DEFAULT_MONITOR_INTERVAL: u64 = 30;

/// The default maximum concurrency for `sbatch` and `scancel` operations.
const DEFAULT_MAX_CONCURRENCY: u32 = 10;

/// Writes a `sbatch_command` file with the given `sbatch` command.
async fn write_sbatch_command_file(dir: &Path, command: &Command) -> Result<()> {
    let path = dir.join(SBATCH_COMMAND_FILE_NAME);
    fs::write(&path, format!("{command:?}\n", command = command.as_std()))
        .await
        .with_context(|| format!("failed to write file `{path}`", path = path.display()))?;
    Ok(())
}

/// Represents a Slurm job state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum JobState {
    /// The job was terminated due to node boot failure.
    BootFail,
    /// The job was canceled by the user or administrator.
    Canceled,
    /// The job completed successfully and finished with an exit code of 0.
    Completed,
    /// The job was terminated due to exceeding a deadline.
    Deadline,
    /// the job failed and finished with a non-zero exit code.
    Failed,
    /// The job was terminated due to node failure.
    NodeFail,
    /// The job was terminated due to out-of-memory conditions.
    OutOfMemory,
    /// The job is queued and waiting for initiation.
    Pending,
    /// The job was terminated due to being preempted.
    Preempted,
    /// The job is currently running.
    Running,
    /// The job was requeued.
    Requeued,
    /// The job is resizing.
    Resizing,
    /// The job was revoked.
    Revoked,
    /// The job is currently suspended.
    Suspended,
    /// The job was terminated due to reaching a time limit.
    Timeout,
}

impl JobState {
    /// The Slurm name of each job state.
    ///
    /// See <https://slurm.schedmd.com/job_state_codes.html> for base states.
    const SLURM_NAMES: [(&'static str, Self); 15] = [
        ("BOOT_FAIL", Self::BootFail),
        ("CANCELLED", Self::Canceled),
        ("COMPLETED", Self::Completed),
        ("DEADLINE", Self::Deadline),
        ("FAILED", Self::Failed),
        ("NODE_FAIL", Self::NodeFail),
        ("OUT_OF_MEMORY", Self::OutOfMemory),
        ("PENDING", Self::Pending),
        ("PREEMPTED", Self::Preempted),
        ("RUNNING", Self::Running),
        ("REQUEUED", Self::Requeued),
        ("RESIZING", Self::Resizing),
        ("REVOKED", Self::Revoked),
        ("SUSPENDED", Self::Suspended),
        ("TIMEOUT", Self::Timeout),
    ];

    /// Gets the Slurm name of the state, such as `OUT_OF_MEMORY`.
    fn slurm_name(&self) -> &'static str {
        Self::SLURM_NAMES
            .iter()
            .find(|(_, state)| state == self)
            .map(|(name, _)| *name)
            .expect("every job state should have a Slurm name")
    }

    /// Determines if the job is in a terminated state.
    fn terminated(&self) -> bool {
        matches!(
            self,
            Self::BootFail
                | Self::Canceled
                | Self::Completed
                | Self::Deadline
                | Self::Failed
                | Self::NodeFail
                | Self::OutOfMemory
                | Self::Preempted
                | Self::Timeout
        )
    }
}

impl fmt::Display for JobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BootFail => write!(f, "node boot failure"),
            Self::Canceled => write!(f, "canceled"),
            Self::Completed => write!(f, "completed"),
            Self::Deadline => write!(f, "deadline reached"),
            Self::Failed => write!(f, "failed"),
            Self::NodeFail => write!(f, "node failure"),
            Self::OutOfMemory => write!(f, "out of memory"),
            Self::Pending => write!(f, "pending"),
            Self::Preempted => write!(f, "preempted"),
            Self::Running => write!(f, "running"),
            Self::Requeued => write!(f, "requeued"),
            Self::Resizing => write!(f, "resizing"),
            Self::Revoked => write!(f, "revoked"),
            Self::Suspended => write!(f, "suspended"),
            Self::Timeout => write!(f, "timeout"),
        }
    }
}

impl FromStr for JobState {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        // See https://slurm.schedmd.com/sacct.html for state flags recognized by `sacct`

        // Job states may have extraneous information that follows them, so
        // match by prefix
        for (prefix, state) in Self::SLURM_NAMES {
            if s.starts_with(prefix) {
                return Ok(state);
            }
        }

        bail!("unknown Slurm job state `{s}`");
    }
}

/// Represents a job exit code as output from `sacct`.
#[derive(Debug, Clone, Copy)]
struct JobExitCode {
    /// The exit code for the job when the job exited normally.
    exit_code: u8,
    /// The signal number when the job was terminated by a signal.
    ///
    /// A value of `0` indicates no signal.
    signal: u8,
}

impl JobExitCode {
    /// Gets a unified exit code of the job.
    ///
    /// If the job terminated from a signal, this will be 128 + the signal
    /// number.
    fn code(&self) -> u8 {
        if self.signal > 0 {
            128 + (self.signal & 0x7F)
        } else {
            self.exit_code
        }
    }

    /// Converts the job exit code into an `ExitStatus`.
    ///
    /// Signals 1 to 126 are kept as signals. Any other signal maps to no
    /// signal `wait(2)` can report (127 reads as a stopped process), so it is
    /// kept as a normal exit with the unified exit code.
    fn into_exit_status(self) -> ExitStatus {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt as _;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt as _;

        // See WEXITSTATUS and WTERMSIG from wait(2) to explain the encoding
        // here
        #[cfg(unix)]
        let status = if (1..=126).contains(&self.signal) {
            ExitStatus::from_raw(self.signal as i32)
        } else {
            ExitStatus::from_raw((self.code() as i32) << 8)
        };

        #[cfg(windows)]
        let status = ExitStatus::from_raw(self.code() as u32);

        status
    }

    /// Corrects the exit code `sacct` reported for a terminated job.
    ///
    /// `state` is the job's final state, and `step` is the exit code of the
    /// job's batch step, if known.
    ///
    /// - A job that Slurm ended (such as on `TIMEOUT` or `NODE_FAIL`) is often
    ///   reported as `0:0`, which would read as success. The batch step's exit
    ///   code is used instead, or exit code 1 if that is also zero.
    /// - Slurm reports a job killed for running out of memory with "signal"
    ///   125, which is not a real signal. The kernel's out-of-memory killer
    ///   sends `SIGKILL`, so signal 9 is reported instead.
    fn for_terminated_job(self, state: JobState, step: Option<Self>) -> Self {
        /// The signal number Slurm reports for an out-of-memory job.
        const SLURM_OUT_OF_MEMORY_SIGNAL: u8 = 125;
        /// The `SIGKILL` signal number.
        const SIGKILL: u8 = 9;

        let mut code = self;
        if state != JobState::Completed && code.code() == 0 {
            code = step.filter(|step| step.code() != 0).unwrap_or(Self {
                exit_code: 1,
                signal: 0,
            });
        }

        if state == JobState::OutOfMemory && code.signal == SLURM_OUT_OF_MEMORY_SIGNAL {
            code.signal = SIGKILL;
        }

        code
    }
}

impl FromStr for JobExitCode {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let (exit_code, signal) = s
            .split_once(':')
            .with_context(|| format!("invalid Slurm exit code `{s}`"))?;
        Ok(Self {
            exit_code: exit_code
                .parse()
                .with_context(|| format!("invalid exit code `{exit_code}`"))?,
            signal: signal
                .parse()
                .with_context(|| format!("invalid signal number `{signal}`"))?,
        })
    }
}

impl fmt::Display for JobExitCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.signal > 0 {
            // Mask the lower 7 bits of the signal for display
            write!(f, "signal number `{signal}`", signal = self.signal & 0x7F)
        } else {
            write!(f, "exit code `{code}`", code = self.exit_code)
        }
    }
}

/// The expected job record output by `sacct`.
#[derive(Debug)]
struct JobRecord<'a> {
    /// The Slurm job identifier.
    job_id: u64,
    /// The current state of the job.
    state: JobState,
    /// The exit code of the job.
    ///
    /// This is `None` if the job has not terminated.
    exit_code: Option<JobExitCode>,
    /// The total (system and user) CPU time used by the job.
    total_cpu: &'a str,
    /// The system CPU time used by the job.
    system_cpu: &'a str,
    /// The user CPU time used by the job.
    user_cpu: &'a str,
    /// The maximum virtual memory size of the job.
    max_vm_size: &'a str,
    /// The average virtual memory size of the job.
    avg_vm_size: &'a str,
    /// The maximum resident set size of the job.
    max_rss: &'a str,
    /// The average resident set size of the job.
    avg_rss: &'a str,
    /// The nodes allocated to the job, in Slurm's compressed hostlist form
    /// (e.g. `node[01-03]`), or `None assigned` while pending.
    node_list: &'a str,
}

impl<'a> JobRecord<'a> {
    /// Creates a new job record from the provided record fields iterator.
    ///
    /// The fields iterator must be in the order specified in the `fields`
    /// method, expecting the job identifier to have already been extracted.
    fn new(job_id: u64, mut fields: impl Iterator<Item = &'a str>) -> Result<Self> {
        // Parse the job state
        let state: JobState = fields
            .next()
            .context("`sacct` output is missing job state")?
            .parse()?;

        // Parse the exit code field (if terminated, otherwise ignore)
        let exit_code = fields
            .next()
            .context("`sacct` output is missing exit code")?;
        let exit_code = if state.terminated() {
            Some(exit_code.parse()?)
        } else {
            None
        };

        // Get the statistics fields
        let total_cpu = fields.next().context("`sacct` output missing total CPU")?;
        let system_cpu = fields.next().context("`sacct` output missing system CPU")?;
        let user_cpu = fields.next().context("`sacct` output missing user CPU")?;
        let max_vm_size = fields
            .next()
            .context("`sacct` output missing maximum virtual memory size")?;
        let avg_vm_size = fields
            .next()
            .context("`sacct` output missing average virtual memory size")?;
        let max_rss = fields
            .next()
            .context("`sacct` output missing maximum resident set size")?;
        let avg_rss = fields
            .next()
            .context("`sacct` output missing average resident set size")?;
        // The node list is advisory: a missing field must not fail the job
        let node_list = fields.next().unwrap_or_default();

        Ok(Self {
            job_id,
            state,
            exit_code,
            total_cpu,
            system_cpu,
            user_cpu,
            max_vm_size,
            avg_vm_size,
            max_rss,
            avg_rss,
            node_list,
        })
    }

    /// Gets the fields that should be output by `sacct`.
    ///
    /// The field list must be kept in sync with the implementation of the `new`
    /// method.
    ///
    /// The first must always be the job ID.
    fn fields() -> &'static str {
        "JobID,State,ExitCode,TotalCPU,SystemCPU,UserCPU,MaxVMSize,AveVMSize,MaxRSS,AveRSS,NodeList"
    }
}

impl JobRecord<'_> {
    /// Builds a utilization snapshot from the record's measurement fields.
    ///
    /// Memory measurements use the resident set size fields for parity with
    /// other backends. Fields that are empty or unparsable contribute
    /// nothing to the snapshot.
    // `TaskResourceUsage` is `#[non_exhaustive]`, which prohibits both struct
    // literal construction and functional update syntax from another crate.
    #[allow(clippy::field_reassign_with_default)]
    fn utilization(&self) -> TaskResourceUsage {
        let mut usage = TaskResourceUsage::default();
        usage.max_memory = parse_slurm_size(self.max_rss);
        usage.avg_memory = parse_slurm_size(self.avg_rss);
        usage.cpu_time_ms = parse_slurm_duration(self.total_cpu);
        usage.user_cpu_time_ms = parse_slurm_duration(self.user_cpu);
        usage.system_cpu_time_ms = parse_slurm_duration(self.system_cpu);
        usage
    }
}

/// Merges a usage snapshot by retaining the largest value for each measurement.
fn merge_slurm_usage(target: &mut TaskResourceUsage, source: TaskResourceUsage) {
    target.max_memory = target.max_memory.max(source.max_memory);
    target.avg_memory = target.avg_memory.max(source.avg_memory);
    target.cpu_time_ms = target.cpu_time_ms.max(source.cpu_time_ms);
    target.user_cpu_time_ms = target.user_cpu_time_ms.max(source.user_cpu_time_ms);
    target.system_cpu_time_ms = target.system_cpu_time_ms.max(source.system_cpu_time_ms);
}

/// The maximum number of hosts expanded from a single Slurm node list.
const MAX_NODE_LIST_HOSTS: usize = 4096;

/// Parses a Slurm node list (e.g. `node[01-03,07],gpu5`) into ordered,
/// de-duplicated plain hostnames.
///
/// Empty, `None assigned`, and `(null)` values yield no hosts, as nodes may
/// not be allocated yet. Malformed values, and values expanding to more than
/// [`MAX_NODE_LIST_HOSTS`] hosts, are logged and yield `None`.
fn parse_slurm_node_list(value: &str) -> Option<Vec<String>> {
    let value = value.trim();
    if value.is_empty() || value == "None assigned" || value == "(null)" {
        return Some(Vec::new());
    }

    let hosts = expand_slurm_node_list(value);
    if hosts.is_none() {
        warn!("ignoring unrecognized Slurm node list `{value}`");
    }
    hosts
}

/// Expands a non-empty Slurm node list, returning `None` if it is malformed
/// or too large.
///
/// A hostname may hold any number of bracket groups (e.g.
/// `rack[1-2]-n[01-04]`), which expand left to right with the leftmost group
/// varying slowest, as Slurm orders them.
fn expand_slurm_node_list(value: &str) -> Option<Vec<String>> {
    // Split on commas outside of brackets, rejecting nested or unbalanced
    // brackets
    let mut tokens = Vec::new();
    let mut in_brackets = false;
    let mut start = 0;
    for (i, c) in value.char_indices() {
        match c {
            '[' if !in_brackets => in_brackets = true,
            ']' if in_brackets => in_brackets = false,
            '[' | ']' => return None,
            ',' if !in_brackets => {
                tokens.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if in_brackets {
        return None;
    }
    tokens.push(&value[start..]);

    let mut hosts: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for token in tokens {
        if token.is_empty() {
            return None;
        }

        let remaining = MAX_NODE_LIST_HOSTS - hosts.len();
        let mut expanded = vec![String::new()];
        let mut rest = token;
        while !rest.is_empty() {
            let (literal, group) = match rest.split_once('[') {
                Some((literal, after)) => {
                    let (spec, after) = after.split_once(']')?;
                    rest = after;
                    (literal, Some(spec))
                }
                None => (std::mem::take(&mut rest), None),
            };

            for host in &mut expanded {
                host.push_str(literal);
            }

            let Some(spec) = group else {
                continue;
            };

            let numbers = expand_slurm_range_spec(spec, remaining)?;
            if expanded.len().saturating_mul(numbers.len()) > remaining {
                return None;
            }

            expanded = expanded
                .iter()
                .flat_map(|host| numbers.iter().map(move |n| format!("{host}{n}")))
                .collect();
        }

        for host in expanded {
            if seen.insert(host.clone()) {
                hosts.push(host);
            }
        }

        if hosts.len() > MAX_NODE_LIST_HOSTS {
            return None;
        }
    }

    Some(hosts)
}

/// Expands the contents of one Slurm bracket group (e.g. `01-03,07`) into
/// zero-padded numbers, returning `None` if it is malformed or holds more than
/// `limit` numbers.
fn expand_slurm_range_spec(spec: &str, limit: usize) -> Option<Vec<String>> {
    let is_number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());

    let mut numbers = Vec::new();
    for part in spec.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        if !is_number(first) || !is_number(last) {
            return None;
        }

        let width = first.len();
        let first: u64 = first.parse().ok()?;
        let last: u64 = last.parse().ok()?;
        if first > last || last - first >= (limit - numbers.len().min(limit)) as u64 {
            return None;
        }

        numbers.extend((first..=last).map(|n| format!("{n:0width$}")));
    }

    Some(numbers)
}

/// Parses a `sacct` size measurement (e.g. `123456K`, `1.5M`, or a bare
/// number of kibibytes) into bytes.
///
/// Returns `None` for empty or unrecognized values, since utilization is
/// advisory.
fn parse_slurm_size(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }

    let (amount, multiplier) = match value.chars().last()? {
        'K' | 'k' => (&value[..value.len() - 1], 1024.0),
        'M' | 'm' => (&value[..value.len() - 1], 1024.0 * 1024.0),
        'G' | 'g' => (&value[..value.len() - 1], 1024.0 * 1024.0 * 1024.0),
        'T' | 't' => (&value[..value.len() - 1], 1024.0 * 1024.0 * 1024.0 * 1024.0),
        // `sacct` sizes default to kibibytes when no suffix is present.
        c if c.is_ascii_digit() => (value, 1024.0),
        _ => return None,
    };

    let bytes = amount.parse::<f64>().ok()? * multiplier;
    (bytes.is_finite() && bytes >= 0.0).then_some(bytes as u64)
}

/// Parses a `sacct` duration (e.g. `01:02:03`, `02:03.456`, or
/// `1-01:02:03`) into milliseconds.
///
/// Returns `None` for empty or unrecognized values, since utilization is
/// advisory.
fn parse_slurm_duration(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }

    // Split off an optional leading `days-` component.
    let (days, rest) = match value.split_once('-') {
        Some((days, rest)) => (days.parse::<f64>().ok()?, rest),
        None => (0.0, value),
    };

    // The remainder is `HH:MM:SS[.mmm]` or `MM:SS[.mmm]`.
    let parts: Vec<&str> = rest.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [h, m, s] => (
            h.parse::<f64>().ok()?,
            m.parse::<f64>().ok()?,
            s.parse::<f64>().ok()?,
        ),
        [m, s] => (0.0, m.parse::<f64>().ok()?, s.parse::<f64>().ok()?),
        _ => return None,
    };

    let ms = (((days * 24.0 + hours) * 60.0 + minutes) * 60.0 + seconds) * 1_000.0;
    (ms.is_finite() && ms >= 0.0).then_some(ms as u64)
}

/// Represents information about a Slurm job for the monitor.
#[derive(Debug)]
struct Job {
    /// The Crankshaft identifier for the job.
    crankshaft_id: u64,
    /// The unique name of the task attempt the job runs.
    name: String,
    /// The last known state of the job.
    state: JobState,
    /// The events associated with the job.
    events: Events,
    /// The node list Slurm last reported for the job, so an unchanged value is
    /// not parsed (or warned about) again.
    node_list: String,
    /// Every execution host reported for the job, in first-seen order; empty
    /// until reported.
    ///
    /// A requeued job keeps its job ID, so the hosts it ran on before a
    /// requeue are kept, as one of them may be at fault.
    hosts: Vec<String>,
    /// The channel to notify of the completion of the job; provides the job's
    /// exit code.
    completed: oneshot::Sender<Result<JobExitCode>>,
}

/// State used by the Slurm task monitor.
#[derive(Debug)]
struct MonitorState {
    /// The map of jobs being monitored.
    ///
    /// The key is the Slurm job identifier.
    jobs: HashMap<u64, Job>,
}

impl MonitorState {
    /// Constructs a new monitor state.
    fn new() -> Self {
        Self {
            jobs: HashMap::new(),
        }
    }

    /// Adds a new job to the monitor state.
    fn add_job(
        &mut self,
        job_id: u64,
        crankshaft_id: TaskId,
        name: &str,
        events: &Events,
        completed: oneshot::Sender<Result<JobExitCode>>,
    ) {
        let prev = self.jobs.insert(
            job_id,
            Job {
                crankshaft_id,
                name: name.to_string(),
                state: JobState::Pending,
                events: events.clone(),
                node_list: String::new(),
                hosts: Vec::new(),
                completed,
            },
        );

        if prev.is_some() {
            warn!(
                "encountered duplicate Slurm job id `{job_id}`: tasks may not be monitored \
                 correctly"
            );
        }
    }

    /// Update the jobs based on the current output of `sacct`.
    ///
    /// This is also responsible for sending "task started" events.
    fn update_jobs(&mut self, output: &str) {
        let mut step_usage = HashMap::<u64, TaskResourceUsage>::new();
        let mut batch_exit_codes = HashMap::<u64, JobExitCode>::new();
        for line in output.lines() {
            let mut fields = line.split('|');
            let Some((job_id, step)) = fields.next().and_then(|id| id.split_once('.')) else {
                continue;
            };
            let Ok(job_id) = job_id.parse() else {
                continue;
            };
            let Ok(record) = JobRecord::new(job_id, fields) else {
                continue;
            };
            merge_slurm_usage(step_usage.entry(job_id).or_default(), record.utilization());
            if step == "batch"
                && let Some(exit_code) = record.exit_code
            {
                batch_exit_codes.insert(job_id, exit_code);
            }
        }

        for line in output.lines() {
            let mut fields = line.split('|');

            // Attempt to locate a job identifier field
            let Some(job_id) = fields.next() else {
                continue;
            };

            // Ignore job identifiers that contain steps
            if job_id.contains('.') {
                continue;
            }

            // Parse the job id or continue if unknown
            let Ok(job_id) = job_id.parse() else {
                continue;
            };

            let record = match JobRecord::new(job_id, fields) {
                Ok(record) => record,
                Err(e) => {
                    // Fail the job, if it is being monitored, and continue
                    if let Some(job) = self.jobs.remove(&job_id) {
                        let _ = job.completed.send(Err(e));
                    }
                    continue;
                }
            };

            let Some(job) = self.jobs.get_mut(&job_id) else {
                continue;
            };

            // Report the execution hosts when Slurm first reports them, and
            // again when a requeue adds a host; this must precede the removal
            // of a terminated job below. Only a changed node list is parsed, so
            // an unrecognized one is warned about once
            if record.node_list != job.node_list {
                job.node_list = record.node_list.to_string();
                if let Some(hosts) = parse_slurm_node_list(record.node_list)
                    && merge_hosts(&mut job.hosts, hosts)
                {
                    record_hosts(&job.events, &job.name, job.hosts.clone());
                }
            }

            if record.state != job.state {
                // If the job state is now running, send the started event
                if record.state == JobState::Running {
                    send_event!(
                        job.events.crankshaft(),
                        CrankshaftEvent::TaskStarted {
                            id: job.crankshaft_id
                        },
                    );
                }

                if record.state.terminated() {
                    // If the job was not already in a running state, send the
                    // started event now
                    if job.state != JobState::Running {
                        send_event!(
                            job.events.crankshaft(),
                            CrankshaftEvent::TaskStarted {
                                id: job.crankshaft_id
                            },
                        );
                    }

                    let exit_code = record
                        .exit_code
                        .expect("terminated job should have exit code")
                        .for_terminated_job(record.state, batch_exit_codes.get(&job_id).copied());

                    debug!(
                        "Slurm job `{job_id}` has exited with {exit_code}: average virtual memory \
                         size `{avg_mem}`, maximum virtual memory size `{max_mem}`, total CPU \
                         used `{total_cpu}`, system CPU time `{system_cpu}`, user CPU time \
                         `{user_cpu}`",
                        job_id = record.job_id,
                        avg_mem = record.avg_vm_size,
                        max_mem = record.max_vm_size,
                        total_cpu = record.total_cpu,
                        system_cpu = record.system_cpu,
                        user_cpu = record.user_cpu,
                    );

                    let job = self.jobs.remove(&job_id).unwrap();

                    // Report Slurm utilization when the attempt succeeds,
                    // fails, or is canceled.
                    let mut usage = record.utilization();
                    if let Some(step_usage) = step_usage.remove(&job_id) {
                        merge_slurm_usage(&mut usage, step_usage);
                    }
                    if !usage.is_empty() {
                        send_event!(
                            job.events.crankshaft(),
                            CrankshaftEvent::TaskResourceUsage {
                                id: job.crankshaft_id,
                                usage,
                            },
                        );
                    }

                    // A job that Slurm ended (such as `OUT_OF_MEMORY` or
                    // `TIMEOUT`) reports its state as the reason. `FAILED`
                    // means only that the command exited with a non-zero
                    // code, which the exit status already reports.
                    if !matches!(record.state, JobState::Completed | JobState::Failed) {
                        report_termination_reason(
                            &job.events,
                            &job.name,
                            record.state.slurm_name(),
                        );
                    }

                    let _ = job.completed.send(Ok(exit_code));
                    continue;
                } else {
                    debug!(
                        "Slurm job `{id}` is now in the `{state}` state",
                        id = record.job_id,
                        state = record.state
                    );
                }

                job.state = record.state;
            }
        }
    }
}

/// Represents a submitted Slurm job.
#[derive(Debug)]
struct SubmittedJob {
    /// The identifier for the Slurm job.
    id: u64,
    /// The receiver for when the job completes.
    completed: oneshot::Receiver<Result<JobExitCode>>,
}

/// The monitor is responsible for periodically querying Slurm for job state and
/// sending task events.
#[derive(Debug, Clone)]
struct Monitor {
    /// The state of the monitor.
    state: Arc<Mutex<MonitorState>>,
    /// A sender for notifying that the last cloned reference to this monitor
    /// has been dropped.
    _drop: Arc<oneshot::Sender<()>>,
}

impl Monitor {
    /// Constructs a new Slurm monitor using the given update interval.
    fn new(interval: Duration) -> Self {
        let (tx, rx) = oneshot::channel();
        let state = Arc::new(Mutex::new(MonitorState::new()));
        tokio::spawn(Self::monitor(state.clone(), interval, rx));

        Self {
            state,
            _drop: Arc::new(tx),
        }
    }

    /// Submits a new Slurm job with the monitor by spawning `sbatch`.
    ///
    /// Upon success, returns information about the submitted job.
    async fn submit_job(
        &self,
        config: &SlurmApptainerBackendConfig,
        request: &ExecuteTaskRequest<'_>,
        crankshaft_id: TaskId,
        command_path: &Path,
    ) -> Result<SubmittedJob> {
        let task_name = request.name.to_string();

        let mut command = Command::new("sbatch");

        // If a Slurm partition has been configured, specify it. Otherwise, the
        // job will end up on the cluster's default partition.
        if let Some(partition) =
            config.slurm_partition_for_task(request.requirements, request.hints)
        {
            command.arg("--partition").arg(&partition.name);
        }

        // If GPUs are required, use the gpu helper to determine the count and
        // pass it to `sbatch` via `--gpus-per-task`.
        if let Some(gpu_count) =
            requirements::gpu(request.inputs, request.requirements, request.hints)
        {
            command.arg(format!("--gpus-per-task={gpu_count}"));
        }

        // Add any user-configured extra arguments.
        command.args(&config.sbatch.args);

        // Evaluate the conditional args
        // First one that evaluates to `true` wins
        for conditional in &config.sbatch.conditional {
            if conditional.condition.evaluate(request).await? {
                command.args(&conditional.args);
                break;
            }
        }

        // Format a name for the Slurm job
        let job_name = format!(
            "{prefix}{sep}{task_name}",
            prefix = config.job_name_prefix.as_deref().unwrap_or(""),
            sep = if config.job_name_prefix.is_some() {
                "-"
            } else {
                ""
            }
        );

        // The path for the Slurm-level stdout and stderr. This primarily
        // contains the job report, as we redirect Apptainer and WDL
        // output separately.
        let slurm_stdout_path = request.attempt_dir.join("slurm.stdout");
        let slurm_stderr_path = request.attempt_dir.join("slurm.stderr");

        command
            .arg("--job-name")
            .arg(&job_name)
            // Send Slurm job stdout and stderr streams to these files. Since we redirect the
            // Apptainer invocation's stdio to separate files, this will typically not contain
            // anything, but can be useful for debugging if the scripts get modified.
            .arg("-o")
            .arg(slurm_stdout_path)
            .arg("-e")
            .arg(slurm_stderr_path)
            // An explicit task count is required for some options
            .arg("--ntasks=1")
            // CPU request is rounded up to the nearest whole CPU
            .arg(format!(
                "--cpus-per-task={}",
                request.constraints.cpu.ceil() as u64
            ))
            // Memory request is specified per node in mebibytes; we round the request up to the
            // next mebibyte.
            //
            // Note that the Slurm documentation says "megabyte" (i.e., the base-10 unit), but
            // the other explanations of the unit suffixes in the first-party documentation show
            // the use of base-2 units, and multiple third-party sources available through
            // online searches back the base-2 interpretation, for example:
            //
            // https://info.nrao.edu/computing/guide/cluster-processing/appendix/memory-options
            // https://wcmscu.atlassian.net/wiki/spaces/WIKI/pages/327731/Using+Slurm
            .arg(format!(
                "--mem={}M",
                (request.constraints.memory as f64 / bytesize::MIB as f64).ceil() as u64
            ))
            .arg(command_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Write the full `sbatch` command to the attempt directory
        write_sbatch_command_file(request.attempt_dir, &command).await?;

        trace!(
            "spawning `sbatch` to queue task: `{command:?}`",
            command = command.as_std()
        );

        // `sbatch` is not given a timeout as killing it may leave a submitted
        // job running that is not being monitored; instead, warn if it is slow
        let child = command.spawn().context("failed to spawn `sbatch`")?;
        let output = warn_if_slow(child.wait_with_output(), || {
            format!("submitting task `{task_name}` with `sbatch`")
        })
        .await
        .context("failed to wait for `sbatch` to exit")?;
        if !output.status.success() {
            bail!(
                "failed to submit Slurm job with `sbatch` ({status})\n{stderr}",
                status = output.status,
                stderr = str::from_utf8(&output.stderr)
                    .unwrap_or("<output not UTF-8>")
                    .trim()
            );
        }

        let stdout =
            str::from_utf8(&output.stdout).map_err(|_| anyhow!("`sbatch` output was not UTF-8"))?;

        let mut job_id = None;
        for line in stdout.lines() {
            if let Some(id) = line.trim().strip_prefix("Submitted batch job ") {
                job_id = Some(
                    id.parse()
                        .context("`sbatch` returned an invalid job identifier")?,
                );
            }
        }

        let job_id = job_id.context("`sbatch` did not output a job identifier")?;

        // Write out the job id to the attempt directory
        debug!("task `{task_name}` was queued as Slurm job `{job_id}`");
        record_job_id(
            request.context.events(),
            request.attempt_dir,
            &task_name,
            job_id,
        )
        .await;

        let (tx, rx) = oneshot::channel();
        let mut state = self.state.lock().expect("failed to lock state");
        state.add_job(
            job_id,
            crankshaft_id,
            &task_name,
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
            "Slurm task monitor is starting with polling interval of {interval} seconds",
            interval = interval.as_secs()
        );

        // The timer for reading Slurm job state
        let mut timer = tokio::time::interval(interval);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            select! {
                _ = &mut drop => break,
                _ = timer.tick() => {
                    let jobs = {
                        // If there are no jobs to monitor, do nothing
                        let state = state.lock().expect("failed to lock state");
                        if state.jobs.is_empty() {
                            continue;
                        }

                        state.jobs.keys().join(",")
                    };

                    match Self::read_jobs(&jobs).await.and_then(|output| String::from_utf8(output).context("`sacct` output was not UTF-8")) {
                        Ok(output) => {
                            let mut state = state.lock().expect("failed to lock state");
                            state.update_jobs(&output);
                        }
                        Err(e) => {
                            error!("failed to read Slurm job state: {e:#}");
                        }
                    }
                }
            }
        }

        debug!("Slurm task monitor has shut down");
    }

    /// Reads the current jobs using `sacct`.
    ///
    /// Returns the stdout of `sacct`.
    async fn read_jobs(jobs: &str) -> Result<Vec<u8>> {
        let mut command = Command::new("sacct");
        let command = command
            .arg("-P") // parseable
            .arg("-n") // no header
            .arg("--format") // column format (pipe-delimited with -P)
            .arg(JobRecord::fields())
            .arg("-j")
            .arg(jobs)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        trace!(
            "spawning `sacct` to monitor tasks: `{command:?}`",
            command = command.as_std()
        );

        let output = output_with_timeout(command, SCHEDULER_COMMAND_TIMEOUT).await?;
        if !output.status.success() {
            bail!(
                "`sacct` failed: {status}: {stderr}",
                status = output.status,
                stderr = str::from_utf8(&output.stderr)
                    .unwrap_or("<output not UTF-8>")
                    .trim()
            );
        }

        Ok(output.stdout)
    }
}

/// The experimental Slurm + Apptainer backend.
///
/// See the module-level documentation for details.
pub struct SlurmApptainerBackend {
    /// The shared engine configuration.
    config: Arc<Config>,
    /// The underlying Apptainer runtime to use.
    apptainer: ApptainerRuntime,
    /// The Slurm task monitor.
    monitor: Monitor,
    /// The permits for `sbatch` and `scancel` operations.
    permits: Semaphore,
}

impl SlurmApptainerBackend {
    /// Create a new backend.
    pub async fn new(config: Arc<Config>) -> Result<Self> {
        // Ensure the configured backend is Slurm Apptainer
        let backend_config = config.backend()?;

        let backend_config = backend_config
            .as_slurm_apptainer()
            .context("configured backend is not Slurm Apptainer")?;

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

    /// Kills the given Slurm job.
    async fn kill_job(&self, job_id: u64) -> Result<()> {
        let mut command = Command::new("scancel");
        let command = command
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
            "spawning `scancel` to cancel task: `{command:?}`",
            command = command.as_std()
        );

        let output = output_with_timeout(command, SCHEDULER_COMMAND_TIMEOUT)
            .await
            .with_context(|| format!("failed to run `scancel` for Slurm job `{job_id}`"))?;
        if !output.status.success() {
            bail!(
                "`scancel` failed for Slurm job `{job_id}`: {status}",
                status = output.status
            );
        }

        Ok(())
    }
}

impl TaskExecutionBackend for SlurmApptainerBackend {
    fn name(&self) -> &'static str {
        "slurm_apptainer"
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
            .as_slurm_apptainer()
            .expect("configured backend is not Slurm Apptainer");

        // Determine whether CPU or memory limits are set for this partition,
        // and clamp or deny them as appropriate if the limits are
        // exceeded
        //
        // TODO ACF 2025-10-16: refactor so that we're not duplicating logic
        // here (for the in-WDL `task` values) and below in `spawn` (for
        // the actual resource request)
        if let Some(partition) = backend_config.slurm_partition_for_task(requirements, hints) {
            if let Some(max_cpu) = partition.max_cpu_per_task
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
            if let Some(max_memory) = partition.max_memory_per_task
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

        Ok(super::TaskExecutionConstraints {
            sources,
            // TODO ACF 2025-10-13: populate more meaningful values for these
            // based on the given Slurm partition.
            //
            // sinfo -p <partition> -s --json | jq .sinfo[0].cpus
            // sinfo -p <partition> -s --json | jq .sinfo[0].memory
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
                .as_slurm_apptainer()
                .expect("configured backend is not Slurm Apptainer");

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
                .as_slurm_apptainer()
                .expect("configured backend is not Slurm Apptainer");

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
                // Create the working directory.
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

                // Create an empty file for the task's stderr.
                let stderr_path = request.stderr_path();
                let _ = File::create(&stderr_path).await.with_context(|| {
                    format!(
                        "failed to create stderr file `{path}`",
                        path = stderr_path.display()
                    )
                })?;

                // Write the evaluated WDL command section to a host file.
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

                // Wait for completion or cancellation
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
                            let exit_status = exit_code.into_exit_status();

                            send_event!(
                                request.context.events().crankshaft(),
                                CrankshaftEvent::TaskCompleted {
                                    id: crankshaft_id,
                                    exit_statuses: NonEmpty::new(exit_status),
                                }
                            );

                            exit_code.code()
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
        }
            .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EngineEvent;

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
    fn node_lists_parse_to_plain_hostnames() {
        assert_eq!(parse_slurm_node_list("node01").unwrap(), ["node01"]);
        assert_eq!(
            parse_slurm_node_list("node[01-03]").unwrap(),
            ["node01", "node02", "node03"]
        );
        assert_eq!(
            parse_slurm_node_list("node[08-10,15],gpu5").unwrap(),
            ["node08", "node09", "node10", "node15", "gpu5"]
        );
        assert_eq!(
            parse_slurm_node_list("rack1-n[1-2]").unwrap(),
            ["rack1-n1", "rack1-n2"]
        );
        assert_eq!(parse_slurm_node_list("node01,node01").unwrap(), ["node01"]);
        assert_eq!(parse_slurm_node_list("None assigned"), Some(vec![]));
        assert_eq!(parse_slurm_node_list("(null)"), Some(vec![]));
        assert_eq!(parse_slurm_node_list(""), Some(vec![]));
        assert!(parse_slurm_node_list("node[5-1]").is_none());
        assert!(parse_slurm_node_list("node[1-").is_none());
        assert!(parse_slurm_node_list("node[a-b]").is_none());
        assert!(parse_slurm_node_list("node[1-999999999]").is_none());
        assert_eq!(
            parse_slurm_node_list("rack[1-2]-n[01-02]").unwrap(),
            ["rack1-n01", "rack1-n02", "rack2-n01", "rack2-n02"]
        );
        assert_eq!(
            parse_slurm_node_list("r[1-2]n[3,5]-ib,gpu1").unwrap(),
            ["r1n3-ib", "r1n5-ib", "r2n3-ib", "r2n5-ib", "gpu1"]
        );
        assert!(parse_slurm_node_list("a[1-100]b[1-100]").is_none());
        assert!(parse_slurm_node_list("r[1-2][").is_none());
    }

    #[test]
    fn job_monitor_ignores_malformed_rows_for_unknown_jobs() {
        let mut monitor = MonitorState::new();
        monitor.update_jobs("99|RUNNING");
        assert!(monitor.jobs.is_empty());
    }

    #[test]
    fn job_monitor_reports_hosts_once() {
        let events = Events::default().with_engine(10).with_crankshaft(10);
        let mut receiver = events.subscribe_engine().unwrap();
        let (completed, _completion) = oneshot::channel();
        let mut monitor = MonitorState::new();
        monitor.add_job(42, 7, "task-0", &events, completed);

        monitor.update_jobs("42|PENDING|0:0||||||||None assigned");
        assert!(reported_hosts(&mut receiver).is_empty());

        monitor.update_jobs("42|RUNNING|0:0||||||||node[01-02]");
        monitor.update_jobs("42|RUNNING|0:0||||||||node[01-02]");
        monitor.update_jobs("42|COMPLETED|0:0||||||||node[01-02]");
        assert_eq!(
            reported_hosts(&mut receiver),
            [(
                "task-0".to_string(),
                vec!["node01".to_string(), "node02".to_string()]
            )]
        );
    }

    #[test]
    #[tracing_test::traced_test]
    fn job_monitor_warns_once_about_an_unrecognized_node_list() {
        let events = Events::default().with_engine(10).with_crankshaft(10);
        let mut receiver = events.subscribe_engine().unwrap();
        let (completed, _completion) = oneshot::channel();
        let mut monitor = MonitorState::new();
        monitor.add_job(42, 7, "task-0", &events, completed);

        // The same unrecognized node list on later polls is not warned about
        // again
        monitor.update_jobs("42|RUNNING|0:0||||||||node[1-");
        monitor.update_jobs("42|RUNNING|0:0||||||||node[1-");
        assert!(reported_hosts(&mut receiver).is_empty());
        logs_assert(|lines: &[&str]| {
            match lines
                .iter()
                .filter(|line| line.contains("unrecognized Slurm node list"))
                .count()
            {
                1 => Ok(()),
                n => Err(format!("expected one warning, found {n}")),
            }
        });
    }

    #[test]
    fn job_monitor_reports_hosts_again_when_a_requeued_job_moves() {
        let events = Events::default().with_engine(10).with_crankshaft(10);
        let mut receiver = events.subscribe_engine().unwrap();
        let (completed, _completion) = oneshot::channel();
        let mut monitor = MonitorState::new();
        monitor.add_job(42, 7, "task-0", &events, completed);

        // A requeue keeps the job ID; the job is reallocated elsewhere, and
        // the host it left is kept, as it may be the one at fault
        monitor.update_jobs("42|RUNNING|0:0||||||||node03");
        monitor.update_jobs("42|PENDING|0:0||||||||None assigned");
        monitor.update_jobs("42|RUNNING|0:0||||||||node[11-12]");
        monitor.update_jobs("42|RUNNING|0:0||||||||node[11-12]");
        monitor.update_jobs("42|PENDING|0:0||||||||None assigned");
        monitor.update_jobs("42|RUNNING|0:0||||||||node03");
        assert_eq!(
            reported_hosts(&mut receiver),
            [
                ("task-0".to_string(), vec!["node03".to_string()]),
                (
                    "task-0".to_string(),
                    vec![
                        "node03".to_string(),
                        "node11".to_string(),
                        "node12".to_string()
                    ]
                ),
            ]
        );
    }

    #[test]
    fn job_monitor_reports_hosts_for_jobs_first_seen_terminated() {
        let events = Events::default().with_engine(10).with_crankshaft(10);
        let mut receiver = events.subscribe_engine().unwrap();
        let (completed, _completion) = oneshot::channel();
        let mut monitor = MonitorState::new();
        monitor.add_job(42, 7, "task-0", &events, completed);

        monitor.update_jobs("42|COMPLETED|0:0||||||||node05");
        assert_eq!(
            reported_hosts(&mut receiver),
            [("task-0".to_string(), vec!["node05".to_string()])]
        );
    }

    #[test]
    fn slurm_size_measurements_parse_to_bytes() {
        assert_eq!(parse_slurm_size("123456K"), Some(123456 * 1024));
        assert_eq!(
            parse_slurm_size("1.5M"),
            Some((1.5 * 1024.0 * 1024.0) as u64)
        );
        assert_eq!(parse_slurm_size("2G"), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_slurm_size("1T"), Some(1024u64.pow(4)));

        // A bare number defaults to kibibytes.
        assert_eq!(parse_slurm_size("2048"), Some(2048 * 1024));

        // Empty and unrecognized values are advisory and yield nothing.
        assert_eq!(parse_slurm_size(""), None);
        assert_eq!(parse_slurm_size("-"), None);
        assert_eq!(parse_slurm_size("lots"), None);
    }

    #[test]
    fn slurm_durations_parse_to_milliseconds() {
        assert_eq!(parse_slurm_duration("00:00:01"), Some(1_000));
        assert_eq!(parse_slurm_duration("01:02:03"), Some(3_723_000));
        assert_eq!(parse_slurm_duration("02:03.456"), Some(123_456));
        assert_eq!(
            parse_slurm_duration("1-01:02:03"),
            Some(3_723_000 + 24 * 60 * 60 * 1_000)
        );

        assert_eq!(parse_slurm_duration(""), None);
        assert_eq!(parse_slurm_duration("-"), None);
        assert_eq!(parse_slurm_duration("later"), None);
    }

    #[test]
    fn job_records_build_utilization_snapshots_from_rss_fields() {
        let record = JobRecord {
            job_id: 42,
            state: JobState::Completed,
            exit_code: Some(JobExitCode {
                exit_code: 0,
                signal: 0,
            }),
            total_cpu: "01:00:00",
            system_cpu: "00:10:00",
            user_cpu: "00:50:00",
            max_vm_size: "999999K",
            avg_vm_size: "888888K",
            max_rss: "123456K",
            avg_rss: "100000K",
            node_list: "node01",
        };

        let utilization = record.utilization();
        // Memory comes from the resident set size fields, not virtual sizes.
        assert_eq!(utilization.max_memory, Some(123456 * 1024));
        assert_eq!(utilization.avg_memory, Some(100000 * 1024));
        assert_eq!(utilization.cpu_time_ms, Some(3_600_000));
        assert_eq!(utilization.user_cpu_time_ms, Some(3_000_000));
        assert_eq!(utilization.system_cpu_time_ms, Some(600_000));
    }

    #[test]
    fn job_monitor_uses_step_utilization_when_parent_fields_are_empty() {
        let events = Events::default().with_crankshaft(10);
        let mut receiver = events
            .subscribe_crankshaft()
            .expect("Crankshaft events should be enabled");
        let (completed, _completion) = oneshot::channel();
        let mut monitor = MonitorState::new();
        monitor.add_job(42, 7, "task", &events, completed);

        monitor.update_jobs(
            "42|COMPLETED|0:0||||||||node01\n42.batch|COMPLETED|0:0|01:00:00|00:10:00|00:50:\
             00|||123456K|100000K|node01",
        );

        let usage = std::iter::from_fn(|| receiver.try_recv().ok())
            .find_map(|event| match event {
                CrankshaftEvent::TaskResourceUsage { usage, .. } => Some(usage),
                _ => None,
            })
            .expect("step utilization should be reported");
        assert_eq!(usage.max_memory, Some(123456 * 1024));
        assert_eq!(usage.avg_memory, Some(100000 * 1024));
        assert_eq!(usage.cpu_time_ms, Some(3_600_000));
    }

    #[test]
    fn job_monitor_reports_abnormal_states_as_reasons() {
        let events = Events::default().with_engine(10);
        let mut receiver = events.engine().expect("engine events").subscribe();
        let mut monitor = MonitorState::new();
        let (completed, _completion) = oneshot::channel();
        monitor.add_job(42, 7, "wf-t-x1", &events, completed);
        let (completed, _completion) = oneshot::channel();
        monitor.add_job(43, 8, "wf-u-x1", &events, completed);
        let (completed, _completion) = oneshot::channel();
        monitor.add_job(44, 9, "wf-v-x1", &events, completed);

        monitor.update_jobs(
            "42|OUT_OF_MEMORY|0:125|||||||\n43|COMPLETED|0:0|||||||\n44|FAILED|1:0|||||||",
        );

        let EngineEvent::TaskTerminationReason { name, reason } = receiver.try_recv().unwrap()
        else {
            panic!("expected a `TaskTerminationReason` event");
        };
        assert_eq!(name, "wf-t-x1");
        assert_eq!(reason, "OUT_OF_MEMORY");
        // The jobs that completed or exited non-zero report no reason.
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn job_states_round_trip_through_slurm_names() {
        for (name, state) in JobState::SLURM_NAMES {
            assert_eq!(state.slurm_name(), name);
            assert_eq!(name.parse::<JobState>().unwrap(), state);
        }
    }

    /// Parses a `sacct` exit code.
    fn exit_code(s: &str) -> JobExitCode {
        s.parse().unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn job_exit_codes_convert_to_exit_statuses() {
        use std::os::unix::process::ExitStatusExt as _;

        for (code, expected_code, expected_signal) in [
            ("0:0", Some(0), None),
            ("3:0", Some(3), None),
            ("0:9", None, Some(9)),
            ("0:126", None, Some(126)),
            // Signal 127 would read as a stopped process.
            ("0:127", Some(255), None),
            ("0:128", Some(128), None),
        ] {
            let status = exit_code(code).into_exit_status();
            assert_eq!(status.code(), expected_code, "{code}");
            assert_eq!(status.signal(), expected_signal, "{code}");
        }
    }

    #[test]
    fn terminated_job_exit_codes_are_corrected() {
        let corrected = |code, state, step: Option<&str>| {
            let code = exit_code(code).for_terminated_job(state, step.map(exit_code));
            (code.exit_code, code.signal)
        };

        // Normal ends are kept.
        assert_eq!(corrected("0:0", JobState::Completed, None), (0, 0));
        assert_eq!(corrected("3:0", JobState::Failed, None), (3, 0));
        assert_eq!(corrected("0:15", JobState::Canceled, Some("0:0")), (0, 15));

        // A job Slurm ended with `0:0` uses its batch step, or exit code 1.
        assert_eq!(corrected("0:0", JobState::Timeout, Some("0:15")), (0, 15));
        assert_eq!(corrected("0:0", JobState::NodeFail, Some("0:0")), (1, 0));
        assert_eq!(corrected("0:0", JobState::Canceled, None), (1, 0));

        // Slurm's out-of-memory "signal" is reported as `SIGKILL`.
        assert_eq!(corrected("0:125", JobState::OutOfMemory, None), (0, 9));
        assert_eq!(
            corrected("0:0", JobState::OutOfMemory, Some("0:125")),
            (0, 9)
        );
        // Signal 125 is kept for other states.
        assert_eq!(corrected("0:125", JobState::Canceled, None), (0, 125));
    }

    #[test]
    fn job_monitor_corrects_exit_codes_from_batch_steps() {
        let events = Events::default().with_crankshaft(10);
        let (completed, mut completion) = oneshot::channel();
        let mut monitor = MonitorState::new();
        monitor.add_job(42, 7, "task", &events, completed);

        monitor.update_jobs("42|TIMEOUT|0:0|||||||\n42.batch|CANCELLED|0:15|||||||");

        let code = completion.try_recv().unwrap().unwrap();
        assert_eq!((code.exit_code, code.signal), (0, 15));
        assert_eq!(code.code(), 143);
    }
}
