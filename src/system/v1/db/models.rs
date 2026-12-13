//! Models that back database entities.

use std::fmt;
use std::str::FromStr;

use chrono::DateTime;
use chrono::Utc;
use serde::Deserialize;
use serde::Serialize;
use sqlx::FromRow;
use sqlx::Type as SqlxType;
use utoipa::ToSchema;
use uuid::Uuid;

/// The status of a run.
///
/// A run is created `queued` and only moves forward:
///
/// | From | Allowed next statuses |
/// | --- | --- |
/// | `queued` | `analyzing`, `running`, `canceling`, `failed`, `canceled`, `orphaned` |
/// | `analyzing` | `running`, `canceling`, `failed`, `canceled`, `orphaned` |
/// | `running` | `canceling`, `completed`, `failed`, `canceled`, `orphaned` |
/// | `canceling` | `completed`, `failed`, `canceled`, `orphaned` |
/// | terminal | none |
///
/// A run completes only from `running` or `canceling` (slow cancellation lets
/// running work finish), and only when none of its tasks are unfinished.
/// Failing, canceling, or orphaning a run closes out its unfinished tasks in
/// the same write, so a terminal run never has unfinished tasks. Repeating
/// the write that produced a terminal status is a no-op that succeeds; any
/// other write leaves the terminal outcome unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, SqlxType)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum RunStatus {
    /// The run is queued for execution.
    Queued,
    /// The run's WDL document is being analyzed.
    ///
    /// Analysis resolves and type checks the document and all of its imports;
    /// it precedes the creation of the run directory and any evaluation.
    Analyzing,
    /// The run is currently running.
    Running,
    /// The run completed successfully.
    Completed,
    /// The run failed with an error.
    Failed,
    /// The run is being canceled.
    ///
    /// This state occurs when slow failing is enabled in Sprocket—the workflow
    /// waits until all currently running tasks and complete before finishing.
    Canceling,
    /// The run was canceled.
    Canceled,
    /// The run was orphaned.
    ///
    /// The process that owned it stopped without reaching a terminal state, so
    /// Sprocket can no longer observe or cancel it. Distinct from `Failed`
    /// because the workflow never reported an error; work already dispatched
    /// to an external backend may still be running.
    Orphaned,
}

impl RunStatus {
    /// Returns `true` if the run has reached its final outcome.
    ///
    /// Adding a status requires updating the SQL status lists in
    /// [`sqlite`](super::sqlite) to match.
    pub fn is_terminal(self) -> bool {
        match self {
            Self::Queued | Self::Analyzing | Self::Running | Self::Canceling => false,
            Self::Completed | Self::Failed | Self::Canceled | Self::Orphaned => true,
        }
    }
}

impl fmt::Display for RunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunStatus::Queued => write!(f, "queued"),
            RunStatus::Analyzing => write!(f, "analyzing"),
            RunStatus::Running => write!(f, "running"),
            RunStatus::Completed => write!(f, "completed"),
            RunStatus::Failed => write!(f, "failed"),
            RunStatus::Canceling => write!(f, "canceling"),
            RunStatus::Canceled => write!(f, "canceled"),
            RunStatus::Orphaned => write!(f, "orphaned"),
        }
    }
}

impl FromStr for RunStatus {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "queued" => Ok(RunStatus::Queued),
            "analyzing" => Ok(RunStatus::Analyzing),
            "running" => Ok(RunStatus::Running),
            "completed" => Ok(RunStatus::Completed),
            "failed" => Ok(RunStatus::Failed),
            "canceling" => Ok(RunStatus::Canceling),
            "canceled" => Ok(RunStatus::Canceled),
            "orphaned" => Ok(RunStatus::Orphaned),
            _ => Err(()),
        }
    }
}

/// The Sprocket command used to submit runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, SqlxType)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum SprocketCommand {
    /// The run was submitted via the `run` command.
    Run,
    /// The run was submitted via an HTTP request to a server.
    Server,
}

impl fmt::Display for SprocketCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SprocketCommand::Run => write!(f, "run"),
            SprocketCommand::Server => write!(f, "server"),
        }
    }
}

impl FromStr for SprocketCommand {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "run" => Ok(SprocketCommand::Run),
            "server" => Ok(SprocketCommand::Server),
            _ => Err(format!("invalid session subcommand: {}", s)),
        }
    }
}

