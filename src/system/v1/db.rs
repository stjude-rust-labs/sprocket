//! Database schema and operations for provenance tracking in v1.

use std::future::Future;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::DateTime;
use chrono::Utc;
use serde_json::Value;
use thiserror::Error;
use tokio_retry2::Retry;
use tokio_retry2::RetryError;
use tokio_retry2::strategy::ExponentialBackoff;
use uuid::Uuid;

pub mod models;
mod run_backend;
pub mod sqlite;

pub use models::IndexLogEntry;
pub use models::LogSource;
pub use models::Run;
pub use models::RunStatus;
pub use models::Session;
pub use models::SprocketCommand;
pub use models::Task;
pub use models::TaskLog;
pub use models::TaskStatus;
pub use run_backend::RunBackend;
pub use sqlite::SqliteDatabase;

/// Database errors.
#[derive(Debug, Error)]
pub enum DatabaseError {
    /// A database error.
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),

    /// A whoami error.
    #[error(transparent)]
    WhoAmI(#[from] whoami::Error),

    /// A migration error.
    #[error(transparent)]
    Migration(#[from] sqlx::migrate::MigrateError),

    /// An I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// A JSON serialization error.
    #[error(transparent)]
    Json(#[from] serde_json::Error),

    /// Invalid database schema version.
    #[error("invalid database schema version: expected `{expected}`, found `{found}`")]
    InvalidVersion {
        /// Expected version.
        expected: String,
        /// Found version.
        found: String,
    },

    /// Resource not found.
    #[error("{0}")]
    NotFound(String),

    /// A run status write was rejected because the run's current status
    /// cannot move to the requested one.
    ///
    /// This includes any attempt to change a terminal outcome.
    #[error("run `{id}` cannot move from `{from}` to `{to}`")]
    InvalidRunTransition {
        /// The run ID.
        id: Uuid,
        /// The run's current status.
        from: RunStatus,
        /// The requested status.
        to: RunStatus,
    },

    /// A write was rejected because the run already reached a terminal
    /// status.
    ///
    /// Returned for late writes to a run's outcome fields and for attempts to
    /// create an unfinished task under a finished run.
    #[error("run `{id}` already finished with status `{status}`")]
    RunFinished {
        /// The run ID.
        id: Uuid,
        /// The run's terminal status.
        status: RunStatus,
    },

    /// A run completion was rejected because the run has unfinished tasks.
    #[error("run `{id}` cannot complete with {count} unfinished task(s)")]
    UnfinishedTasks {
        /// The run ID.
        id: Uuid,
        /// The number of unfinished tasks.
        count: i64,
    },
}

/// Result type for database operations.
pub type Result<T> = std::result::Result<T, DatabaseError>;

/// A keyset pagination cursor.
///
/// A cursor marks the last record of a page. The next page starts with the
/// first record that sorts after it. Records sort by `created_at`, then by
/// the integer row ID to break ties between records created at the same time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    /// The `created_at` value of the last record, as the text stored in the
    /// database.
    ///
    /// The cursor keeps the stored text instead of a parsed timestamp so
    /// that comparisons in the database match its sort order exactly.
    pub created_at: String,
    /// The integer row ID of the last record.
    pub id: i64,
}

impl Cursor {
    /// Encodes the cursor as an opaque, URL-safe token.
    pub fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(format!("{}:{}", self.id, self.created_at))
    }

    /// Decodes a token created by [`Cursor::encode`].
    ///
    /// Returns `None` if the token is not a valid cursor.
    pub fn decode(token: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
        let text = String::from_utf8(bytes).ok()?;
        let (id, created_at) = text.split_once(':')?;
        if created_at.is_empty() {
            return None;
        }

        Some(Self {
            created_at: created_at.to_string(),
            id: id.parse().ok()?,
        })
    }
}

/// A page of database records.
#[derive(Debug)]
pub struct ListPage<T> {
    /// The records in the page.
    pub records: Vec<T>,
    /// The cursor for the next page, if there are more records.
    pub next: Option<Cursor>,
}

