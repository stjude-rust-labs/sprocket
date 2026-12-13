//! SQLite database implementation.

use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use chrono::DateTime;
use chrono::Utc;
use sqlx::FromRow;
use sqlx::Row as _;
use sqlx::SqlitePool;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::sqlite::SqliteJournalMode;
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::sqlite::SqliteRow;
use sqlx::sqlite::SqliteSynchronous;
use uuid::Uuid;

use super::Cursor;
use super::Database;
use super::DatabaseError;
use super::ListPage;
use super::NewTask;
use super::Result;
use super::RunBackend;
use super::TaskWrite;
use super::models::IndexLogEntry;
use super::models::LogSource;
use super::models::Run;
use super::models::RunStatus;
use super::models::Session;
use super::models::SprocketCommand;
use super::models::Task;
use super::models::TaskLog;
use super::models::TaskStatus;

/// Expands to the SQL list of run statuses that are not terminal.
///
/// Must match [`RunStatus::is_terminal`].
macro_rules! unfinished_runs {
    () => {
        "('queued', 'analyzing', 'running', 'canceling')"
    };
}

/// Expands to the SQL list of task statuses that are not terminal.
///
/// Must match [`TaskStatus::is_terminal`].
macro_rules! unfinished_tasks {
    () => {
        "('initializing', 'localizing', 'pending', 'running')"
    };
}

/// Returns the SQL list of run statuses that may move to `to`.
///
/// See [`RunStatus`] for the transitions.
fn run_sources(to: RunStatus) -> &'static str {
    match to {
        RunStatus::Queued => "('queued')",
        RunStatus::Analyzing => "('queued', 'analyzing')",
        RunStatus::Running => "('queued', 'analyzing', 'running')",
        RunStatus::Completed => "('running', 'canceling')",
        RunStatus::Canceling | RunStatus::Failed | RunStatus::Canceled | RunStatus::Orphaned => {
            unfinished_runs!()
        }
    }
}

/// Returns the error for a run that does not exist.
fn run_not_found(id: Uuid) -> DatabaseError {
    DatabaseError::NotFound(format!("the run with id `{id}` was not found"))
}

/// Reads the status of a run, returning [`DatabaseError::NotFound`] if it
/// does not exist.
async fn read_run_status<'e, E>(executor: E, id: Uuid) -> Result<RunStatus>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query_scalar("select status from runs where uuid = ?")
        .bind(id.to_string())
        .fetch_optional(executor)
        .await?
        .ok_or_else(|| run_not_found(id))
}

/// Moves an attempt to `localizing`.
const TASK_LOCALIZING: &str =
    "update tasks set status = ? where name = ? and status = 'initializing'";

/// Moves an attempt to `pending`, keeping the first observed submission time
/// if the update is repeated.
const TASK_PENDING: &str = "update tasks set status = ?, submitted_at = coalesce(submitted_at, ?) \
                            where name = ? and status in ('initializing', 'localizing', 'pending')";

/// Moves an attempt to `running`.
const TASK_STARTED: &str = "update tasks set status = ?, started_at = ? where name = ? and status \
                            in ('initializing', 'localizing', 'pending')";

/// Moves an unfinished attempt to a terminal status with no further details.
const TASK_FINISHED: &str = concat!(
    "update tasks set status = ?, completed_at = ? where name = ? and status in ",
    unfinished_tasks!()
);

/// Moves an unfinished attempt to `completed`.
const TASK_COMPLETED: &str = concat!(
    "update tasks set status = ?, exit_status = ?, completed_at = ? where name = ? and status in ",
    unfinished_tasks!()
);

/// Moves an unfinished attempt to `failed`.
const TASK_FAILED: &str = concat!(
    "update tasks set status = ?, error = ?, completed_at = ? where name = ? and status in ",
    unfinished_tasks!()
);

/// Creates a task, or merges the call ID and attempt number into an existing
/// one.
///
/// The upsert makes this idempotent: a task row is created by whichever event
/// observes the task first, and any later creation leaves the row and its
/// status untouched. Only the engine's announcement carries the call ID and
/// attempt number, so a conflicting insert fills in a missing call ID and
/// raises the attempt number to the larger of the two rather than discarding
/// them.
///
/// A new unfinished task is only inserted under an unfinished run, so a
/// terminal run never gains unfinished tasks.
///
/// Binds the name, status, call ID, attempt, creation time, run ID, status,
/// and name.
macro_rules! create_task_sql {
    ($($returning:literal)?) => {
        concat!(
            "insert into tasks (name, run_id, status, call_id, attempt, created_at) select ?, \
             r.id, ?, ?, ?, ? from runs r where r.uuid = ? and (r.status in ",
            unfinished_runs!(),
            " or ? not in ",
            unfinished_tasks!(),
            " or exists (select 1 from tasks where name = ?)) on conflict(\"name\") do update \
             set call_id = coalesce(tasks.call_id, excluded.call_id), attempt = \
             max(tasks.attempt, excluded.attempt)",
            $($returning)?
        )
    };
}

/// Default page size for pagination.
const DEFAULT_PAGE_SIZE: i64 = 100;

/// Column alias for the cursor's `created_at` text in list queries.
const CURSOR_CREATED_AT: &str = "cursor_created_at";

/// Column alias for the cursor's row ID in list queries.
const CURSOR_ID: &str = "cursor_id";

/// Returns the number of rows to fetch for a page of `limit` records.
///
/// One extra row is fetched to learn whether another page exists without
/// counting the remaining rows.
fn fetch_limit(limit: Option<i64>) -> (i64, i64) {
    let limit = limit.unwrap_or(DEFAULT_PAGE_SIZE).max(0);
    (limit, limit.saturating_add(1))
}

/// Converts rows fetched with [`fetch_limit`] into a page.
///
/// Each row must include the [`CURSOR_CREATED_AT`] and [`CURSOR_ID`]
/// columns. When more than `limit` rows were fetched, the extra row is
/// dropped and the page's cursor points at the last kept record.
fn into_page<T>(mut rows: Vec<SqliteRow>, limit: i64) -> Result<ListPage<T>>
where
    T: for<'r> FromRow<'r, SqliteRow>,
{
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let next = if rows.len() > limit {
        rows.truncate(limit);
        match rows.last() {
            Some(row) => Some(Cursor {
                created_at: row.try_get(CURSOR_CREATED_AT)?,
                id: row.try_get(CURSOR_ID)?,
            }),
            None => None,
        }
    } else {
        None
    };

    let records = rows
        .iter()
        .map(T::from_row)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(ListPage { records, next })
}

/// Store temporary tables and indices in memory for faster operations.
const SQLITE_TEMP_STORE: &str = "memory";

/// Disable memory-mapped I/O to avoid mapping faults on shared filesystems.
const SQLITE_MMAP_SIZE: &str = "0";

/// Set page size to 32KB to reduce I/O operations for sequential scans.
const SQLITE_PAGE_SIZE: &str = "32768";

/// Allocate SQLite's page cache: `page_size` (32KB) x `cache_size` (2000
/// pages) is ~62.5MB.
const SQLITE_CACHE_SIZE: &str = "2000";

/// Enable foreign key constraint enforcement for referential integrity.
const SQLITE_FOREIGN_KEYS: &str = "on";

/// Metadata key for the Sprocket directory schema version.
const VERSION_KEY: &str = "version";

/// Expected Sprocket directory schema version.
const EXPECTED_VERSION: &str = "1";

/// Configure 30-second timeout when database is locked to allow concurrent
/// processes time to complete their writes under heavy parallel access.
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// Limit competing connections because SQLite permits only one writer at a
/// time.
const SQLITE_MAX_CONNECTIONS: u32 = 5;

/// SQLite database implementation.
#[derive(Debug, Clone)]
pub struct SqliteDatabase {
    /// The underlying SQLite connection pool.
    pool: SqlitePool,
}

impl SqliteDatabase {
    /// Create a new SQLite database connection from a path.
    ///
    /// Migrations are run upon a successful connection pool being established.
    pub async fn new(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Pass the path directly: in a URL, characters such as `?` and `#` (for
        // example, in a Windows `\\?\` path) would be read as URL syntax.
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .busy_timeout(SQLITE_BUSY_TIMEOUT)
            // Keep the rollback journal between commits to reduce filesystem
            // metadata operations. Avoid WAL because independent processes
            // previously encountered recovery errors.
            .journal_mode(SqliteJournalMode::Persist)
            .synchronous(SqliteSynchronous::Normal)
            .pragma("temp_store", SQLITE_TEMP_STORE)
            .pragma("mmap_size", SQLITE_MMAP_SIZE)
            .pragma("page_size", SQLITE_PAGE_SIZE)
            .pragma("foreign_keys", SQLITE_FOREIGN_KEYS)
            .pragma("cache_size", SQLITE_CACHE_SIZE);

        let pool = SqlitePoolOptions::new()
            .max_connections(SQLITE_MAX_CONNECTIONS)
            .connect_with(options)
            .await?;
        Self::from_pool(pool).await
    }

    /// Creates a new SQLite connection from an existing pool.
    ///
    /// This method also runs the embedded migrations.
    pub async fn from_pool(pool: SqlitePool) -> Result<Self> {
        sqlx::migrate!("./migrations").run(&pool).await?;

        // Check or initialize version metadata element
        let version: Option<String> =
            sqlx::query_scalar("select value from metadata where key = ?")
                .bind(VERSION_KEY)
                .fetch_optional(&pool)
                .await?;

        match version {
            None => {
                // Initialize version metadata element
                sqlx::query("insert into metadata (key, value) values (?, ?)")
                    .bind(VERSION_KEY)
                    .bind(EXPECTED_VERSION)
                    .execute(&pool)
                    .await?;
            }
            Some(ref v) if v == EXPECTED_VERSION => {
                // Version matches, all good
            }
            Some(v) => {
                return Err(DatabaseError::InvalidVersion {
                    expected: EXPECTED_VERSION.to_string(),
                    found: v,
                });
            }
        }

        Ok(Self { pool })
    }

    /// Get the underlying connection pool.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Moves a run to the terminal status `to` and closes out its unfinished
    /// tasks in one transaction.
    ///
    /// `error` and `outputs` are recorded only when given. A run completes
    /// only when it has no unfinished tasks; failing or canceling a run
    /// cancels its unfinished tasks and orphaning it orphans them. Repeating
    /// the write that produced the current status succeeds without changes,
    /// so the first outcome wins.
    async fn finish_run(
        &self,
        id: Uuid,
        to: RunStatus,
        completed_at: DateTime<Utc>,
        error: Option<&str>,
        outputs: Option<&str>,
    ) -> Result<()> {
        debug_assert!(to.is_terminal(), "`{to}` is not a terminal run status");

        let no_unfinished_tasks = if to == RunStatus::Completed {
            concat!(
                " and not exists (select 1 from tasks t where t.run_id = runs.id and t.status in ",
                unfinished_tasks!(),
                ")"
            )
        } else {
            ""
        };
        let query = format!(
            "update runs set status = ?, completed_at = ?, error = coalesce(?, error), outputs = \
             coalesce(?, outputs) where uuid = ? and status in {sources}{no_unfinished_tasks} \
             returning id",
            sources = run_sources(to),
        );

        let mut tx = self.pool.begin().await?;
        let run: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
            .bind(to)
            .bind(completed_at)
            .bind(error)
            .bind(outputs)
            .bind(id.to_string())
            .fetch_optional(&mut *tx)
            .await?;

        let Some(run) = run else {
            let (from, unfinished): (RunStatus, i64) = sqlx::query_as(concat!(
                "select r.status, (select count(*) from tasks t where t.run_id = r.id and \
                 t.status in ",
                unfinished_tasks!(),
                ") from runs r where r.uuid = ?"
            ))
            .bind(id.to_string())
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| run_not_found(id))?;

            return if from == to {
                Ok(())
            } else if to == RunStatus::Completed && !from.is_terminal() && unfinished > 0 {
                Err(DatabaseError::UnfinishedTasks {
                    id,
                    count: unfinished,
                })
            } else {
                Err(DatabaseError::InvalidRunTransition { id, from, to })
            };
        };

        // A completed run has no unfinished tasks to close.
        let task_status = match to {
            RunStatus::Completed => {
                tx.commit().await?;
                return Ok(());
            }
            RunStatus::Orphaned => TaskStatus::Orphaned,
            _ => TaskStatus::Canceled,
        };
        sqlx::query(concat!(
            "update tasks set status = ?, completed_at = ? where run_id = ? and status in ",
            unfinished_tasks!()
        ))
        .bind(task_status)
        .bind(completed_at)
        .bind(run)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }

    /// Returns the error for an outcome field write that matched no
    /// unfinished run.
    async fn reject_run_field_write(&self, id: Uuid) -> DatabaseError {
        match read_run_status(&self.pool, id).await {
            Ok(status) => DatabaseError::RunFinished { id, status },
            Err(e) => e,
        }
    }
}

#[async_trait]
impl Database for SqliteDatabase {
    async fn create_session(
        &self,
        id: Uuid,
        subcommand: SprocketCommand,
        created_by: &str,
    ) -> Result<Session> {
        debug_assert!(
            !created_by.is_empty(),
            "`created_by` cannot be empty for a session"
        );

        let session: Session = sqlx::query_as(
            "insert into sessions (uuid, subcommand, created_by) values (?, ?, ?) returning uuid, \
             subcommand, created_by, created_at, heartbeat_at",
        )
        .bind(id.to_string())
        .bind(subcommand)
        .bind(created_by)
        .fetch_one(&self.pool)
        .await?;

        Ok(session)
    }