/// Task execution status.
///
/// Each row records one execution attempt; a retry creates a new row rather
/// than reopening the previous one. An attempt only moves forward:
///
/// | From | Allowed next statuses |
/// | --- | --- |
/// | `initializing` | `localizing`, `pending`, `running`, any terminal status |
/// | `localizing` | `pending`, `running`, any terminal status |
/// | `pending` | `running`, any terminal status |
/// | `running` | any terminal status |
/// | terminal | none |
///
/// The first terminal status wins. Metadata that legitimately arrives late
/// (constraints, retry cause, utilization, external ID, and logs) is still
/// recorded on a terminal attempt. An unfinished attempt can only be created
/// while its run is unfinished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, SqlxType)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum TaskStatus {
    /// Task has been created.
    Pending,
    /// The engine is evaluating the task's inputs, command, and requirements.
    ///
    /// This is the first state of a task and precedes both localization and
    /// submission to the execution backend.
    Initializing,
    /// The task's inputs are being transferred.
    ///
    /// Depending on the backend, this means either downloading remote inputs
    /// to the host or digesting and uploading local inputs to remote storage.
    Localizing,
    /// Task is executing.
    Running,
    /// The backend finished executing the attempt. The WDL evaluator still
    /// determines whether the exit status and outputs are acceptable.
    Completed,
    /// Task execution failed.
    Failed,
    /// Task was canceled.
    Canceled,
    /// Task was preempted.
    Preempted,
    /// Task was orphaned along with the run that owned it.
    Orphaned,
    /// Task execution was skipped because a previous result was reused from
    /// the call cache.
    Cached,
}

impl TaskStatus {
    /// Returns `true` if the attempt has reached its final outcome.
    ///
    /// Adding a status requires updating the SQL status lists in
    /// [`sqlite`](super::sqlite) to match.
    pub fn is_terminal(self) -> bool {
        match self {
            Self::Initializing | Self::Localizing | Self::Pending | Self::Running => false,
            Self::Completed
            | Self::Failed
            | Self::Canceled
            | Self::Preempted
            | Self::Orphaned
            | Self::Cached => true,
        }
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskStatus::Pending => write!(f, "pending"),
            TaskStatus::Initializing => write!(f, "initializing"),
            TaskStatus::Localizing => write!(f, "localizing"),
            TaskStatus::Running => write!(f, "running"),
            TaskStatus::Completed => write!(f, "completed"),
            TaskStatus::Failed => write!(f, "failed"),
            TaskStatus::Canceled => write!(f, "canceled"),
            TaskStatus::Preempted => write!(f, "preempted"),
            TaskStatus::Orphaned => write!(f, "orphaned"),
            TaskStatus::Cached => write!(f, "cached"),
        }
    }
}

impl FromStr for TaskStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "initializing" => Ok(TaskStatus::Initializing),
            "localizing" => Ok(TaskStatus::Localizing),
            "pending" => Ok(TaskStatus::Pending),
            "running" => Ok(TaskStatus::Running),
            "completed" => Ok(TaskStatus::Completed),
            "failed" => Ok(TaskStatus::Failed),
            "canceled" => Ok(TaskStatus::Canceled),
            "preempted" => Ok(TaskStatus::Preempted),
            "orphaned" => Ok(TaskStatus::Orphaned),
            "cached" => Ok(TaskStatus::Cached),
            _ => Err(format!("invalid task status: {}", s)),
        }
    }
}

/// Task log source type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, SqlxType)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum LogSource {
    /// Standard output stream.
    Stdout,
    /// Standard error stream.
    Stderr,
}

impl fmt::Display for LogSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogSource::Stdout => write!(f, "stdout"),
            LogSource::Stderr => write!(f, "stderr"),
        }
    }
}

impl FromStr for LogSource {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "stdout" => Ok(LogSource::Stdout),
            "stderr" => Ok(LogSource::Stderr),
            _ => Err(format!("invalid log source: {}", s)),
        }
    }
}

/// Session record grouping related run submissions.
#[derive(Debug, Clone, FromRow)]
pub struct Session {
    /// Unique identifier.
    #[sqlx(try_from = "String")]
    pub uuid: Uuid,
    /// The Sprocket subcommand used to create this session.
    pub subcommand: SprocketCommand,
    /// User or system that created this session.
    pub created_by: String,
    /// Timestamp when the session was created.
    pub created_at: DateTime<Utc>,
    /// Timestamp of the most recent liveness heartbeat recorded by the process
    /// that owns this session.
    ///
    /// `None` for sessions created before heartbeats were introduced.
    pub heartbeat_at: Option<DateTime<Utc>>,
}