/// A page of database records and the total number of matching records.
#[derive(Debug)]
pub struct ReadPage<T> {
    /// The records in the requested page.
    pub records: Vec<T>,
    /// The total number of matching records before pagination.
    pub total: i64,
    /// The cursor for the next page, if there are more records.
    pub next: Option<Cursor>,
}

impl<T> ReadPage<T> {
    /// Creates a page from a list page and a total count.
    fn new(page: ListPage<T>, total: i64) -> Self {
        Self {
            records: page.records,
            total,
            next: page.next,
        }
    }
}

/// Retry limit for transient SQLite lock errors.
const MAX_LOCK_RETRIES: usize = 10;

/// Returns `true` if `error` represents a transient SQLite busy/locked
/// condition (`SQLITE_BUSY` or `SQLITE_LOCKED`) that is worth retrying, as
/// opposed to a permanent error such as a constraint violation or "not
/// found".
///
/// `sqlx`'s SQLite error `code()` returns the *extended* result code (e.g.
/// `773` for `SQLITE_BUSY_TIMEOUT`), so the primary code is recovered by
/// masking with `0xff` rather than comparing the raw value directly.
fn is_transient_lock_error(error: &DatabaseError) -> bool {
    let DatabaseError::Sqlx(sqlx::Error::Database(db_err)) = error else {
        return false;
    };

    db_err
        .code()
        .and_then(|code| code.parse::<i32>().ok())
        .map(|code| matches!(code & 0xFF, 5 | 6)) // SQLITE_BUSY | SQLITE_LOCKED
        .unwrap_or(false)
}

/// Retries SQLite busy/locked errors with bounded exponential backoff.
///
/// Other errors return immediately. Use for execution writes that must
/// tolerate contention beyond `busy_timeout`. Each backoff delay is capped
/// at 10 seconds, in addition to the time spent waiting on the database.
pub async fn retry_on_lock<T, F, Fut>(operation: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let strategy = ExponentialBackoff::from_millis(500)
        .max_delay(Duration::from_secs(10))
        .take(MAX_LOCK_RETRIES);

    let mut operation = operation;
    Retry::spawn_notify(
        strategy,
        move || {
            let fut = operation();
            async move {
                fut.await.map_err(|e| {
                    if is_transient_lock_error(&e) {
                        RetryError::transient(e)
                    } else {
                        RetryError::permanent(e)
                    }
                })
            }
        },
        |e: &DatabaseError, _| {
            tracing::warn!("database write hit lock contention, retrying: {e}");
        },
    )
    .await
}

/// Parameters for creating a task record.
///
/// See [`Database::create_task`].
#[derive(Debug, Clone, Copy)]
pub struct NewTask<'a> {
    /// The unique name of the task's execution attempt.
    pub name: &'a str,
    /// The UUID of the run managing this task.
    pub run_id: Uuid,
    /// The starting status of the task.
    pub status: TaskStatus,
    /// The stable WDL call path shared by every attempt of the same call.
    ///
    /// `None` when the creation is driven by a backend event, which does not
    /// carry the call id.
    pub call_id: Option<&'a str>,
    /// The 0-based execution attempt number within the call.
    pub attempt: i64,
    /// When the task was first observed.
    pub created_at: DateTime<Utc>,
}

impl<'a> NewTask<'a> {
    /// Creates task parameters for a task observed through a backend event,
    /// which carries neither a call id nor an attempt number.
    pub fn from_backend_event(name: &'a str, run_id: Uuid, status: TaskStatus) -> Self {
        Self {
            name,
            run_id,
            status,
            call_id: None,
            attempt: 0,
            created_at: Utc::now(),
        }
    }
}