    async fn get_session(&self, id: Uuid) -> Result<Option<Session>> {
        let session: Option<Session> = sqlx::query_as(
            "select uuid, subcommand, created_by, created_at, heartbeat_at from sessions where \
             uuid = ?",
        )
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await?;

        Ok(session)
    }

    async fn list_sessions(
        &self,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ListPage<Session>> {
        let (limit, fetch) = fetch_limit(limit);

        let mut query = String::from(
            "select uuid, subcommand, created_by, created_at, heartbeat_at, cast(created_at as \
             text) as cursor_created_at, id as cursor_id from sessions",
        );
        if after.is_some() {
            query.push_str(" where (created_at, id) < (?, ?)");
        }
        query.push_str(" order by created_at desc, id desc limit ?");

        let mut q = sqlx::query(sqlx::AssertSqlSafe(query));
        if let Some(after) = after {
            q = q.bind(after.created_at.as_str()).bind(after.id);
        }
        let rows = q.bind(fetch).fetch_all(&self.pool).await?;

        into_page(rows, limit)
    }

    async fn count_sessions(&self) -> Result<i64> {
        let count: (i64,) = sqlx::query_as("select count(*) from sessions")
            .fetch_one(&self.pool)
            .await?;

        Ok(count.0)
    }

    async fn create_run(
        &self,
        id: Uuid,
        session_id: Uuid,
        name: &str,
        source: &str,
        target: Option<&str>,
        inputs: &str,
    ) -> Result<Run> {
        debug_assert!(!name.is_empty(), "`name` cannot be empty for a run");
        debug_assert!(!source.is_empty(), "`source` cannot be empty for a run");

        let run: Run = sqlx::query_as(
            "insert into runs (uuid, session_id, name, source, target, status, inputs) select ?, \
             s.id, ?, ?, ?, ?, ? from sessions s where s.uuid = ? returning uuid, (select uuid \
             from sessions where id = session_id) as session_uuid, name, source, target, status, \
             inputs, outputs, error, directory, index_directory, backend, transfer_totals, \
             started_at, completed_at, created_at",
        )
        .bind(id.to_string())
        .bind(name)
        .bind(source)
        .bind(target)
        .bind(RunStatus::Queued)
        .bind(inputs)
        .bind(session_id.to_string())
        .fetch_one(&self.pool)
        .await?;

        Ok(run)
    }

    async fn update_run_target(&self, id: Uuid, target: &str) -> Result<bool> {
        let result = sqlx::query("update runs set target = ? where uuid = ?")
            .bind(target)
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_run_status(&self, id: Uuid, status: RunStatus) -> Result<()> {
        if status.is_terminal() {
            return self.finish_run(id, status, Utc::now(), None, None).await;
        }

        let query = format!(
            "update runs set status = ? where uuid = ? and status in {}",
            run_sources(status)
        );
        let result = sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(status)
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;

        if result.rows_affected() == 0 {
            let from = read_run_status(&self.pool, id).await?;
            return Err(DatabaseError::InvalidRunTransition {
                id,
                from,
                to: status,
            });
        }

        Ok(())
    }

    async fn mark_run_canceling(&self, id: Uuid) -> Result<bool> {
        let result = sqlx::query(concat!(
            "update runs set status = ? where uuid = ? and status in ",
            unfinished_runs!()
        ))
        .bind(RunStatus::Canceling)
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_run_started_at(
        &self,
        id: Uuid,
        started_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        let result = sqlx::query(concat!(
            "update runs set started_at = ? where uuid = ? and status in ",
            unfinished_runs!()
        ))
        .bind(started_at)
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(self.reject_run_field_write(id).await);
        }

        Ok(())
    }

    async fn update_run_completed_at(
        &self,
        id: Uuid,
        completed_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        let result = sqlx::query(concat!(
            "update runs set completed_at = ? where uuid = ? and status in ",
            unfinished_runs!()
        ))
        .bind(completed_at)
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(self.reject_run_field_write(id).await);
        }

        Ok(())
    }

    async fn update_run_outputs(&self, id: Uuid, outputs: &str) -> Result<()> {
        let result = sqlx::query(concat!(
            "update runs set outputs = ? where uuid = ? and status in ",
            unfinished_runs!()
        ))
        .bind(outputs)
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(self.reject_run_field_write(id).await);
        }

        Ok(())
    }

    async fn start_run(&self, id: Uuid, started_at: DateTime<Utc>) -> Result<()> {
        // A concurrent cancellation request keeps the run `canceling`.
        let result = sqlx::query(concat!(
            "update runs set status = case when status = 'canceling' then status else ? end, \
             started_at = coalesce(started_at, ?) where uuid = ? and status in ",
            unfinished_runs!()
        ))
        .bind(RunStatus::Running)
        .bind(started_at)
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            let from = read_run_status(&self.pool, id).await?;
            return Err(DatabaseError::InvalidRunTransition {
                id,
                from,
                to: RunStatus::Running,
            });
        }