/// Run record.
#[derive(Debug, Clone, FromRow)]
pub struct Run {
    /// Unique identifier.
    #[sqlx(try_from = "String")]
    pub uuid: Uuid,
    /// UUID of the session that submitted this run.
    #[sqlx(try_from = "String")]
    pub session_uuid: Uuid,
    /// Name of the run.
    pub name: String,
    /// Source WDL file path or URL.
    pub source: String,
    /// Target task or workflow name being executed.
    ///
    /// This field is `None` when the user did not provide a target and the run
    /// has not yet resolved the target from the WDL document.
    pub target: Option<String>,
    /// Current status.
    pub status: RunStatus,
    /// JSON-encoded inputs.
    pub inputs: String,
    /// JSON-encoded outputs.
    pub outputs: Option<String>,
    /// Error message if run failed.
    pub error: Option<String>,
    /// Path to the run directory.
    ///
    /// This field is `None` when the run has not yet been started and the
    /// directory has not been created.
    pub directory: Option<String>,
    /// Path to the indexed output directory (`null` if not indexed).
    pub index_directory: Option<String>,
    /// JSON-encoded [`RunBackend`](super::RunBackend) describing the execution
    /// backend the run executed on: its configured `name`, its `type`, and
    /// allowlisted, non-secret configuration `info`.
    ///
    /// `None` for runs recorded before backends were tracked or that never
    /// began execution.
    pub backend: Option<String>,
    /// JSON value totaling the bytes transferred while localizing inputs and
    /// delocalizing outputs.
    ///
    /// This is a proxy for data movement, not a billing figure.
    pub transfer_totals: Option<String>,
    /// Timestamp when the run started.
    pub started_at: Option<DateTime<Utc>>,
    /// Timestamp when the run finished.
    pub completed_at: Option<DateTime<Utc>>,
    /// Timestamp when the run was created.
    pub created_at: DateTime<Utc>,
}

/// Index log entry tracking symlink creation for run outputs.
#[derive(Debug, Clone, FromRow)]
pub struct IndexLogEntry {
    /// Unique identifier.
    pub id: i64,
    /// UUID of the run that created this index entry.
    #[sqlx(try_from = "String")]
    pub run_uuid: Uuid,
    /// Path to the symlink in the index directory.
    pub link_path: String,
    /// Path to the actual run output file being symlinked.
    pub target_path: String,
    /// Timestamp when the symlink was created.
    pub created_at: DateTime<Utc>,
}

/// Task execution record.
#[derive(Debug, Clone, FromRow)]
pub struct Task {
    /// Task name from WDL.
    pub name: String,
    /// UUID of the run managing this task.
    #[sqlx(try_from = "String")]
    pub run_uuid: Uuid,
    /// Current task status.
    pub status: TaskStatus,
    /// Exit status from task completion.
    pub exit_status: Option<i32>,
    /// Error message if task failed.
    pub error: Option<String>,
    /// The stable WDL call path shared by every attempt of the same call.
    ///
    /// `None` for rows created before metrics were recorded or observed only
    /// through backend events.
    pub call_id: Option<String>,
    /// The 0-based execution attempt number within the call.
    pub attempt: i64,
    /// JSON snapshot of the resolved execution constraints for this attempt.
    ///
    /// Captured when the attempt is submitted to a backend; `None` when the
    /// attempt never reached one (e.g. served from the call cache).
    pub constraints: Option<String>,
    /// JSON value recording why this attempt was retried.
    ///
    /// Set on the row of the attempt that failed; `None` when the attempt was
    /// not retried.
    pub retry_cause: Option<String>,
    /// JSON snapshot of the resource utilization observed for this attempt.
    ///
    /// CPU and memory come from native scheduler accounting, Docker sampling,
    /// or a cgroup-v2 fallback for Swarm/TES without native usage.
    /// The engine separately measures final local work-directory size.
    /// `None` when no source reports usage.
    pub utilization: Option<String>,
    /// Timestamp when the task was submitted to an execution backend.
    ///
    /// Splits the time before execution into preparation (evaluation and
    /// localization, `created_at` to `submitted_at`) and scheduler queuing
    /// (`submitted_at` to `started_at`).
    pub submitted_at: Option<DateTime<Utc>>,
    /// The ID the execution backend assigned to this attempt.
    ///
    /// The job ID for LSF and Slurm, or the task ID for TES. `None` for other
    /// backends and for attempts that were never submitted.
    pub external_id: Option<String>,
    /// Timestamp when task was created.
    pub created_at: DateTime<Utc>,
    /// Timestamp when task started executing.
    pub started_at: Option<DateTime<Utc>>,
    /// Timestamp when task reached terminal state.
    pub completed_at: Option<DateTime<Utc>>,
}

/// Task log entry for stdout/stderr output.
#[derive(Debug, Clone, FromRow)]
pub struct TaskLog {
    /// Auto-increment ID.
    pub id: i64,
    /// Foreign key: task name.
    pub task_name: String,
    /// Log source.
    pub source: LogSource,
    /// Raw log data chunk.
    pub chunk: Box<[u8]>,
    /// Timestamp when log was received.
    pub created_at: DateTime<Utc>,
}