/// A buffered task database operation.
///
/// Owns its data until flushed through [`Database::apply_task_writes`].
#[derive(Debug, Clone)]
pub enum TaskWrite {
    /// Create a new task row (or fold into an existing one; see
    /// [`Database::create_task`]).
    Create {
        /// The unique name of the task's execution attempt.
        name: String,
        /// The UUID of the run managing this task.
        run_id: Uuid,
        /// The starting status of the task.
        status: TaskStatus,
        /// The stable WDL call path shared by every attempt of the same
        /// call, if known.
        call_id: Option<String>,
        /// The 0-based execution attempt number within the call.
        attempt: i64,
        /// When the task was first observed, before buffering.
        created_at: DateTime<Utc>,
    },
    /// Advance a task to localizing (see
    /// [`Database::update_task_localizing`]).
    Localizing {
        /// The task's name.
        name: String,
    },
    /// Record resolved execution constraints (see
    /// [`Database::update_task_constraints`]).
    Constraints {
        /// The task's name.
        name: String,
        /// The serialized constraints.
        constraints: String,
    },
    /// Record why a task's execution attempt was retried (see
    /// [`Database::update_task_retry_cause`]).
    RetryCause {
        /// The task's name.
        name: String,
        /// The serialized retry cause.
        cause: String,
    },
    /// Record the ID the execution backend assigned to a task (see
    /// [`Database::update_task_external_id`]).
    ExternalId {
        /// The task's name.
        name: String,
        /// The backend's ID for the task.
        external_id: String,
    },
    /// Merge newly observed resource-utilization fields (see
    /// [`Database::update_task_utilization`]).
    Utilization {
        /// The task's name.
        name: String,
        /// The JSON Merge Patch fragment to apply.
        patch: String,
    },
    /// Advance a task to pending (see [`Database::update_task_pending`]).
    Pending {
        /// The task's name.
        name: String,
        /// When the task was submitted to a backend.
        submitted_at: DateTime<Utc>,
    },
    /// Advance a task to cached (see [`Database::update_task_cached`]).
    Cached {
        /// The task's name.
        name: String,
        /// When the cached result was observed.
        completed_at: DateTime<Utc>,
    },
    /// Advance a task to running (see [`Database::update_task_started`]).
    Started {
        /// The task's name.
        name: String,
        /// When the task started running.
        started_at: DateTime<Utc>,
    },
    /// Advance a task to completed (see [`Database::update_task_completed`]).
    Completed {
        /// The task's name.
        name: String,
        /// The task's exit status, if any.
        exit_status: Option<i32>,
        /// When the task completed.
        completed_at: DateTime<Utc>,
    },
    /// Advance a task to failed (see [`Database::update_task_failed`]).
    Failed {
        /// The task's name.
        name: String,
        /// The error message.
        error: String,
        /// When the task failed.
        completed_at: DateTime<Utc>,
    },
    /// Advance a task to canceled (see [`Database::update_task_canceled`]).
    Canceled {
        /// The task's name.
        name: String,
        /// When the task was canceled.
        completed_at: DateTime<Utc>,
    },
    /// Advance a task to preempted (see
    /// [`Database::update_task_preempted`]).
    Preempted {
        /// The task's name.
        name: String,
        /// When the task was preempted.
        completed_at: DateTime<Utc>,
    },
    /// Append a chunk of task log output (see
    /// [`Database::insert_task_log`]).
    Log {
        /// The task's name.
        name: String,
        /// The log's source stream.
        source: LogSource,
        /// The logged bytes.
        chunk: Vec<u8>,
    },
}

/// A database trait containing needed provenance operations.
///
/// # Lifecycle
///
/// Implementations enforce the run and task attempt transitions documented on
/// [`RunStatus`] and [`TaskStatus`] atomically, so concurrent or late writers
/// cannot move a record backwards or change a terminal outcome:
///
/// - Run status writes that the current status does not allow fail with
///   [`DatabaseError::InvalidRunTransition`], except that repeating the write
///   that produced the current terminal status succeeds without changes.
/// - Late writes to a finished run's timestamps, outputs, or error fail with
///   [`DatabaseError::RunFinished`].
/// - A run completes only when it has no unfinished tasks; otherwise
///   [`DatabaseError::UnfinishedTasks`] is returned. Failing or canceling a run
///   cancels its unfinished tasks in the same write, and orphaning one orphans
///   them.
/// - Unfinished tasks can only be created under unfinished runs.
/// - Task status writes report `false` rather than move an attempt backwards or
///   change its terminal outcome.
#[async_trait]
pub trait Database: Send + Sync {
    /// Create a new session.
    async fn create_session(
        &self,
        id: Uuid,
        subcommand: SprocketCommand,
        created_by: &str,
    ) -> Result<Session>;