        Ok(())
    }

    async fn complete_run(&self, id: Uuid, completed_at: DateTime<Utc>) -> Result<()> {
        self.finish_run(id, RunStatus::Completed, completed_at, None, None)
            .await
    }

    async fn fail_run(&self, id: Uuid, error: &str, completed_at: DateTime<Utc>) -> Result<()> {
        self.finish_run(id, RunStatus::Failed, completed_at, Some(error), None)
            .await
    }

    async fn cancel_run(&self, id: Uuid, completed_at: DateTime<Utc>) -> Result<()> {
        self.finish_run(id, RunStatus::Canceled, completed_at, None, None)
            .await
    }

    async fn complete_run_with_outputs(
        &self,
        id: Uuid,
        completed_at: DateTime<Utc>,
        outputs: &str,
    ) -> Result<()> {
        self.finish_run(id, RunStatus::Completed, completed_at, None, Some(outputs))
            .await
    }

    async fn update_run_error(&self, id: Uuid, error: &str) -> Result<()> {
        let result = sqlx::query(concat!(
            "update runs set error = ? where uuid = ? and status in ",
            unfinished_runs!()
        ))
        .bind(error)
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(self.reject_run_field_write(id).await);
        }

        Ok(())
    }

    async fn update_run_directory(&self, id: Uuid, directory: &str) -> Result<bool> {
        let result = sqlx::query("update runs set directory = ? where uuid = ?")
            .bind(directory)
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_run_index_directory(&self, id: Uuid, index_directory: &str) -> Result<bool> {
        let result = sqlx::query("update runs set index_directory = ? where uuid = ?")
            .bind(index_directory)
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_run_backend(&self, id: Uuid, backend: &RunBackend) -> Result<bool> {
        let result = sqlx::query("update runs set backend = ? where uuid = ?")
            .bind(backend.to_json())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_run_transfer_totals(&self, id: Uuid, transfer_totals: &str) -> Result<bool> {
        let result = sqlx::query("update runs set transfer_totals = ? where uuid = ?")
            .bind(transfer_totals)
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn get_run(&self, id: Uuid) -> Result<Option<Run>> {
        let run: Option<Run> = sqlx::query_as(
            "select r.uuid, s.uuid as session_uuid, r.name, r.source, r.target, r.status, \
             r.inputs, r.outputs, r.error, r.directory, r.index_directory, r.backend, \
             r.transfer_totals, r.started_at, r.completed_at, r.created_at from runs r join \
             sessions s on r.session_id = s.id where r.uuid = ?",
        )
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await?;

        Ok(run)
    }

    async fn list_runs(
        &self,
        status: Option<RunStatus>,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ListPage<Run>> {
        let (limit, fetch) = fetch_limit(limit);

        let mut query = String::from(
            "select r.uuid, s.uuid as session_uuid, r.name, r.source, r.target, r.status, \
             r.inputs, r.outputs, r.error, r.directory, r.index_directory, r.backend, \
             r.transfer_totals, r.started_at, r.completed_at, r.created_at, cast(r.created_at as \
             text) as cursor_created_at, r.id as cursor_id from runs r join sessions s on \
             r.session_id = s.id where 1=1",
        );
        if status.is_some() {
            query.push_str(" and r.status = ?");
        }
        if after.is_some() {
            query.push_str(" and (r.created_at, r.id) < (?, ?)");
        }
        query.push_str(" order by r.created_at desc, r.id desc limit ?");

        let mut q = sqlx::query(sqlx::AssertSqlSafe(query));
        if let Some(status) = status {
            q = q.bind(status);
        }
        if let Some(after) = after {
            q = q.bind(after.created_at.as_str()).bind(after.id);
        }
        let rows = q.bind(fetch).fetch_all(&self.pool).await?;

        into_page(rows, limit)
    }

    async fn count_runs(&self, status: Option<RunStatus>) -> Result<i64> {
        let count: (i64,) = if let Some(status) = status {
            sqlx::query_as("select count(*) from runs where status = ?")
                .bind(status)
                .fetch_one(&self.pool)
                .await?
        } else {
            sqlx::query_as("select count(*) from runs")
                .fetch_one(&self.pool)
                .await?
        };

        Ok(count.0)
    }

    async fn list_runs_by_session(&self, session_id: Uuid) -> Result<Vec<Run>> {
        let runs: Vec<Run> = sqlx::query_as(
            "select r.uuid, s.uuid as session_uuid, r.name, r.source, r.target, r.status, \
             r.inputs, r.outputs, r.error, r.directory, r.index_directory, r.backend, \
             r.transfer_totals, r.started_at, r.completed_at, r.created_at from runs r join \
             sessions s on r.session_id = s.id where s.uuid = ? order by r.created_at",
        )
        .bind(session_id.to_string())
        .fetch_all(&self.pool)
        .await?;

        Ok(runs)
    }

    async fn heartbeat_session(&self, id: Uuid, at: DateTime<Utc>) -> Result<()> {
        sqlx::query("update sessions set heartbeat_at = ? where uuid = ?")
            .bind(at)
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;

        Ok(())
    }

    async fn mark_orphaned_runs(
        &self,
        error: &str,
        timeout: Duration,
        now: DateTime<Utc>,
    ) -> Result<u64> {
        // Saturating: a timeout large enough to underflow the epoch would
        // otherwise panic, and a cutoff at the earliest representable instant
        // matches nothing, which errs toward sweeping less.
        let cutoff = now - chrono::Duration::from_std(timeout).unwrap_or(chrono::Duration::MAX);

        let mut tx = self.pool.begin().await?;

        // `coalesce(heartbeat_at, created_at)` treats a session that never
        // recorded a heartbeat as stale since creation; those predate
        // heartbeat support, so their process cannot still be running. A
        // `sprocket run` from an older binary is swept early for the same
        // reason, until it writes its own terminal status.
        //
        // Both sides go through `unixepoch` because the columns carry
        // different text encodings: `created_at` defaults to SQLite's
        // `current_timestamp` (`YYYY-MM-DD HH:MM:SS`) while `heartbeat_at` and
        // the cutoff are RFC 3339 from sqlx. Compared as text they sort on the
        // separator (`' ' < 'T'`), which would orphan live runs immediately.
        //
        // Tasks are marked first so they don't linger unfinished under an
        // `orphaned` run; this reads the runs' pre-update status.
        sqlx::query(concat!(
            "update tasks set status = ?, error = ?, completed_at = ? where status in ",
            unfinished_tasks!(),
            " and run_id in (select r.id from runs r join sessions s on r.session_id = s.id where \
             unixepoch(coalesce(s.heartbeat_at, s.created_at)) < unixepoch(?) and r.status in ",
            unfinished_runs!(),
            ")"
        ))
        .bind(TaskStatus::Orphaned)
        .bind(error)
        .bind(now)
        .bind(cutoff)
        .execute(&mut *tx)
        .await?;

        // A single bulk statement (not `list_runs`, which pages) so this
        // scales regardless of how many runs were orphaned.
        let result = sqlx::query(concat!(
            "update runs set status = ?, error = ?, completed_at = ? where status in ",
            unfinished_runs!(),
            " and session_id in (select id from sessions where unixepoch(coalesce(heartbeat_at, \
             created_at)) < unixepoch(?))"
        ))
        .bind(RunStatus::Orphaned)
        .bind(error)
        .bind(now)
        .bind(cutoff)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(result.rows_affected())
    }

    async fn create_index_log_entry(
        &self,
        run_id: Uuid,
        link_path: &str,
        target_path: &str,
    ) -> Result<IndexLogEntry> {
        let entry: IndexLogEntry = sqlx::query_as(
            "insert into index_log (run_id, link_path, target_path) select r.id, ?, ? from runs r \
             where r.uuid = ? returning id, (select uuid from runs where id = run_id) as \
             run_uuid, link_path, target_path, created_at",
        )
        .bind(link_path)
        .bind(target_path)
        .bind(run_id.to_string())
        .fetch_one(&self.pool)
        .await?;

        Ok(entry)
    }

    async fn list_index_log_entries_by_run(&self, run_id: Uuid) -> Result<Vec<IndexLogEntry>> {
        let entries: Vec<IndexLogEntry> = sqlx::query_as(
            "select i.id, r.uuid as run_uuid, i.link_path, i.target_path, i.created_at from \
             index_log i join runs r on i.run_id = r.id where r.uuid = ? order by i.created_at",
        )
        .bind(run_id.to_string())
        .fetch_all(&self.pool)
        .await?;

        Ok(entries)
    }

    async fn list_latest_index_entries(&self) -> Result<Vec<IndexLogEntry>> {
        let entries: Vec<IndexLogEntry> = sqlx::query_as(
            "select i.id, r.uuid as run_uuid, i.link_path, i.target_path, i.created_at from \
             latest_index_entries i join runs r on i.run_id = r.id",
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(entries)
    }

    async fn create_task(&self, task: NewTask<'_>) -> Result<Task> {
        let created: Option<Task> = sqlx::query_as(create_task_sql!(
            " returning name, (select uuid from runs where id = run_id) as run_uuid, status, \
             exit_status, error, call_id, attempt, \"constraints\", retry_cause, utilization, \
             submitted_at, external_id, created_at, started_at, completed_at"
        ))
        .bind(task.name)
        .bind(task.status)
        .bind(task.call_id)
        .bind(task.attempt)
        .bind(task.created_at)
        .bind(task.run_id.to_string())
        .bind(task.status)
        .bind(task.name)
        .fetch_optional(&self.pool)
        .await?;

        if let Some(created) = created {
            return Ok(created);
        }

        // Runs never leave a terminal status, so the run rejected above is
        // still finished.
        match read_run_status(&self.pool, task.run_id).await {
            Ok(status) => Err(DatabaseError::RunFinished {
                id: task.run_id,
                status,
            }),
            Err(DatabaseError::NotFound(_)) => Err(sqlx::Error::RowNotFound.into()),
            Err(e) => Err(e),
        }
    }

    async fn update_task_constraints(&self, name: &str, constraints: &str) -> Result<bool> {
        let result = sqlx::query(
            "update tasks
             set \"constraints\" = ?
             where name = ?",
        )
        .bind(constraints)
        .bind(name)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_retry_cause(&self, name: &str, cause: &str) -> Result<bool> {
        // No status guard: the failed attempt has usually already reached a
        // terminal status by the time its retry is announced.
        let result = sqlx::query(
            "update tasks
             set retry_cause = ?
             where name = ?",
        )
        .bind(cause)
        .bind(name)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_external_id(&self, name: &str, external_id: &str) -> Result<bool> {
        let result = sqlx::query(
            "update tasks
             set external_id = ?
             where name = ?",
        )
        .bind(external_id)
        .bind(name)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_utilization(&self, name: &str, patch: &str) -> Result<bool> {
        // No status guard: utilization is recorded at the attempt's
        // termination, which races the completion event on the other channel,
        // so the row is usually already in a terminal status.
        //
        // `json_patch` merges `patch` into the existing column server-side,
        // avoiding a separate `SELECT` + Rust-side merge + `UPDATE` round
        // trip; `coalesce(utilization, '{}')` treats a never-set column the
        // same as an empty object so the first patch simply becomes the
        // stored value.
        let result = sqlx::query(
            "update tasks
             set utilization = json_patch(coalesce(utilization, '{}'), ?)
             where name = ?",
        )
        .bind(patch)
        .bind(name)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_localizing(&self, name: &str) -> Result<bool> {
        let result = sqlx::query(TASK_LOCALIZING)
            .bind(TaskStatus::Localizing)
            .bind(name)
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_pending(&self, name: &str, submitted_at: DateTime<Utc>) -> Result<bool> {
        let result = sqlx::query(TASK_PENDING)
            .bind(TaskStatus::Pending)
            .bind(submitted_at)
            .bind(name)
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_cached(&self, name: &str, completed_at: DateTime<Utc>) -> Result<bool> {
        let result = sqlx::query(TASK_FINISHED)
            .bind(TaskStatus::Cached)
            .bind(completed_at)
            .bind(name)
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_started(&self, name: &str, started_at: DateTime<Utc>) -> Result<bool> {
        let result = sqlx::query(TASK_STARTED)
            .bind(TaskStatus::Running)
            .bind(started_at)
            .bind(name)
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_completed(
        &self,
        name: &str,
        exit_status: Option<i32>,
        completed_at: DateTime<Utc>,
    ) -> Result<bool> {
        let result = sqlx::query(TASK_COMPLETED)
            .bind(TaskStatus::Completed)
            .bind(exit_status)
            .bind(completed_at)
            .bind(name)
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_failed(
        &self,
        name: &str,
        error: &str,
        completed_at: DateTime<Utc>,
    ) -> Result<bool> {
        let result = sqlx::query(TASK_FAILED)
            .bind(TaskStatus::Failed)
            .bind(error)
            .bind(completed_at)
            .bind(name)
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_canceled(&self, name: &str, completed_at: DateTime<Utc>) -> Result<bool> {
        let result = sqlx::query(TASK_FINISHED)
            .bind(TaskStatus::Canceled)
            .bind(completed_at)
            .bind(name)
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_task_preempted(&self, name: &str, completed_at: DateTime<Utc>) -> Result<bool> {
        let result = sqlx::query(TASK_FINISHED)
            .bind(TaskStatus::Preempted)
            .bind(completed_at)
            .bind(name)
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn get_task(&self, name: &str) -> Result<Task> {
        let task: Option<Task> = sqlx::query_as(
            "select t.name, r.uuid as run_uuid, t.status, t.exit_status, t.error,
                    t.call_id, t.attempt, t.\"constraints\", t.retry_cause, t.utilization, \
             t.submitted_at, t.external_id,
                    t.created_at, t.started_at, t.completed_at
             from tasks t join runs r on t.run_id = r.id
             where t.name = ?",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;

        task.ok_or_else(|| DatabaseError::NotFound("not found".to_string()))
    }

    async fn list_tasks(
        &self,
        run_id: Option<Uuid>,
        status: Option<TaskStatus>,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ListPage<Task>> {
        let (limit, fetch) = fetch_limit(limit);

        // Tasks have a text primary key, so the implicit `rowid` breaks ties.
        let mut query = String::from(
            "select t.name, r.uuid as run_uuid, t.status, t.exit_status, t.error,
                    t.call_id, t.attempt, t.\"constraints\", t.retry_cause, t.utilization, \
             t.submitted_at, t.external_id,
                    t.created_at, t.started_at, t.completed_at,
                    cast(t.created_at as text) as cursor_created_at, t.rowid as cursor_id
             from tasks t join runs r on t.run_id = r.id where 1=1",
        );

        if run_id.is_some() {
            query.push_str(" and r.uuid = ?");
        }
        if status.is_some() {
            query.push_str(" and t.status = ?");
        }
        if after.is_some() {
            query.push_str(" and (t.created_at, t.rowid) < (?, ?)");
        }
        query.push_str(" order by t.created_at desc, t.rowid desc limit ?");

        let mut q = sqlx::query(sqlx::AssertSqlSafe(query));

        if let Some(run_id) = run_id {
            q = q.bind(run_id.to_string());
        }
        if let Some(status) = status {
            q = q.bind(status);
        }
        if let Some(after) = after {
            q = q.bind(after.created_at.as_str()).bind(after.id);
        }
        let rows = q.bind(fetch).fetch_all(&self.pool).await?;

        into_page(rows, limit)
    }

    async fn count_tasks(&self, run_id: Option<Uuid>, status: Option<TaskStatus>) -> Result<i64> {
        let mut query =
            String::from("select count(*) from tasks t join runs r on t.run_id = r.id where 1=1");

        if run_id.is_some() {
            query.push_str(" and r.uuid = ?");
        }
        if status.is_some() {
            query.push_str(" and t.status = ?");
        }

        let mut q = sqlx::query_scalar(sqlx::AssertSqlSafe(query));

        if let Some(run_id) = run_id {
            q = q.bind(run_id.to_string());
        }
        if let Some(status) = status {
            q = q.bind(status);
        }

        let count: i64 = q.fetch_one(&self.pool).await?;
        Ok(count)
    }

    async fn count_tasks_by_status(&self, run_id: Uuid) -> Result<Vec<(TaskStatus, i64)>> {
        let counts: Vec<(TaskStatus, i64)> = sqlx::query_as(
            "select t.status, count(*) as count
             from tasks t join runs r on t.run_id = r.id
             where r.uuid = ?
             group by t.status",
        )
        .bind(run_id.to_string())
        .fetch_all(&self.pool)
        .await?;

        Ok(counts)
    }

    async fn insert_task_log(
        &self,
        task_name: &str,
        source: LogSource,
        chunk: &[u8],
    ) -> Result<()> {
        sqlx::query(
            "insert into task_logs (task_name, source, chunk)
             values (?, ?, ?)",
        )
        .bind(task_name)
        .bind(source)
        .bind(chunk)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn get_task_logs(
        &self,
        task_name: &str,
        source: Option<LogSource>,
        limit: Option<i64>,
        after: Option<&Cursor>,
    ) -> Result<ListPage<TaskLog>> {
        let (limit, fetch) = fetch_limit(limit);

        let mut query = String::from(
            "select id, task_name, source, chunk, created_at,
                    cast(created_at as text) as cursor_created_at, id as cursor_id
             from task_logs
             where task_name = ?",
        );

        if source.is_some() {
            query.push_str(" and source = ?");
        }
        if after.is_some() {
            query.push_str(" and (created_at, id) > (?, ?)");
        }
        query.push_str(" order by created_at asc, id asc limit ?");

        let mut q = sqlx::query(sqlx::AssertSqlSafe(query));
        q = q.bind(task_name);

        if let Some(source) = source {
            q = q.bind(source);
        }
        if let Some(after) = after {
            q = q.bind(after.created_at.as_str()).bind(after.id);
        }
        let rows = q.bind(fetch).fetch_all(&self.pool).await?;

        into_page(rows, limit)
    }

    async fn count_task_logs(&self, task_name: &str, source: Option<LogSource>) -> Result<i64> {
        let mut query = String::from(
            "select count(*) from task_logs
             where task_name = ?",
        );

        if source.is_some() {
            query.push_str(" and source = ?");
        }

        let mut q = sqlx::query_scalar(sqlx::AssertSqlSafe(query));
        q = q.bind(task_name);

        if let Some(source) = source {
            q = q.bind(source);
        }

        let count: i64 = q.fetch_one(&self.pool).await?;
        Ok(count)
    }

    async fn apply_task_writes(&self, writes: Vec<TaskWrite>) -> Result<()> {
        if writes.is_empty() {
            return Ok(());
        }

        // Every buffered write is applied against the same open transaction,
        // so a batch that may represent dozens of logically-separate task
        // events shares a single commit instead of paying its cost once per
        // event.
        let mut tx = self.pool.begin().await?;
        for write in &writes {
            apply_task_write(&mut *tx, write).await?;
        }
        tx.commit().await?;

        Ok(())
    }
}

/// Applies a single buffered task write using the given executor.
///
/// Shares its statements with the corresponding per-operation trait methods,
/// so buffered and direct writes enforce the same lifecycle. Writes the
/// lifecycle rejects are skipped rather than failing the batch, including the
/// creation of an unfinished task under a finished run and, since such a task
/// does not exist, its logs.
///
/// Unlike the corresponding per-operation trait methods, task creation here
/// does not `returning` the created row. `TaskMonitorSvc` tracks the state it
/// needs about a task, such as its call id and attempt number, in memory as it
/// buffers writes, rather than reading it back from the database.
async fn apply_task_write<'e, E>(executor: E, write: &TaskWrite) -> Result<()>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let query = match write {
        TaskWrite::Create {
            name,
            run_id,
            status,
            call_id,
            attempt,
            created_at,
        } => sqlx::query(create_task_sql!())
            .bind(name)
            .bind(*status)
            .bind(call_id.as_deref())
            .bind(*attempt)
            .bind(*created_at)
            .bind(run_id.to_string())
            .bind(*status)
            .bind(name),
        TaskWrite::Localizing { name } => sqlx::query(TASK_LOCALIZING)
            .bind(TaskStatus::Localizing)
            .bind(name),
        TaskWrite::Constraints { name, constraints } => sqlx::query(
            "update tasks
             set \"constraints\" = ?
             where name = ?",
        )
        .bind(constraints)
        .bind(name),
        TaskWrite::RetryCause { name, cause } => sqlx::query(
            "update tasks
             set retry_cause = ?
             where name = ?",
        )
        .bind(cause)
        .bind(name),
        TaskWrite::ExternalId { name, external_id } => sqlx::query(
            "update tasks
             set external_id = ?
             where name = ?",
        )
        .bind(external_id)
        .bind(name),
        TaskWrite::Utilization { name, patch } => sqlx::query(
            "update tasks
             set utilization = json_patch(coalesce(utilization, '{}'), ?)
             where name = ?",
        )
        .bind(patch)
        .bind(name),
        TaskWrite::Pending { name, submitted_at } => sqlx::query(TASK_PENDING)
            .bind(TaskStatus::Pending)
            .bind(*submitted_at)
            .bind(name),
        TaskWrite::Cached { name, completed_at } => sqlx::query(TASK_FINISHED)
            .bind(TaskStatus::Cached)
            .bind(*completed_at)
            .bind(name),
        TaskWrite::Started { name, started_at } => sqlx::query(TASK_STARTED)
            .bind(TaskStatus::Running)
            .bind(*started_at)
            .bind(name),
        TaskWrite::Completed {
            name,
            exit_status,
            completed_at,
        } => sqlx::query(TASK_COMPLETED)
            .bind(TaskStatus::Completed)
            .bind(*exit_status)
            .bind(*completed_at)
            .bind(name),
        TaskWrite::Failed {
            name,
            error,
            completed_at,
        } => sqlx::query(TASK_FAILED)
            .bind(TaskStatus::Failed)
            .bind(error)
            .bind(*completed_at)
            .bind(name),
        TaskWrite::Canceled { name, completed_at } => sqlx::query(TASK_FINISHED)
            .bind(TaskStatus::Canceled)
            .bind(*completed_at)
            .bind(name),
        TaskWrite::Preempted { name, completed_at } => sqlx::query(TASK_FINISHED)
            .bind(TaskStatus::Preempted)
            .bind(*completed_at)
            .bind(name),
        TaskWrite::Log {
            name,
            source,
            chunk,
        } => sqlx::query(
            "insert into task_logs (task_name, source, chunk) select name, ?, ? from tasks where \
             name = ?",
        )
        .bind(*source)
        .bind(chunk.as_slice())
        .bind(name),
    };

    query.execute(executor).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn new_connections_wait_for_locks_during_initialization() {
        use sqlx::ConnectOptions as _;

        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let db = SqliteDatabase::new(dir.path().join("startup.db"))
            .await
            .expect("failed to create database");
        let lock = db
            .pool()
            .begin_with("BEGIN EXCLUSIVE")
            .await
            .expect("failed to lock database");
        let options = db.pool().connect_options();
        let mut connecting = std::pin::pin!(options.connect());

        // Hold the lock beyond SQLx's five-second default startup timeout.
        let while_locked = tokio::time::timeout(Duration::from_secs(6), connecting.as_mut()).await;
        lock.rollback().await.expect("failed to unlock database");
        assert!(
            while_locked.is_err(),
            "connection initialization stopped waiting while locked: {while_locked:?}"
        );

        let mut connection = tokio::time::timeout(Duration::from_secs(30), connecting)
            .await
            .expect("connection initialization did not resume after unlocking")
            .expect("failed to initialize connection after unlocking");
        let version: String =
            sqlx::query_scalar("select value from metadata where key = 'version'")
                .fetch_one(&mut connection)
                .await
                .expect("failed to read from initialized connection");
        assert_eq!(version, EXPECTED_VERSION);
    }

    #[sqlx::test]
    async fn connect_with_correct_version(pool: SqlitePool) {
        // Manually insert the correct version
        sqlx::query("insert into metadata (key, value) values (?, ?)")
            .bind(VERSION_KEY)
            .bind(EXPECTED_VERSION)
            .execute(&pool)
            .await
            .expect("failed to insert version");

        // Now connect using `from_pool()` — should succeed without error
        let _db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to connect to database with correct version");
    }

    #[sqlx::test]
    async fn connect_with_incorrect_version(pool: SqlitePool) {
        // Manually insert an incorrect version
        let incorrect_version = "999";
        sqlx::query("insert into metadata (key, value) values (?, ?)")
            .bind(VERSION_KEY)
            .bind(incorrect_version)
            .execute(&pool)
            .await
            .expect("failed to insert version");

        // Now connect using `from_pool()` — should fail with `InvalidVersion`
        // error
        let result = SqliteDatabase::from_pool(pool).await;

        assert!(
            result.is_err(),
            "expected error when connecting with incorrect version"
        );

        match result.unwrap_err() {
            DatabaseError::InvalidVersion { expected, found } => {
                assert_eq!(expected, EXPECTED_VERSION);
                assert_eq!(found, incorrect_version);
            }
            other => panic!("expected `InvalidVersion` error, got: {:?}", other),
        }
    }

    #[sqlx::test]
    async fn create_session(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let id = Uuid::new_v4();
        let subcommand = SprocketCommand::Server;
        let created_by = "test-user";

        let session = db
            .create_session(id, subcommand, created_by)
            .await
            .expect("failed to create session");

        assert_eq!(session.uuid, id);
        assert_eq!(session.subcommand, subcommand);
        assert_eq!(session.created_by, created_by);
    }

    #[sqlx::test]
    async fn get_session(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let id = Uuid::new_v4();
        let session = db
            .create_session(id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let retrieved = db
            .get_session(id)
            .await
            .expect("failed to get session")
            .expect("session not found");

        assert_eq!(retrieved.uuid, session.uuid);
        assert_eq!(retrieved.subcommand, session.subcommand);
        assert_eq!(retrieved.created_by, session.created_by);
    }

    #[sqlx::test]
    async fn list_sessions(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        db.create_session(Uuid::new_v4(), SprocketCommand::Run, "user1")
            .await
            .expect("failed to create session");

        db.create_session(Uuid::new_v4(), SprocketCommand::Server, "user2")
            .await
            .expect("failed to create session");

        db.create_session(Uuid::new_v4(), SprocketCommand::Run, "user3")
            .await
            .expect("failed to create session");

        // Test without filtering
        let sessions = db
            .list_sessions(None, None)
            .await
            .expect("failed to list sessions")
            .records;
        assert_eq!(sessions.len(), 3);

        // Test with limit
        let sessions = db
            .list_sessions(Some(2), None)
            .await
            .expect("failed to list sessions")
            .records;
        assert_eq!(sessions.len(), 2);

        // Test with a cursor
        let first = db
            .list_sessions(Some(1), None)
            .await
            .expect("failed to list sessions");
        assert_eq!(first.records.len(), 1);
        let sessions = db
            .list_sessions(Some(10), first.next.as_ref())
            .await
            .expect("failed to list sessions")
            .records;
        assert_eq!(sessions.len(), 2);
    }

    #[sqlx::test]
    async fn count_sessions(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let count = db.count_sessions().await.expect("failed to count sessions");
        assert_eq!(count, 0);

        db.create_session(Uuid::new_v4(), SprocketCommand::Run, "user1")
            .await
            .expect("failed to create session");

        db.create_session(Uuid::new_v4(), SprocketCommand::Server, "user2")
            .await
            .expect("failed to create session");

        db.create_session(Uuid::new_v4(), SprocketCommand::Run, "user3")
            .await
            .expect("failed to create session");

        let count = db.count_sessions().await.expect("failed to count sessions");
        assert_eq!(count, 3);
    }

    #[sqlx::test]
    async fn create_run(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        let run = db
            .create_run(
                run_id,
                session_id,
                "test-run",
                "test.wdl",
                Some("test_task"),
                "{}",
            )
            .await
            .expect("failed to create run");

        assert_eq!(run.uuid, run_id);
        assert_eq!(run.session_uuid, session_id);
        assert_eq!(run.name, "test-run");
        assert_eq!(run.source, "test.wdl");
        assert_eq!(run.target, Some(String::from("test_task")));
        assert_eq!(run.status, RunStatus::Queued);
    }

    #[sqlx::test]
    async fn update_run_status(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(
            run_id,
            session_id,
            "test-run",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");

        db.update_run_status(run_id, RunStatus::Running)
            .await
            .expect("failed to update run status");

        let run = db
            .get_run(run_id)
            .await
            .expect("failed to get run")
            .unwrap();
        assert_eq!(run.status, RunStatus::Running);
    }

    #[sqlx::test]
    async fn mark_run_canceling_never_overwrites_an_outcome(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        assert!(
            db.mark_run_canceling(run_id)
                .await
                .expect("failed to mark run canceling")
        );

        // A run that reaches its outcome before the cancellation is recorded
        // keeps that outcome; otherwise it would appear to cancel forever.
        db.cancel_run(run_id, Utc::now())
            .await
            .expect("failed to cancel run");
        assert!(
            !db.mark_run_canceling(run_id)
                .await
                .expect("failed to mark run canceling")
        );

        let run = db
            .get_run(run_id)
            .await
            .expect("failed to get run")
            .unwrap();
        assert_eq!(run.status, RunStatus::Canceled);
        assert!(run.completed_at.is_some());
    }

    #[sqlx::test]
    async fn get_run(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        let created_run = db
            .create_run(
                run_id,
                session_id,
                "test-run",
                "test.wdl",
                Some("test_task"),
                "{}",
            )
            .await
            .expect("failed to create run");

        let retrieved_run = db
            .get_run(run_id)
            .await
            .expect("failed to get run")
            .expect("run not found");

        assert_eq!(retrieved_run.uuid, created_run.uuid);
        assert_eq!(retrieved_run.name, created_run.name);
    }

    #[sqlx::test]
    async fn list_runs(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run1_id = Uuid::new_v4();
        db.create_run(
            run1_id,
            session_id,
            "run1",
            "test.wdl",
            Some("task_a"),
            "{}",
        )
        .await
        .expect("failed to create run");

        let run2_id = Uuid::new_v4();
        db.create_run(
            run2_id,
            session_id,
            "run2",
            "test.wdl",
            Some("task_b"),
            "{}",
        )
        .await
        .expect("failed to create run");

        let run3_id = Uuid::new_v4();
        db.create_run(
            run3_id,
            session_id,
            "run3",
            "test.wdl",
            Some("task_c"),
            "{}",
        )
        .await
        .expect("failed to create run");

        // Update one run to a different status
        db.update_run_status(run2_id, RunStatus::Running)
            .await
            .expect("failed to update run status");

        // Test without filtering
        let runs = db
            .list_runs(None, None, None)
            .await
            .expect("failed to list runs")
            .records;
        assert_eq!(runs.len(), 3);

        // Test filtering by status
        let runs = db
            .list_runs(Some(RunStatus::Queued), None, None)
            .await
            .expect("failed to list runs")
            .records;
        assert_eq!(runs.len(), 2);

        let runs = db
            .list_runs(Some(RunStatus::Running), None, None)
            .await
            .expect("failed to list runs")
            .records;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].uuid, run2_id);

        // Test with limit
        let runs = db
            .list_runs(None, Some(2), None)
            .await
            .expect("failed to list runs")
            .records;
        assert_eq!(runs.len(), 2);

        // Test with a cursor
        let first = db
            .list_runs(None, Some(1), None)
            .await
            .expect("failed to list runs");
        assert_eq!(first.records.len(), 1);
        let runs = db
            .list_runs(None, Some(10), first.next.as_ref())
            .await
            .expect("failed to list runs")
            .records;
        assert_eq!(runs.len(), 2);
    }

    #[sqlx::test]
    async fn create_task(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(
            run_id,
            session_id,
            "test-run",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");

        let new_task = NewTask::from_backend_event("my_task", run_id, TaskStatus::Pending);
        let task = db
            .create_task(new_task)
            .await
            .expect("failed to create task");

        assert_eq!(task.name, "my_task");
        assert_eq!(task.run_uuid, run_id);
        assert_eq!(task.status, TaskStatus::Pending);
        assert_eq!(task.created_at, new_task.created_at);
    }

    #[sqlx::test]
    async fn create_task_is_idempotent(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        let original = db
            .create_task(NewTask::from_backend_event(
                "t",
                run_id,
                TaskStatus::Initializing,
            ))
            .await
            .expect("failed to create task");
        assert!(
            db.update_task_started("t", Utc::now())
                .await
                .expect("failed to start task")
        );

        // Whichever event observes the task second must not resurrect it: the
        // engine and Crankshaft channels have no ordering between them.
        let task = db
            .create_task(NewTask::from_backend_event(
                "t",
                run_id,
                TaskStatus::Pending,
            ))
            .await
            .expect("failed to create task");

        assert_eq!(task.status, TaskStatus::Running);
        assert_eq!(task.created_at, original.created_at);
    }

    #[sqlx::test]
    async fn create_task_fills_call_id_and_raises_attempt_on_conflict(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        // A backend event observes the task first, carrying neither a call id
        // nor an attempt number.
        let task = db
            .create_task(NewTask::from_backend_event(
                "wf-t-abc",
                run_id,
                TaskStatus::Pending,
            ))
            .await
            .expect("failed to create task");
        assert_eq!(task.call_id, None);
        assert_eq!(task.attempt, 0);

        // The engine's announcement arrives second and fills them in.
        let task = db
            .create_task(NewTask {
                name: "wf-t-abc",
                run_id,
                status: TaskStatus::Initializing,
                call_id: Some("wf-t"),
                attempt: 2,
                created_at: Utc::now(),
            })
            .await
            .expect("failed to create task");
        assert_eq!(task.call_id.as_deref(), Some("wf-t"));
        assert_eq!(task.attempt, 2);
        // The existing status is untouched.
        assert_eq!(task.status, TaskStatus::Pending);

        // A later backend-driven creation must not erase them.
        let task = db
            .create_task(NewTask::from_backend_event(
                "wf-t-abc",
                run_id,
                TaskStatus::Pending,
            ))
            .await
            .expect("failed to create task");
        assert_eq!(task.call_id.as_deref(), Some("wf-t"));
        assert_eq!(task.attempt, 2);
    }

    #[sqlx::test]
    async fn task_constraints_are_recorded_after_terminal_status(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        db.create_task(NewTask::from_backend_event(
            "t",
            run_id,
            TaskStatus::Initializing,
        ))
        .await
        .expect("failed to create task");

        assert!(
            db.update_task_completed("t", Some(0), Utc::now())
                .await
                .expect("failed to complete task")
        );

        // Engine and backend events arrive on independent channels, so the
        // resolved constraints may be observed after task completion.
        let constraints = r#"{"cpu":4.0,"memory":8589934592}"#;
        assert!(
            db.update_task_constraints("t", constraints)
                .await
                .expect("failed to update constraints")
        );
        assert_eq!(
            db.get_task("t")
                .await
                .expect("failed to get task")
                .constraints
                .as_deref(),
            Some(constraints)
        );
    }

    #[sqlx::test]
    async fn retry_causes_are_recorded_on_terminal_rows(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        db.create_task(NewTask::from_backend_event(
            "t",
            run_id,
            TaskStatus::Initializing,
        ))
        .await
        .expect("failed to create task");

        // The failed attempt has typically already reached a terminal status
        // when its retry is announced; the cause must still be recorded.
        assert!(
            db.update_task_completed("t", Some(137), Utc::now())
                .await
                .expect("failed to complete task")
        );

        let cause = r#"{"kind":"unacceptable_exit_code","code":137}"#;
        assert!(
            db.update_task_retry_cause("t", cause)
                .await
                .expect("failed to update retry cause")
        );
        assert_eq!(
            db.get_task("t")
                .await
                .expect("failed to get task")
                .retry_cause
                .as_deref(),
            Some(cause)
        );

        // An unknown task is reported as not updated.
        assert!(
            !db.update_task_retry_cause("missing", cause)
                .await
                .expect("failed to update retry cause")
        );
    }

    #[sqlx::test]
    async fn submission_times_are_recorded_once(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        for (name, status) in [
            ("engine-first", TaskStatus::Initializing),
            ("backend-first", TaskStatus::Pending),
        ] {
            db.create_task(NewTask::from_backend_event(name, run_id, status))
                .await
                .expect("failed to create task");

            let submitted_at = Utc::now();
            assert!(
                db.update_task_pending(name, submitted_at)
                    .await
                    .expect("failed to update task")
            );
            assert!(
                db.update_task_pending(name, submitted_at + chrono::Duration::seconds(1))
                    .await
                    .expect("failed to repeat submission")
            );

            let task = db.get_task(name).await.expect("failed to get task");
            assert_eq!(task.status, TaskStatus::Pending);
            assert_eq!(task.submitted_at, Some(submitted_at));

            db.update_task_started(name, Utc::now())
                .await
                .expect("failed to start task");
            assert!(
                !db.update_task_pending(name, submitted_at + chrono::Duration::seconds(2))
                    .await
                    .expect("failed to repeat submission after start")
            );

            let task = db.get_task(name).await.expect("failed to get task");
            assert_eq!(task.status, TaskStatus::Running);
            assert_eq!(task.submitted_at, Some(submitted_at));
        }
    }

    #[sqlx::test]
    async fn run_backend_and_transfer_totals_are_recorded(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        let backend = RunBackend::new(
            "hpc",
            &wdl::engine::config::BackendConfig::LsfApptainer {
                config: Default::default(),
            },
        );
        assert!(
            db.update_run_backend(run_id, &backend)
                .await
                .expect("failed to update backend")
        );
        let totals = r#"{"downloaded_bytes":1024,"uploaded_bytes":2048}"#;
        assert!(
            db.update_run_transfer_totals(run_id, totals)
                .await
                .expect("failed to update transfer totals")
        );

        let run = db
            .get_run(run_id)
            .await
            .expect("failed to get run")
            .expect("run should exist");
        assert_eq!(run.backend, Some(backend.to_json()));
        assert_eq!(run.transfer_totals.as_deref(), Some(totals));

        // Unknown runs are reported as not updated.
        assert!(
            !db.update_run_backend(Uuid::new_v4(), &backend)
                .await
                .expect("failed to update backend")
        );
    }

    #[sqlx::test]
    async fn utilization_is_recorded_on_terminal_rows(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        db.create_task(NewTask::from_backend_event(
            "t",
            run_id,
            TaskStatus::Initializing,
        ))
        .await
        .expect("failed to create task");

        // Utilization arrives at termination, racing the completion event on
        // the other channel; it must be recordable on a terminal row.
        assert!(
            db.update_task_completed("t", Some(0), Utc::now())
                .await
                .expect("failed to complete task")
        );

        let utilization = r#"{"max_memory":241172480,"cpu_time_ms":324000}"#;
        assert!(
            db.update_task_utilization("t", utilization)
                .await
                .expect("failed to update utilization")
        );
        assert_eq!(
            db.get_task("t")
                .await
                .expect("failed to get task")
                .utilization
                .as_deref(),
            Some(utilization)
        );

        // A later patch merges new fields in and overwrites fields it shares
        // with the existing value, but leaves fields it doesn't mention.
        let second_source = r#"{"cpu_time_ms":331000,"max_disk":1073741824}"#;
        assert!(
            db.update_task_utilization("t", second_source)
                .await
                .expect("failed to update utilization")
        );
        assert_eq!(
            db.get_task("t")
                .await
                .expect("failed to get task")
                .utilization
                .as_deref(),
            Some(r#"{"max_memory":241172480,"cpu_time_ms":331000,"max_disk":1073741824}"#)
        );

        // An unknown task is reported as not updated.
        assert!(
            !db.update_task_utilization("missing", utilization)
                .await
                .expect("failed to update utilization")
        );
    }

    #[sqlx::test]
    async fn apply_task_writes_applies_a_batch(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        // A representative batch spanning several tasks and operations, as
        // `TaskMonitorSvc` would build one: two tasks created (one directly
        // by the engine, one from a backend event, folded together with its
        // own `pending` transition), a log chunk, and a final status
        // transition, none of which have been applied yet.
        let started_at = Utc::now();
        db.apply_task_writes(vec![
            TaskWrite::Create {
                name: "t1".to_string(),
                run_id,
                status: TaskStatus::Initializing,
                call_id: Some("call.t1".to_string()),
                attempt: 0,
                created_at: started_at,
            },
            TaskWrite::Create {
                name: "t2".to_string(),
                run_id,
                status: TaskStatus::Initializing,
                call_id: None,
                attempt: 0,
                created_at: started_at,
            },
            TaskWrite::Pending {
                name: "t2".to_string(),
                submitted_at: started_at,
            },
            TaskWrite::Log {
                name: "t2".to_string(),
                source: LogSource::Stdout,
                chunk: b"hello".to_vec(),
            },
            TaskWrite::Started {
                name: "t1".to_string(),
                started_at,
            },
        ])
        .await
        .expect("failed to apply task writes");

        let t1 = db.get_task("t1").await.expect("failed to get t1");
        assert_eq!(t1.status, TaskStatus::Running);
        assert_eq!(t1.call_id.as_deref(), Some("call.t1"));

        let t2 = db.get_task("t2").await.expect("failed to get t2");
        assert_eq!(t2.status, TaskStatus::Pending);

        let logs = db
            .get_task_logs("t2", None, None, None)
            .await
            .expect("failed to get task logs")
            .records;
        assert_eq!(logs.len(), 1);
        assert_eq!(&*logs[0].chunk, b"hello");
    }

    #[sqlx::test]
    async fn apply_task_writes_records_constraints_after_completion(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        db.apply_task_writes(vec![
            TaskWrite::Create {
                name: "t".to_string(),
                run_id,
                status: TaskStatus::Initializing,
                call_id: Some("wf.t".to_string()),
                attempt: 0,
                created_at: Utc::now(),
            },
            TaskWrite::Completed {
                name: "t".to_string(),
                exit_status: Some(0),
                completed_at: Utc::now(),
            },
            TaskWrite::Constraints {
                name: "t".to_string(),
                constraints: r#"{"cpu":4.0}"#.to_string(),
            },
        ])
        .await
        .expect("failed to apply task writes");

        assert_eq!(
            db.get_task("t")
                .await
                .expect("failed to get task")
                .constraints
                .as_deref(),
            Some(r#"{"cpu":4.0}"#)
        );
    }

    #[sqlx::test]
    async fn apply_task_writes_is_all_or_nothing(pool: SqlitePool) {
        // A batch that fails partway through must not leave earlier writes
        // in the batch applied: they share a single transaction, so a
        // failure rolls the whole batch back rather than leaving the
        // database in a state no non-batched caller could ever have
        // produced.
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        db.create_task(NewTask::from_backend_event(
            "t",
            run_id,
            TaskStatus::Initializing,
        ))
        .await
        .expect("failed to create task");

        let result = db
            .apply_task_writes(vec![
                TaskWrite::Started {
                    name: "t".to_string(),
                    started_at: Utc::now(),
                },
                // Malformed JSON: `json_patch` fails to parse this, which
                // fails the whole transaction.
                TaskWrite::Utilization {
                    name: "t".to_string(),
                    patch: "not json".to_string(),
                },
            ])
            .await;
        assert!(result.is_err());

        // The `Started` write earlier in the same batch was rolled back
        // along with the failing one.
        let task = db.get_task("t").await.expect("failed to get task");
        assert_eq!(task.status, TaskStatus::Initializing);
        assert!(task.started_at.is_none());
    }

    #[tokio::test]
    async fn new_opens_path_with_url_characters() {
        // A canonical Windows path starts with `\\?\`. Windows file names can't
        // contain `?`, so only Unix uses one in a directory name.
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let name = if cfg!(windows) { "a#b" } else { "a?b#c" };
        let path = dir
            .path()
            .canonicalize()
            .expect("failed to canonicalize temp dir")
            .join(name)
            .join("sprocket.db");
        SqliteDatabase::new(&path)
            .await
            .expect("failed to create database");
        assert!(path.exists(), "database should be at `{}`", path.display());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn concurrent_task_writers_do_not_hit_lock_errors() {
        use std::sync::Arc;

        // Exercises the real, file-backed connection pool (with production
        // pragmas: `PERSIST` journal mode, `busy_timeout`, and the
        // right-sized `max_connections`) under many concurrent writers, each
        // flushing its own batch of task writes for a different task, plus
        // concurrent readers polling task status. This should
        // complete quickly and without any `SQLITE_BUSY`/"database is
        // locked" error on local disk.
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let db: Arc<dyn Database> = Arc::new(
            SqliteDatabase::new(dir.path().join("concurrency.db"))
                .await
                .expect("failed to create database"),
        );

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        const TASKS: usize = 40;

        let writers = (0..TASKS).map(|i| {
            let db = db.clone();
            let name = format!("task-{i}");
            tokio::spawn(async move {
                db.apply_task_writes(vec![
                    TaskWrite::Create {
                        name: name.clone(),
                        run_id,
                        status: TaskStatus::Initializing,
                        call_id: Some(name.clone()),
                        attempt: 0,
                        created_at: Utc::now(),
                    },
                    TaskWrite::Started {
                        name: name.clone(),
                        started_at: Utc::now(),
                    },
                    TaskWrite::Log {
                        name: name.clone(),
                        source: LogSource::Stdout,
                        chunk: b"line one\n".to_vec(),
                    },
                    TaskWrite::Log {
                        name: name.clone(),
                        source: LogSource::Stdout,
                        chunk: b"line two\n".to_vec(),
                    },
                    TaskWrite::Completed {
                        name: name.clone(),
                        exit_status: Some(0),
                        completed_at: Utc::now(),
                    },
                ])
                .await
            })
        });

        let readers = (0..TASKS).map(|i| {
            let db = db.clone();
            tokio::spawn(async move {
                // Readers race writers rather than waiting on them: a
                // not-yet-created task is a normal, expected outcome here,
                // not a failure.
                let _ = db.get_task(&format!("task-{i}")).await;
                let _ = db.count_tasks(Some(run_id), None).await;
            })
        });

        let writer_handles: Vec<_> = writers.collect();
        let reader_handles: Vec<_> = readers.collect();

        let deadline = Duration::from_secs(30);
        let (write_results, _) = tokio::time::timeout(deadline, async {
            (
                futures::future::join_all(writer_handles).await,
                futures::future::join_all(reader_handles).await,
            )
        })
        .await
        .expect("concurrent task writes/reads did not complete within the deadline");

        for outcome in write_results {
            let write_result = outcome.expect("a spawned task panicked");
            write_result.expect("a concurrent task write hit a database error");
        }

        assert_eq!(
            db.count_tasks(Some(run_id), Some(TaskStatus::Completed))
                .await
                .expect("failed to count tasks"),
            TASKS as i64
        );
    }

    #[sqlx::test]
    async fn task_status_only_advances(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        db.create_task(NewTask::from_backend_event(
            "t",
            run_id,
            TaskStatus::Initializing,
        ))
        .await
        .expect("failed to create task");

        assert!(
            db.update_task_localizing("t")
                .await
                .expect("failed to update task")
        );
        assert!(
            db.update_task_pending("t", Utc::now())
                .await
                .expect("failed to update task")
        );

        // A late localizing event must not drag the task backwards.
        assert!(
            !db.update_task_localizing("t")
                .await
                .expect("failed to update task")
        );
        assert_eq!(
            db.get_task("t").await.expect("failed to get task").status,
            TaskStatus::Pending
        );

        assert!(
            db.update_task_started("t", Utc::now())
                .await
                .expect("failed to update task")
        );
        assert!(
            !db.update_task_pending("t", Utc::now())
                .await
                .expect("failed to update task")
        );

        // The first terminal status wins; reconciliation of a finished task is
        // a no-op.
        assert!(
            db.update_task_completed("t", Some(0), Utc::now())
                .await
                .expect("failed to update task")
        );
        assert!(
            !db.update_task_canceled("t", Utc::now())
                .await
                .expect("failed to update task")
        );

        let task = db.get_task("t").await.expect("failed to get task");
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(task.exit_status, Some(0));
    }

    #[sqlx::test]
    async fn update_task_cached_is_terminal(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");

        db.create_task(NewTask::from_backend_event(
            "t",
            run_id,
            TaskStatus::Initializing,
        ))
        .await
        .expect("failed to create task");

        let completed_at = Utc::now();
        assert!(
            db.update_task_cached("t", completed_at)
                .await
                .expect("failed to update task")
        );

        let task = db.get_task("t").await.expect("failed to get task");
        assert_eq!(task.status, TaskStatus::Cached);
        assert!(task.completed_at.is_some());

        assert!(
            !db.update_task_started("t", Utc::now())
                .await
                .expect("failed to update task")
        );
        assert_eq!(
            db.get_task("t").await.expect("failed to get task").status,
            TaskStatus::Cached
        );
    }

    #[sqlx::test]
    async fn get_task(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(
            run_id,
            session_id,
            "test-run",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");

        let created_task = db
            .create_task(NewTask::from_backend_event(
                "my_task",
                run_id,
                TaskStatus::Pending,
            ))
            .await
            .expect("failed to create task");

        let retrieved_task = db.get_task("my_task").await.expect("failed to get task");

        assert_eq!(retrieved_task.name, created_task.name);
        assert_eq!(retrieved_task.run_uuid, created_task.run_uuid);
    }

    #[sqlx::test]
    async fn list_tasks_pages_through_equal_timestamps(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", None, "{}")
            .await
            .expect("failed to create run");

        // Every task has the same `created_at`, so only the row ID orders them.
        let created_at = Utc::now();
        let names: Vec<String> = (0..5).map(|i| format!("task{i}")).collect();
        for name in &names {
            db.create_task(NewTask {
                created_at,
                ..NewTask::from_backend_event(name, run_id, TaskStatus::Pending)
            })
            .await
            .expect("failed to create task");
        }

        let mut paged = Vec::new();
        let mut after = None;
        loop {
            let page = db
                .list_tasks(Some(run_id), None, Some(2), after.as_ref())
                .await
                .expect("failed to list tasks");
            paged.extend(page.records.into_iter().map(|t| t.name));
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }

        // Newest first: the last inserted task has the highest row ID.
        let expected: Vec<String> = names.into_iter().rev().collect();
        assert_eq!(paged, expected);
    }

    #[sqlx::test]
    async fn list_skips_no_rows_when_new_rows_arrive(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        for _ in 0..3 {
            db.create_session(Uuid::new_v4(), SprocketCommand::Run, "test-user")
                .await
                .expect("failed to create session");
        }

        let first = db
            .list_sessions(Some(2), None)
            .await
            .expect("failed to list sessions");
        assert_eq!(first.records.len(), 2);

        // A new session is newer than every listed one, so it must not shift
        // the next page the way an offset would.
        db.create_session(Uuid::new_v4(), SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let second = db
            .list_sessions(Some(2), first.next.as_ref())
            .await
            .expect("failed to list sessions");
        assert_eq!(second.records.len(), 1);
        assert!(second.next.is_none());
        assert!(
            first
                .records
                .iter()
                .all(|s| s.uuid != second.records[0].uuid)
        );
    }

    #[sqlx::test]
    async fn get_task_logs_pages_in_order(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");
        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", None, "{}")
            .await
            .expect("failed to create run");
        db.create_task(NewTask::from_backend_event(
            "my_task",
            run_id,
            TaskStatus::Running,
        ))
        .await
        .expect("failed to create task");

        for i in 0..5u8 {
            db.insert_task_log("my_task", LogSource::Stdout, &[i])
                .await
                .expect("failed to insert log");
        }

        let mut paged = Vec::new();
        let mut after = None;
        loop {
            let page = db
                .get_task_logs("my_task", None, Some(2), after.as_ref())
                .await
                .expect("failed to get task logs");
            paged.extend(page.records.into_iter().map(|l| l.chunk[0]));
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }

        // Oldest first.
        assert_eq!(paged, vec![0, 1, 2, 3, 4]);
    }

    #[sqlx::test]
    async fn list_tasks(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run1_id = Uuid::new_v4();
        db.create_run(
            run1_id,
            session_id,
            "test-run1",
            "test.wdl",
            Some("task_a"),
            "{}",
        )
        .await
        .expect("failed to create run");

        let run2_id = Uuid::new_v4();
        db.create_run(
            run2_id,
            session_id,
            "test-run2",
            "test.wdl",
            Some("task_b"),
            "{}",
        )
        .await
        .expect("failed to create run");

        db.create_task(NewTask::from_backend_event(
            "task1",
            run1_id,
            TaskStatus::Pending,
        ))
        .await
        .expect("failed to create task");

        db.create_task(NewTask::from_backend_event(
            "task2",
            run1_id,
            TaskStatus::Pending,
        ))
        .await
        .expect("failed to create task");

        db.create_task(NewTask::from_backend_event(
            "task3",
            run2_id,
            TaskStatus::Pending,
        ))
        .await
        .expect("failed to create task");

        // Update one task to running status
        db.update_task_started("task2", Utc::now())
            .await
            .expect("failed to update task");

        // Test without filtering
        let tasks = db
            .list_tasks(None, None, None, None)
            .await
            .expect("failed to list tasks")
            .records;
        assert_eq!(tasks.len(), 3);

        // Test filtering by run_id
        let tasks = db
            .list_tasks(Some(run1_id), None, None, None)
            .await
            .expect("failed to list tasks")
            .records;
        assert_eq!(tasks.len(), 2);

        let tasks = db
            .list_tasks(Some(run2_id), None, None, None)
            .await
            .expect("failed to list tasks")
            .records;
        assert_eq!(tasks.len(), 1);

        // Test filtering by status
        let tasks = db
            .list_tasks(None, Some(TaskStatus::Pending), None, None)
            .await
            .expect("failed to list tasks")
            .records;
        assert_eq!(tasks.len(), 2);

        let tasks = db
            .list_tasks(None, Some(TaskStatus::Running), None, None)
            .await
            .expect("failed to list tasks")
            .records;
        assert_eq!(tasks.len(), 1);

        // Test filtering by both run_id and status
        let tasks = db
            .list_tasks(Some(run1_id), Some(TaskStatus::Pending), None, None)
            .await
            .expect("failed to list tasks")
            .records;
        assert_eq!(tasks.len(), 1);

        // Test with limit
        let tasks = db
            .list_tasks(None, None, Some(2), None)
            .await
            .expect("failed to list tasks")
            .records;
        assert_eq!(tasks.len(), 2);

        // Test with a cursor
        let first = db
            .list_tasks(None, None, Some(1), None)
            .await
            .expect("failed to list tasks");
        assert_eq!(first.records.len(), 1);
        let tasks = db
            .list_tasks(None, None, Some(10), first.next.as_ref())
            .await
            .expect("failed to list tasks")
            .records;
        assert_eq!(tasks.len(), 2);
    }

    #[sqlx::test]
    async fn count_tasks_by_status(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(run_id, session_id, "test-run", "test.wdl", Some("wf"), "{}")
            .await
            .expect("failed to create run");

        let other_run_id = Uuid::new_v4();
        db.create_run(
            other_run_id,
            session_id,
            "other-run",
            "test.wdl",
            Some("wf"),
            "{}",
        )
        .await
        .expect("failed to create run");

        // run_id: two pending, one running, one completed.
        for name in ["t1", "t2", "t3", "t4"] {
            db.create_task(NewTask::from_backend_event(
                name,
                run_id,
                TaskStatus::Pending,
            ))
            .await
            .expect("failed to create task");
        }
        db.update_task_started("t3", Utc::now())
            .await
            .expect("failed to update task");
        db.update_task_completed("t4", Some(0), Utc::now())
            .await
            .expect("failed to update task");

        // A task on a different run must not be counted.
        db.create_task(NewTask::from_backend_event(
            "other",
            other_run_id,
            TaskStatus::Pending,
        ))
        .await
        .expect("failed to create task");

        let counts = db
            .count_tasks_by_status(run_id)
            .await
            .expect("failed to count tasks by status");
        let counts: std::collections::HashMap<TaskStatus, i64> = counts.into_iter().collect();

        assert_eq!(counts.get(&TaskStatus::Pending).copied(), Some(2));
        assert_eq!(counts.get(&TaskStatus::Running).copied(), Some(1));
        assert_eq!(counts.get(&TaskStatus::Completed).copied(), Some(1));
        // Statuses with no tasks are absent.
        assert_eq!(counts.get(&TaskStatus::Failed), None);
        // The total across all statuses for this run is four.
        assert_eq!(counts.values().sum::<i64>(), 4);

        // An unknown run yields no rows.
        let empty = db
            .count_tasks_by_status(Uuid::new_v4())
            .await
            .expect("failed to count tasks by status");
        assert!(empty.is_empty());
    }

    #[sqlx::test]
    async fn insert_task_log(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(
            run_id,
            session_id,
            "test-run",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");

        db.create_task(NewTask::from_backend_event(
            "my_task",
            run_id,
            TaskStatus::Pending,
        ))
        .await
        .expect("failed to create task");

        db.insert_task_log("my_task", LogSource::Stdout, b"hello")
            .await
            .expect("failed to insert task log");

        let logs = db
            .get_task_logs("my_task", None, None, None)
            .await
            .expect("failed to get task logs")
            .records;

        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].task_name, "my_task");
        assert_eq!(logs[0].source, LogSource::Stdout);
        assert_eq!(&*logs[0].chunk, b"hello");
    }

    #[sqlx::test]
    async fn get_task_logs(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let session_id = Uuid::new_v4();
        db.create_session(session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");

        let run_id = Uuid::new_v4();
        db.create_run(
            run_id,
            session_id,
            "test-run",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");

        db.create_task(NewTask::from_backend_event(
            "my_task",
            run_id,
            TaskStatus::Pending,
        ))
        .await
        .expect("failed to create task");

        db.insert_task_log("my_task", LogSource::Stdout, b"line1")
            .await
            .expect("failed to insert task log");

        db.insert_task_log("my_task", LogSource::Stderr, b"line2")
            .await
            .expect("failed to insert task log");

        db.insert_task_log("my_task", LogSource::Stdout, b"line3")
            .await
            .expect("failed to insert task log");

        // Test without filtering
        let logs = db
            .get_task_logs("my_task", None, None, None)
            .await
            .expect("failed to get task logs")
            .records;
        assert_eq!(logs.len(), 3);

        // Test filtering by source
        let logs = db
            .get_task_logs("my_task", Some(LogSource::Stdout), None, None)
            .await
            .expect("failed to get task logs")
            .records;
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].source, LogSource::Stdout);
        assert_eq!(logs[1].source, LogSource::Stdout);

        let logs = db
            .get_task_logs("my_task", Some(LogSource::Stderr), None, None)
            .await
            .expect("failed to get task logs")
            .records;
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].source, LogSource::Stderr);

        // Test with limit
        let logs = db
            .get_task_logs("my_task", None, Some(2), None)
            .await
            .expect("failed to get task logs")
            .records;
        assert_eq!(logs.len(), 2);

        // Test with a cursor
        let first = db
            .get_task_logs("my_task", None, Some(1), None)
            .await
            .expect("failed to get task logs");
        assert_eq!(first.records.len(), 1);
        let logs = db
            .get_task_logs("my_task", None, Some(10), first.next.as_ref())
            .await
            .expect("failed to get task logs")
            .records;
        assert_eq!(logs.len(), 2);
    }

    #[sqlx::test]
    async fn mark_orphaned_runs(pool: SqlitePool) {
        /// How long a session may go unheartbeated before it is stale.
        const TIMEOUT: Duration = Duration::from_secs(300);
        /// The error recorded on swept runs.
        const ERROR: &str = "the server that owned this run stopped reporting";

        let raw = pool.clone();
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");

        let now = Utc::now();

        // A server that died: its session stopped being heartbeated well
        // beyond the timeout.
        let stale_session = Uuid::new_v4();
        db.create_session(stale_session, SprocketCommand::Server, "test-user")
            .await
            .expect("failed to create session");
        db.heartbeat_session(stale_session, now - chrono::Duration::minutes(10))
            .await
            .expect("failed to heartbeat session");

        // More orphaned runs than a single page (`DEFAULT_PAGE_SIZE`), to
        // prove the sweep does not truncate on a large backlog.
        let orphaned_running_count = usize::try_from(DEFAULT_PAGE_SIZE).unwrap() + 50;
        let mut orphaned_running = Vec::with_capacity(orphaned_running_count);
        for i in 0..orphaned_running_count {
            let run_id = Uuid::new_v4();
            db.create_run(
                run_id,
                stale_session,
                &format!("orphaned-running-{i}"),
                "test.wdl",
                Some("test_task"),
                "{}",
            )
            .await
            .expect("failed to create run");
            db.update_run_status(run_id, RunStatus::Running)
                .await
                .expect("failed to update run status");

            // A task still `running`, as if its executor died mid-task.
            let task_name = format!("orphaned-task-{i}");
            db.create_task(NewTask::from_backend_event(
                &task_name,
                run_id,
                TaskStatus::Pending,
            ))
            .await
            .expect("failed to create task");
            db.update_task_started(&task_name, now)
                .await
                .expect("failed to update task");

            orphaned_running.push(run_id);
        }

        // One orphaned `Queued` run and one orphaned `Canceling` run, whose
        // lazy cancellation was never finalized.
        let queued_id = Uuid::new_v4();
        db.create_run(
            queued_id,
            stale_session,
            "orphaned-queued",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");

        let canceling_id = Uuid::new_v4();
        db.create_run(
            canceling_id,
            stale_session,
            "orphaned-canceling",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");
        db.update_run_status(canceling_id, RunStatus::Canceling)
            .await
            .expect("failed to update run status");

        // A run that legitimately completed should be left untouched.
        let completed_id = Uuid::new_v4();
        db.create_run(
            completed_id,
            stale_session,
            "completed-run",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");
        db.start_run(completed_id, now)
            .await
            .expect("failed to start run");
        db.complete_run(completed_id, now)
            .await
            .expect("failed to complete run");

        // A concurrently live server sharing this database. Its in-flight work
        // must survive another server's sweep, or one server would fail
        // another's healthy runs out from under it.
        let live_session = Uuid::new_v4();
        db.create_session(live_session, SprocketCommand::Server, "test-user")
            .await
            .expect("failed to create session");
        db.heartbeat_session(live_session, now)
            .await
            .expect("failed to heartbeat session");
        let live_run_id = Uuid::new_v4();
        db.create_run(
            live_run_id,
            live_session,
            "live-server-run",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");
        db.update_run_status(live_run_id, RunStatus::Running)
            .await
            .expect("failed to update run status");
        let live_task_name = "live-server-task";
        db.create_task(NewTask::from_backend_event(
            live_task_name,
            live_run_id,
            TaskStatus::Pending,
        ))
        .await
        .expect("failed to create task");
        db.update_task_started(live_task_name, now)
            .await
            .expect("failed to update task");

        // A session predating heartbeat support: `heartbeat_at` is null, so
        // staleness falls back to `created_at`. Backdated through raw SQL to
        // carry SQLite's `current_timestamp` format rather than sqlx's.
        let legacy_session = Uuid::new_v4();
        db.create_session(legacy_session, SprocketCommand::Server, "test-user")
            .await
            .expect("failed to create session");
        sqlx::query("update sessions set created_at = '2020-01-01 00:00:00' where uuid = ?")
            .bind(legacy_session.to_string())
            .execute(&raw)
            .await
            .expect("failed to backdate session");
        let legacy_run_id = Uuid::new_v4();
        db.create_run(
            legacy_run_id,
            legacy_session,
            "legacy-run",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");
        db.update_run_status(legacy_run_id, RunStatus::Running)
            .await
            .expect("failed to update run status");

        // A server session created moments ago that has not heartbeated yet.
        // Its `created_at` is in SQLite's text format while the cutoff is
        // RFC 3339; compared as text it would look stale immediately.
        let fresh_session = Uuid::new_v4();
        db.create_session(fresh_session, SprocketCommand::Server, "test-user")
            .await
            .expect("failed to create session");
        let fresh_run_id = Uuid::new_v4();
        db.create_run(
            fresh_run_id,
            fresh_session,
            "fresh-run",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");
        db.update_run_status(fresh_run_id, RunStatus::Running)
            .await
            .expect("failed to update run status");
        let fresh_task_name = "fresh-task";
        db.create_task(NewTask::from_backend_event(
            fresh_task_name,
            fresh_run_id,
            TaskStatus::Pending,
        ))
        .await
        .expect("failed to create task");
        db.update_task_started(fresh_task_name, now)
            .await
            .expect("failed to update task");

        // A live `sprocket run` heartbeats the session it owns just as a
        // server does, and must survive a sweep while still executing.
        let cli_session_id = Uuid::new_v4();
        db.create_session(cli_session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");
        db.heartbeat_session(cli_session_id, now)
            .await
            .expect("failed to heartbeat session");
        let cli_run_id = Uuid::new_v4();
        db.create_run(
            cli_run_id,
            cli_session_id,
            "cli-run-in-progress",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");
        db.update_run_status(cli_run_id, RunStatus::Running)
            .await
            .expect("failed to update run status");
        let cli_task_name = "cli-task-in-progress";
        db.create_task(NewTask::from_backend_event(
            cli_task_name,
            cli_run_id,
            TaskStatus::Pending,
        ))
        .await
        .expect("failed to create task");
        db.update_task_started(cli_task_name, now)
            .await
            .expect("failed to update task");

        // A `sprocket run` killed outright stops heartbeating like any other
        // owner, and is swept on the same terms.
        let dead_cli_session_id = Uuid::new_v4();
        db.create_session(dead_cli_session_id, SprocketCommand::Run, "test-user")
            .await
            .expect("failed to create session");
        db.heartbeat_session(dead_cli_session_id, now - chrono::Duration::minutes(10))
            .await
            .expect("failed to heartbeat session");
        let dead_cli_run_id = Uuid::new_v4();
        db.create_run(
            dead_cli_run_id,
            dead_cli_session_id,
            "cli-run-killed",
            "test.wdl",
            Some("test_task"),
            "{}",
        )
        .await
        .expect("failed to create run");
        db.update_run_status(dead_cli_run_id, RunStatus::Running)
            .await
            .expect("failed to update run status");
        let dead_cli_task_name = "cli-task-killed";
        db.create_task(NewTask::from_backend_event(
            dead_cli_task_name,
            dead_cli_run_id,
            TaskStatus::Pending,
        ))
        .await
        .expect("failed to create task");
        db.update_task_started(dead_cli_task_name, now)
            .await
            .expect("failed to update task");

        let count = db
            .mark_orphaned_runs(ERROR, TIMEOUT, now)
            .await
            .expect("failed to mark orphaned runs");
        // Everything under the stale session (running + queued + canceling),
        // the single legacy run, and the killed CLI run.
        assert_eq!(count, orphaned_running_count as u64 + 4);

        for run_id in &orphaned_running {
            let run = db
                .get_run(*run_id)
                .await
                .expect("failed to get run")
                .unwrap();
            assert_eq!(run.status, RunStatus::Orphaned);
            assert_eq!(run.error.as_deref(), Some(ERROR));
            assert!(run.completed_at.is_some());
        }

        let queued = db
            .get_run(queued_id)
            .await
            .expect("failed to get run")
            .unwrap();
        assert_eq!(queued.status, RunStatus::Orphaned);

        let canceling = db
            .get_run(canceling_id)
            .await
            .expect("failed to get run")
            .unwrap();
        assert_eq!(canceling.status, RunStatus::Orphaned);

        // Swept on `created_at` because it never recorded a heartbeat.
        let legacy = db
            .get_run(legacy_run_id)
            .await
            .expect("failed to get run")
            .unwrap();
        assert_eq!(legacy.status, RunStatus::Orphaned);

        // Untouched: already terminal before the sweep ran.
        let completed = db
            .get_run(completed_id)
            .await
            .expect("failed to get run")
            .unwrap();
        assert_eq!(completed.status, RunStatus::Completed);
        assert_eq!(completed.error, None);

        // Untouched: owned by a concurrently live server.
        let live_run = db
            .get_run(live_run_id)
            .await
            .expect("failed to get run")
            .unwrap();
        assert_eq!(live_run.status, RunStatus::Running);
        assert_eq!(live_run.error, None);

        // Untouched: created moments ago, heartbeat still pending.
        let fresh_run = db
            .get_run(fresh_run_id)
            .await
            .expect("failed to get run")
            .unwrap();
        assert_eq!(fresh_run.status, RunStatus::Running);
        assert_eq!(fresh_run.error, None);

        // Untouched: a `sprocket run` that is still reporting.
        let cli_run = db
            .get_run(cli_run_id)
            .await
            .expect("failed to get run")
            .unwrap();
        assert_eq!(cli_run.status, RunStatus::Running);
        assert_eq!(cli_run.error, None);

        // Swept: a `sprocket run` that stopped reporting. Nothing is left to
        // drive this run either, so it gets the same treatment as a server's.
        let dead_cli_run = db
            .get_run(dead_cli_run_id)
            .await
            .expect("failed to get run")
            .unwrap();
        assert_eq!(dead_cli_run.status, RunStatus::Orphaned);
        assert_eq!(dead_cli_run.error.as_deref(), Some(ERROR));

        // Tasks under swept runs were orphaned too; the live, fresh, and
        // still-reporting CLI tasks are all still `running`.
        let mut running: Vec<String> = db
            .list_tasks(None, Some(TaskStatus::Running), None, None)
            .await
            .expect("failed to list tasks")
            .records
            .into_iter()
            .map(|t| t.name)
            .collect();
        running.sort();
        assert_eq!(
            running,
            vec![
                cli_task_name.to_string(),
                fresh_task_name.to_string(),
                live_task_name.to_string(),
            ]
        );

        let orphaned_tasks = db
            .list_tasks(None, Some(TaskStatus::Orphaned), Some(1000), None)
            .await
            .expect("failed to list tasks")
            .records;
        assert_eq!(orphaned_tasks.len(), orphaned_running_count + 1);

        // Running it again is a no-op: nothing left to sweep.
        let count = db
            .mark_orphaned_runs(ERROR, TIMEOUT, now)
            .await
            .expect("failed to mark orphaned runs");
        assert_eq!(count, 0);
    }

    /// Every run status.
    const RUN_STATUSES: [RunStatus; 8] = [
        RunStatus::Queued,
        RunStatus::Analyzing,
        RunStatus::Running,
        RunStatus::Canceling,
        RunStatus::Completed,
        RunStatus::Failed,
        RunStatus::Canceled,
        RunStatus::Orphaned,
    ];

    /// Every task status.
    const TASK_STATUSES: [TaskStatus; 10] = [
        TaskStatus::Initializing,
        TaskStatus::Localizing,
        TaskStatus::Pending,
        TaskStatus::Running,
        TaskStatus::Completed,
        TaskStatus::Failed,
        TaskStatus::Canceled,
        TaskStatus::Preempted,
        TaskStatus::Orphaned,
        TaskStatus::Cached,
    ];

    /// Returns whether a run may move from `from` to `to`, per the table on
    /// [`RunStatus`].
    fn run_transition_allowed(from: RunStatus, to: RunStatus) -> bool {
        use RunStatus::*;
        match (from, to) {
            (Completed | Failed | Canceled | Orphaned, _) => false,
            (_, Queued) => from == Queued,
            (_, Analyzing) => matches!(from, Queued | Analyzing),
            (_, Running) => matches!(from, Queued | Analyzing | Running),
            (_, Completed) => matches!(from, Running | Canceling),
            (_, Canceling | Failed | Canceled | Orphaned) => true,
        }
    }

    /// Creates a session, heartbeated at `heartbeat`.
    async fn seed_session(db: &SqliteDatabase, heartbeat: DateTime<Utc>) -> Uuid {
        let id = Uuid::new_v4();
        db.create_session(id, SprocketCommand::Server, "test-user")
            .await
            .expect("failed to create session");
        db.heartbeat_session(id, heartbeat)
            .await
            .expect("failed to heartbeat session");
        id
    }

    /// Creates a run in `status` with one task named `{run}-{status}` in each
    /// of `tasks`.
    ///
    /// Statuses are written directly, bypassing the lifecycle, to build
    /// fixtures in any state.
    async fn seed_run(
        db: &SqliteDatabase,
        session: Uuid,
        status: RunStatus,
        tasks: &[TaskStatus],
    ) -> Uuid {
        let id = Uuid::new_v4();
        db.create_run(id, session, "seeded", "test.wdl", Some("t"), "{}")
            .await
            .expect("failed to create run");
        for task in tasks {
            let name = format!("{id}-{task}");
            db.create_task(NewTask::from_backend_event(&name, id, *task))
                .await
                .expect("failed to create task");
        }
        sqlx::query("update runs set status = ? where uuid = ?")
            .bind(status)
            .bind(id.to_string())
            .execute(db.pool())
            .await
            .expect("failed to set run status");
        id
    }

    /// Returns a run's status.
    async fn run_status(db: &SqliteDatabase, id: Uuid) -> RunStatus {
        db.get_run(id)
            .await
            .expect("failed to get run")
            .expect("run should exist")
            .status
    }

    #[sqlx::test]
    async fn upgrade_repairs_only_unfinished_attempts_of_finished_runs(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool.clone()).await.unwrap();
        let session = seed_session(&db, Utc::now()).await;
        let mut runs = Vec::new();
        for status in RUN_STATUSES {
            runs.push((status, seed_run(&db, session, status, &TASK_STATUSES).await));
        }
        // Reopen with the repair migration pending, as on an older database.
        sqlx::query("delete from _sqlx_migrations where version = 20261212000000")
            .execute(&pool)
            .await
            .unwrap();
        let db = SqliteDatabase::from_pool(pool).await.unwrap();
        for (status, id) in runs {
            assert_eq!(run_status(&db, id).await, status);
            for original in TASK_STATUSES {
                let task = db.get_task(&format!("{id}-{original}")).await.unwrap();
                if status.is_terminal() && !original.is_terminal() {
                    assert_eq!(task.status, TaskStatus::Orphaned);
                    assert!(task.completed_at.is_some());
                } else {
                    assert_eq!(task.status, original);
                }
            }
        }
    }

    #[sqlx::test]
    async fn run_status_only_moves_forward(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");
        let session = seed_session(&db, Utc::now()).await;

        for from in RUN_STATUSES {
            for to in RUN_STATUSES {
                let id = seed_run(&db, session, from, &[]).await;
                let result = db.update_run_status(id, to).await;
                if run_transition_allowed(from, to) || (from.is_terminal() && from == to) {
                    result.unwrap_or_else(|e| panic!("{from} -> {to} failed: {e}"));
                    assert_eq!(run_status(&db, id).await, to, "{from} -> {to}");
                } else {
                    let error = result.expect_err("invalid transition should fail");
                    assert!(
                        matches!(
                            error,
                            DatabaseError::InvalidRunTransition { id: e, from: f, to: t }
                                if e == id && f == from && t == to
                        ),
                        "{from} -> {to}: {error}"
                    );
                    assert_eq!(run_status(&db, id).await, from, "{from} -> {to}");
                }
            }
        }

        let missing = db
            .update_run_status(Uuid::new_v4(), RunStatus::Running)
            .await
            .expect_err("a missing run should not update");
        assert!(matches!(missing, DatabaseError::NotFound(_)));
    }

    #[sqlx::test]
    async fn start_run_never_regresses_a_run(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");
        let session = seed_session(&db, Utc::now()).await;
        let started_at = Utc::now();

        // A cancellation requested before the executor starts the run is kept.
        let canceling = seed_run(&db, session, RunStatus::Canceling, &[]).await;
        db.start_run(canceling, started_at)
            .await
            .expect("failed to start run");
        let run = db.get_run(canceling).await.unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Canceling);
        assert_eq!(run.started_at, Some(started_at));

        // A repeated start keeps the first start time.
        let queued = seed_run(&db, session, RunStatus::Queued, &[]).await;
        db.start_run(queued, started_at)
            .await
            .expect("failed to start run");
        db.start_run(queued, started_at + chrono::Duration::seconds(1))
            .await
            .expect("failed to restart run");
        let run = db.get_run(queued).await.unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Running);
        assert_eq!(run.started_at, Some(started_at));

        for status in RUN_STATUSES.into_iter().filter(|s| s.is_terminal()) {
            let id = seed_run(&db, session, status, &[]).await;
            let error = db
                .start_run(id, started_at)
                .await
                .expect_err("a finished run should not start");
            assert!(matches!(
                error,
                DatabaseError::InvalidRunTransition { from, to: RunStatus::Running, .. }
                    if from == status
            ));
            let run = db.get_run(id).await.unwrap().unwrap();
            assert_eq!(run.status, status);
            assert_eq!(run.started_at, None);
        }

        let missing = db
            .start_run(Uuid::new_v4(), started_at)
            .await
            .expect_err("a missing run should not start");
        assert!(matches!(missing, DatabaseError::NotFound(_)));
    }

    #[sqlx::test]
    async fn finished_runs_keep_their_outcome(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");
        let session = seed_session(&db, Utc::now()).await;
        let completed_at = Utc::now();
        let later = completed_at + chrono::Duration::seconds(1);

        let id = seed_run(&db, session, RunStatus::Running, &[]).await;
        db.fail_run(id, "first", completed_at)
            .await
            .expect("failed to fail run");

        // A duplicate failure succeeds but keeps the first error and time.
        db.fail_run(id, "second", later)
            .await
            .expect("a repeated failure should succeed");

        for error in [
            db.cancel_run(id, later).await.unwrap_err(),
            db.complete_run(id, later).await.unwrap_err(),
            db.complete_run_with_outputs(id, later, "{}")
                .await
                .unwrap_err(),
            db.update_run_status(id, RunStatus::Canceling)
                .await
                .unwrap_err(),
        ] {
            assert!(
                matches!(
                    error,
                    DatabaseError::InvalidRunTransition {
                        from: RunStatus::Failed,
                        ..
                    }
                ),
                "{error}"
            );
        }

        for error in [
            db.update_run_outputs(id, "{}").await.unwrap_err(),
            db.update_run_error(id, "late").await.unwrap_err(),
            db.update_run_started_at(id, Some(later)).await.unwrap_err(),
            db.update_run_completed_at(id, Some(later))
                .await
                .unwrap_err(),
            db.update_run_completed_at(id, None).await.unwrap_err(),
        ] {
            assert!(
                matches!(
                    error,
                    DatabaseError::RunFinished { id: e, status: RunStatus::Failed } if e == id
                ),
                "{error}"
            );
        }
        assert!(!db.mark_run_canceling(id).await.unwrap());

        let run = db.get_run(id).await.unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Failed);
        assert_eq!(run.error.as_deref(), Some("first"));
        assert_eq!(run.outputs, None);
        assert_eq!(run.started_at, None);
        assert_eq!(run.completed_at, Some(completed_at));

        // A stale completion of a run that was swept is not reported as a
        // success.
        let orphaned = seed_run(&db, session, RunStatus::Orphaned, &[]).await;
        let error = db
            .complete_run_with_outputs(orphaned, later, "{}")
            .await
            .expect_err("an orphaned run should not complete");
        assert!(matches!(
            error,
            DatabaseError::InvalidRunTransition {
                from: RunStatus::Orphaned,
                to: RunStatus::Completed,
                ..
            }
        ));

        for error in [
            db.fail_run(Uuid::new_v4(), "missing", later)
                .await
                .unwrap_err(),
            db.update_run_outputs(Uuid::new_v4(), "{}")
                .await
                .unwrap_err(),
        ] {
            assert!(matches!(error, DatabaseError::NotFound(_)), "{error}");
        }
    }

    #[sqlx::test]
    async fn runs_complete_only_after_their_tasks(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");
        let session = seed_session(&db, Utc::now()).await;
        let completed_at = Utc::now();

        for status in [RunStatus::Running, RunStatus::Canceling] {
            let id = seed_run(
                &db,
                session,
                status,
                &[TaskStatus::Running, TaskStatus::Completed],
            )
            .await;
            let error = db
                .complete_run_with_outputs(id, completed_at, "{}")
                .await
                .expect_err("a run with unfinished tasks should not complete");
            assert!(matches!(
                error,
                DatabaseError::UnfinishedTasks { id: e, count: 1 } if e == id
            ));
            let run = db.get_run(id).await.unwrap().unwrap();
            assert_eq!(run.status, status);
            assert_eq!(run.outputs, None);

            assert!(
                db.update_task_completed(&format!("{id}-running"), Some(0), completed_at)
                    .await
                    .unwrap()
            );
            db.complete_run_with_outputs(id, completed_at, "{}")
                .await
                .expect("failed to complete run");
            // A duplicate completion succeeds and keeps the first outputs.
            db.complete_run_with_outputs(id, completed_at, r#"{"late":1}"#)
                .await
                .expect("a repeated completion should succeed");

            let run = db.get_run(id).await.unwrap().unwrap();
            assert_eq!(run.status, RunStatus::Completed);
            assert_eq!(run.outputs.as_deref(), Some("{}"));
            assert_eq!(run.completed_at, Some(completed_at));
        }
    }

    #[sqlx::test]
    async fn ending_a_run_closes_its_unfinished_tasks(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");
        let session = seed_session(&db, Utc::now()).await;
        let completed_at = Utc::now();

        for (end, closed) in [
            (RunStatus::Failed, TaskStatus::Canceled),
            (RunStatus::Canceled, TaskStatus::Canceled),
            (RunStatus::Orphaned, TaskStatus::Orphaned),
        ] {
            let id = seed_run(&db, session, RunStatus::Running, &TASK_STATUSES).await;
            let result = match end {
                RunStatus::Failed => db.fail_run(id, "failed", completed_at).await,
                RunStatus::Canceled => db.cancel_run(id, completed_at).await,
                _ => db.update_run_status(id, end).await,
            };
            result.expect("failed to end run");

            assert_eq!(run_status(&db, id).await, end);
            for status in TASK_STATUSES {
                let task = db.get_task(&format!("{id}-{status}")).await.unwrap();
                if status.is_terminal() {
                    assert_eq!(task.status, status);
                    assert_eq!(task.completed_at, None);
                } else {
                    assert_eq!(task.status, closed, "{end} with a {status} task");
                    assert!(task.completed_at.is_some());
                }
            }
        }
    }

    #[sqlx::test]
    async fn finished_runs_gain_no_unfinished_tasks(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");
        let session = seed_session(&db, Utc::now()).await;
        let id = seed_run(&db, session, RunStatus::Running, &[TaskStatus::Running]).await;
        let existing = format!("{id}-running");
        db.cancel_run(id, Utc::now())
            .await
            .expect("failed to cancel run");

        for status in TASK_STATUSES.into_iter().filter(|s| !s.is_terminal()) {
            let error = db
                .create_task(NewTask::from_backend_event("late", id, status))
                .await
                .expect_err("an unfinished task should not be created");
            assert!(matches!(
                error,
                DatabaseError::RunFinished { id: e, status: RunStatus::Canceled } if e == id
            ));
        }

        // A terminal attempt, such as a cache hit, does not reopen the run.
        let cached = db
            .create_task(NewTask::from_backend_event(
                "cached",
                id,
                TaskStatus::Cached,
            ))
            .await
            .expect("failed to create task");
        assert_eq!(cached.status, TaskStatus::Cached);

        // Late announcements of an existing attempt still merge its details.
        let merged = db
            .create_task(NewTask {
                call_id: Some("call"),
                attempt: 2,
                ..NewTask::from_backend_event(&existing, id, TaskStatus::Initializing)
            })
            .await
            .expect("failed to merge task");
        assert_eq!(merged.status, TaskStatus::Canceled);
        assert_eq!(merged.call_id.as_deref(), Some("call"));
        assert_eq!(merged.attempt, 2);

        let missing = db
            .create_task(NewTask::from_backend_event(
                "orphan",
                Uuid::new_v4(),
                TaskStatus::Initializing,
            ))
            .await
            .expect_err("a task without a run should not be created");
        assert!(matches!(
            missing,
            DatabaseError::Sqlx(sqlx::Error::RowNotFound)
        ));

        // Buffered writes skip the rejected creation and its follow-ups but
        // still apply the rest of the batch.
        db.apply_task_writes(vec![
            TaskWrite::Create {
                name: "late".to_string(),
                run_id: id,
                status: TaskStatus::Initializing,
                call_id: None,
                attempt: 0,
                created_at: Utc::now(),
            },
            TaskWrite::Started {
                name: "late".to_string(),
                started_at: Utc::now(),
            },
            TaskWrite::Log {
                name: "late".to_string(),
                source: LogSource::Stdout,
                chunk: b"late".to_vec(),
            },
            TaskWrite::RetryCause {
                name: existing.clone(),
                cause: "preempted".to_string(),
            },
        ])
        .await
        .expect("failed to apply writes");

        assert!(matches!(
            db.get_task("late").await,
            Err(DatabaseError::NotFound(_))
        ));
        assert_eq!(db.count_task_logs("late", None).await.unwrap(), 0);
        let task = db.get_task(&existing).await.unwrap();
        assert_eq!(task.retry_cause.as_deref(), Some("preempted"));
        assert_eq!(
            db.count_tasks(Some(id), None).await.unwrap(),
            2,
            "only the existing and cached attempts"
        );
    }

    #[sqlx::test]
    async fn late_task_writes_keep_the_outcome(pool: SqlitePool) {
        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");
        let session = seed_session(&db, Utc::now()).await;
        let id = seed_run(&db, session, RunStatus::Running, &TASK_STATUSES).await;
        let now = Utc::now();

        for status in TASK_STATUSES.into_iter().filter(|s| s.is_terminal()) {
            let name = format!("{id}-{status}");
            assert!(!db.update_task_localizing(&name).await.unwrap());
            assert!(!db.update_task_pending(&name, now).await.unwrap());
            assert!(!db.update_task_started(&name, now).await.unwrap());
            assert!(!db.update_task_completed(&name, Some(0), now).await.unwrap());
            assert!(!db.update_task_failed(&name, "late", now).await.unwrap());
            assert!(!db.update_task_canceled(&name, now).await.unwrap());
            assert!(!db.update_task_preempted(&name, now).await.unwrap());
            assert!(!db.update_task_cached(&name, now).await.unwrap());
            db.apply_task_writes(vec![
                TaskWrite::Started {
                    name: name.clone(),
                    started_at: now,
                },
                TaskWrite::Completed {
                    name: name.clone(),
                    exit_status: Some(0),
                    completed_at: now,
                },
                TaskWrite::Failed {
                    name: name.clone(),
                    error: "late".to_string(),
                    completed_at: now,
                },
                TaskWrite::Log {
                    name: name.clone(),
                    source: LogSource::Stderr,
                    chunk: b"late".to_vec(),
                },
            ])
            .await
            .expect("failed to apply writes");

            // Metadata that arrives after the outcome is still recorded.
            assert!(db.update_task_retry_cause(&name, "late").await.unwrap());
            assert!(db.update_task_constraints(&name, "{}").await.unwrap());
            assert!(db.update_task_external_id(&name, "job").await.unwrap());
            assert!(
                db.update_task_utilization(&name, r#"{"cpu":1}"#)
                    .await
                    .unwrap()
            );

            let task = db.get_task(&name).await.unwrap();
            assert_eq!(task.status, status);
            assert_eq!(task.exit_status, None);
            assert_eq!(task.error, None);
            assert_eq!(task.started_at, None);
            assert_eq!(task.completed_at, None);
            assert_eq!(task.retry_cause.as_deref(), Some("late"));
            assert_eq!(db.count_task_logs(&name, None).await.unwrap(), 1);
        }
    }

    #[sqlx::test]
    async fn sweep_orphans_every_unfinished_status(pool: SqlitePool) {
        /// How long a session may go unheartbeated before it is stale.
        const TIMEOUT: Duration = Duration::from_secs(300);

        let db = SqliteDatabase::from_pool(pool)
            .await
            .expect("failed to create database");
        let now = Utc::now();
        let stale = seed_session(&db, now - chrono::Duration::minutes(10)).await;
        let live = seed_session(&db, now).await;

        let mut runs = Vec::new();
        for session in [stale, live] {
            for status in RUN_STATUSES {
                let id = seed_run(&db, session, status, &TASK_STATUSES).await;
                runs.push((session == stale, status, id));
            }
        }

        let swept = db
            .mark_orphaned_runs("stale", TIMEOUT, now)
            .await
            .expect("failed to sweep");
        assert_eq!(swept, 4);

        for (stale, status, id) in &runs {
            let orphaned = *stale && !status.is_terminal();
            let run = db.get_run(*id).await.unwrap().unwrap();
            if orphaned {
                assert_eq!(run.status, RunStatus::Orphaned);
                assert_eq!(run.error.as_deref(), Some("stale"));
            } else {
                assert_eq!(run.status, *status);
                assert_eq!(run.error, None);
            }

            for task_status in TASK_STATUSES {
                let task = db.get_task(&format!("{id}-{task_status}")).await.unwrap();
                if orphaned && !task_status.is_terminal() {
                    assert_eq!(task.status, TaskStatus::Orphaned);
                    assert_eq!(task.error.as_deref(), Some("stale"));
                } else {
                    assert_eq!(task.status, task_status, "{status} run, {task_status} task");
                    assert_eq!(task.error, None);
                }
            }
        }

        // Repeated sweeps change nothing.
        for _ in 0..2 {
            assert_eq!(
                db.mark_orphaned_runs("again", TIMEOUT, now)
                    .await
                    .expect("failed to sweep"),
                0
            );
        }
        assert_eq!(
            db.count_tasks(None, Some(TaskStatus::Orphaned))
                .await
                .unwrap(),
            // The four swept runs' unfinished tasks plus one seeded `orphaned`
            // task per run.
            4 * 4 + runs.len() as i64
        );
    }
}