    /// Get a session by ID.
    async fn get_session(&self, id: Uuid) -> Result<Option<Session>>;

    /// Get a session by ID, returning an error if it does not exist.
    async fn read_session(&self, id: Uuid) -> Result<Session> {
        self.get_session(id)
            .await?
            .ok_or_else(|| DatabaseError::NotFound(format!("the run with id `{id}` was not found")))
    }

    /// List sessions.
    async fn list_sessions(
        &self,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ListPage<Session>>;

    /// Count total sessions.
    async fn count_sessions(&self) -> Result<i64>;

    /// List sessions and return the total count before pagination.
    async fn read_sessions(
        &self,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ReadPage<Session>> {
        let (page, total) =
            tokio::try_join!(self.list_sessions(limit, after), self.count_sessions())?;
        Ok(ReadPage::new(page, total))
    }

    /// Create a new run.
    ///
    /// The `target` parameter is `None` when the user did not provide a target.
    /// The resolved target should be set later via
    /// [`update_run_target`](Self::update_run_target).
    async fn create_run(
        &self,
        id: Uuid,
        session_id: Uuid,
        name: &str,
        source: &str,
        target: Option<&str>,
        inputs: &str,
    ) -> Result<Run>;

    /// Update run target after resolution.
    ///
    /// Returns `true` if a run was updated, `false` if the run was not found.
    #[must_use = "the return value indicates whether a run was updated"]
    async fn update_run_target(&self, id: Uuid, target: &str) -> Result<bool>;

    /// Update run status.
    ///
    /// Moving to a terminal status behaves like the matching terminal write
    /// (for example, [`fail_run`](Self::fail_run)) with the current time as
    /// the completion time and no new error or outputs.
    ///
    /// Returns [`DatabaseError::NotFound`] if the run does not exist and
    /// [`DatabaseError::InvalidRunTransition`] if the transition is not
    /// allowed.
    async fn update_run_status(&self, id: Uuid, status: RunStatus) -> Result<()>;

    /// Update run started at.
    ///
    /// Returns [`DatabaseError::RunFinished`] if the run already finished.
    async fn update_run_started_at(
        &self,
        id: Uuid,
        started_at: Option<DateTime<Utc>>,
    ) -> Result<()>;

    /// Update run completed at.
    ///
    /// Returns [`DatabaseError::RunFinished`] if the run already finished.
    async fn update_run_completed_at(
        &self,
        id: Uuid,
        completed_at: Option<DateTime<Utc>>,
    ) -> Result<()>;

    /// Update run outputs.
    ///
    /// Returns [`DatabaseError::RunFinished`] if the run already finished.
    async fn update_run_outputs(&self, id: Uuid, outputs: &str) -> Result<()>;

    /// Update run error.
    ///
    /// Returns [`DatabaseError::RunFinished`] if the run already finished.
    async fn update_run_error(&self, id: Uuid, error: &str) -> Result<()>;

    /// Update run directory.
    ///
    /// Returns `true` if a run was updated, `false` if the run was not found.
    #[must_use = "the return value indicates whether a run was updated"]
    async fn update_run_directory(&self, id: Uuid, directory: &str) -> Result<bool>;

    /// Update run index directory.
    ///
    /// Returns `true` if a run was updated, `false` if the run was
    /// not found.
    #[must_use = "the return value indicates whether a run was updated"]
    async fn update_run_index_directory(&self, id: Uuid, index_directory: &str) -> Result<bool>;

    /// Record the execution backend the run executed on.
    ///
    /// Returns `true` if a run was updated, `false` if it was not found.
    #[must_use = "the return value indicates whether a run was updated"]
    async fn update_run_backend(&self, id: Uuid, backend: &RunBackend) -> Result<bool>;

    /// Record the run's transfer byte totals.
    ///
    /// Returns `true` if a run was updated, `false` if it was not found.
    #[must_use = "the return value indicates whether a run was updated"]
    async fn update_run_transfer_totals(&self, id: Uuid, transfer_totals: &str) -> Result<bool>;

    /// Get a run by ID.
    async fn get_run(&self, id: Uuid) -> Result<Option<Run>>;

    /// Get a run by ID, returning an error if it does not exist.
    async fn read_run(&self, id: Uuid) -> Result<Run> {
        self.get_run(id)
            .await?
            .ok_or_else(|| DatabaseError::NotFound(format!("run not found: `{id}`")))
    }

    /// Get parsed outputs for a run.
    async fn read_run_outputs(&self, id: Uuid) -> Result<Option<Value>> {
        let run = self.get_run(id).await?.ok_or_else(|| {
            DatabaseError::NotFound(format!("the run with id `{id}` was not found"))
        })?;

        Ok(run
            .outputs
            .as_ref()
            .and_then(|outputs| serde_json::from_str(outputs).ok()))
    }

    /// List runs with optional filtering and pagination.
    async fn list_runs(
        &self,
        status: Option<RunStatus>,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ListPage<Run>>;

    /// Count runs with optional filtering.
    async fn count_runs(&self, status: Option<RunStatus>) -> Result<i64>;

    /// List runs and return the total count before pagination.
    async fn read_runs(
        &self,
        status: Option<RunStatus>,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ReadPage<Run>> {
        let (page, total) = tokio::try_join!(
            self.list_runs(status, limit, after),
            self.count_runs(status)
        )?;
        Ok(ReadPage::new(page, total))
    }

    /// List runs by session ID.
    async fn list_runs_by_session(&self, session_id: Uuid) -> Result<Vec<Run>>;

    /// Create an index log entry.
    async fn create_index_log_entry(
        &self,
        run_id: Uuid,
        link_path: &str,
        target_path: &str,
    ) -> Result<IndexLogEntry>;

    /// List index log entries by run ID.
    async fn list_index_log_entries_by_run(&self, run_id: Uuid) -> Result<Vec<IndexLogEntry>>;

    /// List the latest index log entry for each unique index path.
    async fn list_latest_index_entries(&self) -> Result<Vec<IndexLogEntry>>;

    /// Create a task record in the given starting status.
    ///
    /// Creation is idempotent: if the task already exists, its current record
    /// and status are returned unchanged, except that a `call_id` is filled in
    /// when the existing row has none and the `attempt` number is raised to
    /// the larger of the two. Engine and Crankshaft events arrive on
    /// independent channels with no ordering between them, so either may be
    /// the first to observe a task, and only the engine's announcement carries
    /// the call id and attempt number.
    ///
    /// Creating a new unfinished task under a finished run returns
    /// [`DatabaseError::RunFinished`].
    async fn create_task(&self, task: NewTask<'_>) -> Result<Task>;

    /// Record the resolved execution constraints for a task.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_constraints(&self, name: &str, constraints: &str) -> Result<bool>;

    /// Record why a task's execution attempt was retried.
    ///
    /// This is set on the row of the attempt that failed, which has usually
    /// already reached a terminal status, so no status guard applies.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_retry_cause(&self, name: &str, cause: &str) -> Result<bool>;

    /// Record the ID the execution backend assigned to a task.
    ///
    /// No status guard applies, since the ID may arrive after the task has
    /// already started.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_external_id(&self, name: &str, external_id: &str) -> Result<bool>;

    /// Merge newly observed resource utilization fields for a task into
    /// whatever has already been recorded.
    ///
    /// `patch` is a JSON object containing only the fields being reported;
    /// it is merged into the existing `utilization` column server-side (as a
    /// [JSON Merge Patch](https://www.rfc-editor.org/rfc/rfc7386)),
    /// so fields reported by one source (e.g. the engine) are not clobbered
    /// by a later report from another source
    /// (e.g. the backend) that doesn't set them. Callers must omit any key
    /// whose value is not currently known, since a JSON Merge Patch
    /// interprets an explicit `null` as "delete this key" rather than "no
    /// information."
    ///
    /// This is recorded at the attempt's termination, which races the
    /// completion event on the other channel, so the row is usually already
    /// in a terminal status and no status guard applies.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_utilization(&self, name: &str, patch: &str) -> Result<bool>;

    /// Advance a task to localizing its inputs.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found or
    /// has already advanced past initializing.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_localizing(&self, name: &str) -> Result<bool>;

    /// Advance a task to pending, meaning it has been submitted to a backend
    /// and is awaiting scheduling.
    ///
    /// Records the submission time (keeping the first observed time if
    /// repeated).
    ///
    /// Returns `true` if a task was updated, `false` if it was not found or
    /// has already advanced past pending.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_pending(&self, name: &str, submitted_at: DateTime<Utc>) -> Result<bool>;

    /// Update a task as served from the call cache.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found or
    /// has already reached a terminal status.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_cached(&self, name: &str, completed_at: DateTime<Utc>) -> Result<bool>;

    /// Update task with started timestamp.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found or
    /// has already advanced past pending.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_started(&self, name: &str, started_at: DateTime<Utc>) -> Result<bool>;

    /// Update task with completion data.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found or
    /// has already reached a terminal status.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_completed(
        &self,
        name: &str,
        exit_status: Option<i32>,
        completed_at: DateTime<Utc>,
    ) -> Result<bool>;

    /// Update task with failure data.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found or
    /// has already reached a terminal status.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_failed(
        &self,
        name: &str,
        error: &str,
        completed_at: DateTime<Utc>,
    ) -> Result<bool>;

    /// Update task as canceled.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found or
    /// has already reached a terminal status.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_canceled(&self, name: &str, completed_at: DateTime<Utc>) -> Result<bool>;

    /// Update task as preempted.
    ///
    /// Returns `true` if a task was updated, `false` if it was not found or
    /// has already reached a terminal status.
    #[must_use = "the return value indicates whether a task was updated"]
    async fn update_task_preempted(&self, name: &str, completed_at: DateTime<Utc>) -> Result<bool>;

    /// Get task by name.
    async fn get_task(&self, name: &str) -> Result<Task>;

    /// Get a task by name.
    async fn read_task(&self, name: &str) -> Result<Task> {
        self.get_task(name).await
    }

    /// List all tasks with pagination and optional filters.
    async fn list_tasks(
        &self,
        run_id: Option<Uuid>,
        status: Option<TaskStatus>,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ListPage<Task>>;

    /// Count total tasks with optional filters.
    async fn count_tasks(&self, run_id: Option<Uuid>, status: Option<TaskStatus>) -> Result<i64>;

    /// List tasks and return the total count before pagination.
    async fn read_tasks(
        &self,
        run_id: Option<Uuid>,
        status: Option<TaskStatus>,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ReadPage<Task>> {
        let (page, total) = tokio::try_join!(
            self.list_tasks(run_id, status, limit, after),
            self.count_tasks(run_id, status)
        )?;
        Ok(ReadPage::new(page, total))
    }

    /// Count the tasks of a run grouped by status.
    ///
    /// Only statuses that have at least one task are returned.
    async fn count_tasks_by_status(&self, run_id: Uuid) -> Result<Vec<(TaskStatus, i64)>>;

    /// Count the tasks of a run grouped by status.
    async fn read_run_task_counts(&self, run_id: Uuid) -> Result<Vec<(TaskStatus, i64)>> {
        self.count_tasks_by_status(run_id).await
    }

    /// Insert a task log entry.
    async fn insert_task_log(&self, task_name: &str, source: LogSource, chunk: &[u8])
    -> Result<()>;

    /// Get task logs with pagination and optional source filter.
    ///
    /// Logs are returned oldest first.
    async fn get_task_logs(
        &self,
        task_name: &str,
        source: Option<LogSource>,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ListPage<TaskLog>>;

    /// Count task logs with optional source filter.
    async fn count_task_logs(&self, task_name: &str, source: Option<LogSource>) -> Result<i64>;

    /// Get task logs and return the total count before pagination.
    async fn read_task_logs(
        &self,
        task_name: &str,
        source: Option<LogSource>,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ReadPage<TaskLog>> {
        self.read_task(task_name).await?;
        let (page, total) = tokio::try_join!(
            self.get_task_logs(task_name, source, limit, after),
            self.count_task_logs(task_name, source)
        )?;
        Ok(ReadPage::new(page, total))
    }

    /// Applies buffered task writes in order.
    ///
    /// Writes that the lifecycle rejects are skipped rather than failing the
    /// batch: a status update that would move an attempt backwards or change
    /// its outcome, the creation of an unfinished task under a finished run,
    /// and logs for a task that does not exist.
    ///
    /// The default implementation uses separate operations without a shared
    /// transaction. Database implementations can override it to use one
    /// transaction for the whole batch.
    async fn apply_task_writes(&self, writes: Vec<TaskWrite>) -> Result<()> {
        for write in writes {
            match write {
                TaskWrite::Create {
                    name,
                    run_id,
                    status,
                    call_id,
                    attempt,
                    created_at,
                } => {
                    let result = self
                        .create_task(NewTask {
                            name: &name,
                            run_id,
                            status,
                            call_id: call_id.as_deref(),
                            attempt,
                            created_at,
                        })
                        .await;
                    match result {
                        Ok(_) | Err(DatabaseError::RunFinished { .. }) => {}
                        Err(e) => return Err(e),
                    }
                }
                TaskWrite::Localizing { name } => {
                    self.update_task_localizing(&name).await?;
                }
                TaskWrite::Constraints { name, constraints } => {
                    self.update_task_constraints(&name, &constraints).await?;
                }
                TaskWrite::RetryCause { name, cause } => {
                    self.update_task_retry_cause(&name, &cause).await?;
                }
                TaskWrite::ExternalId { name, external_id } => {
                    self.update_task_external_id(&name, &external_id).await?;
                }
                TaskWrite::Utilization { name, patch } => {
                    self.update_task_utilization(&name, &patch).await?;
                }
                TaskWrite::Pending { name, submitted_at } => {
                    self.update_task_pending(&name, submitted_at).await?;
                }
                TaskWrite::Cached { name, completed_at } => {
                    self.update_task_cached(&name, completed_at).await?;
                }
                TaskWrite::Started { name, started_at } => {
                    self.update_task_started(&name, started_at).await?;
                }
                TaskWrite::Completed {
                    name,
                    exit_status,
                    completed_at,
                } => {
                    self.update_task_completed(&name, exit_status, completed_at)
                        .await?;
                }
                TaskWrite::Failed {
                    name,
                    error,
                    completed_at,
                } => {
                    self.update_task_failed(&name, &error, completed_at).await?;
                }
                TaskWrite::Canceled { name, completed_at } => {
                    self.update_task_canceled(&name, completed_at).await?;
                }
                TaskWrite::Preempted { name, completed_at } => {
                    self.update_task_preempted(&name, completed_at).await?;
                }
                TaskWrite::Log {
                    name,
                    source,
                    chunk,
                } => match self.get_task(&name).await {
                    Ok(_) => self.insert_task_log(&name, source, &chunk).await?,
                    Err(DatabaseError::NotFound(_)) => {}
                    Err(e) => return Err(e),
                },
            }
        }
        Ok(())
    }

    /// Transition a run to `Running` status with `started_at` timestamp.
    ///
    /// A run that is already `canceling` keeps that status, since slow
    /// cancellation may still let it run, but records `started_at`. The first
    /// recorded `started_at` is kept, so repeating the write succeeds without
    /// changes.
    ///
    /// Returns [`DatabaseError::NotFound`] if the run does not exist and
    /// [`DatabaseError::InvalidRunTransition`] if it already finished.
    async fn start_run(&self, id: Uuid, started_at: DateTime<Utc>) -> Result<()>;

    /// Transition a run to `Completed` status with `completed_at` timestamp,
    /// keeping any outputs already recorded.
    ///
    /// See [`complete_run_with_outputs`](Self::complete_run_with_outputs) for
    /// the conditions and errors.
    async fn complete_run(&self, id: Uuid, completed_at: DateTime<Utc>) -> Result<()>;

    /// Transition a run to `Failed` status with error message and
    /// `completed_at` timestamp.
    ///
    /// Cancels the run's unfinished tasks in the same write. Repeating the
    /// write on a failed run succeeds and keeps the first error.
    ///
    /// Returns [`DatabaseError::NotFound`] if the run does not exist and
    /// [`DatabaseError::InvalidRunTransition`] if it already finished with
    /// another status.
    async fn fail_run(&self, id: Uuid, error: &str, completed_at: DateTime<Utc>) -> Result<()>;

    /// Transition a run to `Canceled` status with `completed_at` timestamp.
    ///
    /// Cancels the run's unfinished tasks in the same write. Repeating the
    /// write on a canceled run succeeds without changes.
    ///
    /// Returns [`DatabaseError::NotFound`] if the run does not exist and
    /// [`DatabaseError::InvalidRunTransition`] if it already finished with
    /// another status.
    async fn cancel_run(&self, id: Uuid, completed_at: DateTime<Utc>) -> Result<()>;

    /// Records outputs and marks the run completed at `completed_at` in one
    /// write.
    ///
    /// Only a `running` or `canceling` run with no unfinished tasks can
    /// complete. Repeating the write on a completed run succeeds and keeps the
    /// first outputs and completion time.
    ///
    /// Returns [`DatabaseError::NotFound`] if the run does not exist,
    /// [`DatabaseError::UnfinishedTasks`] if it has unfinished tasks, and
    /// [`DatabaseError::InvalidRunTransition`] if its status does not allow
    /// completion.
    async fn complete_run_with_outputs(
        &self,
        id: Uuid,
        completed_at: DateTime<Utc>,
        outputs: &str,
    ) -> Result<()>;

    /// Records a liveness heartbeat on a session.
    ///
    /// `sprocket server` and `sprocket run` use this to keep their sessions
    /// live.
    async fn heartbeat_session(&self, id: Uuid, at: DateTime<Utc>) -> Result<()>;

    /// Marks non-terminal runs and unfinished task attempts owned by a stale
    /// session `Orphaned`.
    ///
    /// Runs and tasks are marked together, in every unfinished status, so a
    /// crash during analysis, initialization, or localization is also
    /// recovered. Terminal records and records owned by live sessions are left
    /// alone, so repeating the sweep makes no changes.
    ///
    /// A session is stale when it records no heartbeat within `timeout`; one
    /// that never recorded one uses its `created_at`. Its owner can no longer
    /// drive or cancel its runs. Live owners keep their sessions fresh, so this
    /// is safe to run continuously across processes sharing one database.
    ///
    /// Implementations must use a bulk statement per table to avoid the
    /// [`list_runs`](Self::list_runs) page limit.
    ///
    /// Returns the number of runs marked orphaned.
    async fn mark_orphaned_runs(
        &self,
        error: &str,
        timeout: Duration,
        now: DateTime<Utc>,
    ) -> Result<u64>;

    /// Transition a run to `Canceling` status.
    ///
    /// Returns `true` if the run was updated, `false` if it was not found or
    /// has already reached a terminal status.
    ///
    /// Cancellation is requested by signaling the run and then recording the
    /// request, so a run that finishes in between — which is the common case
    /// when the work being canceled is a transfer rather than a task — would
    /// otherwise have its outcome overwritten by the request to cancel it, and
    /// would appear to be canceling forever.
    #[must_use = "the return value indicates whether a run was updated"]
    async fn mark_run_canceling(&self, id: Uuid) -> Result<bool>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trips() {
        let cursor = Cursor {
            created_at: "2026-12-07T10:00:00.123456+00:00".to_string(),
            id: 42,
        };
        let token = cursor.encode();
        assert!(
            token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
        assert_eq!(Cursor::decode(&token), Some(cursor));
    }

    #[test]
    fn cursor_rejects_invalid_tokens() {
        // Not base64.
        assert_eq!(Cursor::decode("not a token!"), None);
        // No separator.
        assert_eq!(Cursor::decode(&URL_SAFE_NO_PAD.encode("42")), None);
        // Non-integer ID.
        assert_eq!(
            Cursor::decode(&URL_SAFE_NO_PAD.encode("x:2026-12-07 10:00:00")),
            None
        );
        // Empty timestamp.
        assert_eq!(Cursor::decode(&URL_SAFE_NO_PAD.encode("42:")), None);
    }
}
