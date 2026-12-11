//! V1 API routes and models.

use axum::Router;
use axum::routing::get;
use axum::routing::post;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tracing::error;
use tracing::warn;
use utoipa::OpenApi;

use self::error::Error;
use self::info::*;
use self::metrics::*;
use self::runs::*;
use self::sessions::*;
use self::tasks::*;
use super::AppState;
use crate::system::v1::db::Cursor;
use crate::system::v1::exec::svc::run_manager::RunManagerCmd;

pub mod error;
pub mod info;
pub mod metrics;
pub mod paths;
pub mod runs;
pub mod sessions;
pub mod tasks;

// Re-export enum types for OpenAPI schema.
pub use crate::system::v1::db::LogSource;
pub use crate::system::v1::db::RunBackend;
pub use crate::system::v1::db::RunStatus;
pub use crate::system::v1::db::SprocketCommand;
pub use crate::system::v1::db::TaskStatus;

/// OpenAPI documentation for V1 API.
#[derive(OpenApi)]
#[openapi(
    paths(
        submit_run,
        get_run,
        list_runs,
        cancel_run,
        get_run_outputs,
        list_sessions,
        get_session,
        list_tasks,
        list_run_tasks,
        get_run_task_counts,
        get_run_metrics,
        get_task,
        get_task_logs,
        get_server_info,
    ),
    components(schemas(
        CallMetrics,
        CancelRunResponse,
        GetTaskResponse,
        ListRunsQueryParams,
        ListRunsResponse,
        ListSessionsQueryParams,
        ListSessionsResponse,
        ListTaskLogsQueryParams,
        ListTaskLogsResponse,
        ListRunTasksQueryParams,
        ListTasksQueryParams,
        ListTasksResponse,
        LogSource,
        Run,
        RunBackend,
        RunMetricsResponse,
        RunMetrics,
        RunMetricsTotals,
        RunOutputsResponse,
        RunResponse,
        RunStatus,
        RunTaskCountsResponse,
        ServerFailureMode,
        ServerState,
        ServerInfoResponse,
        Session,
        SessionResponse,
        SprocketCommand,
        SubmitResponse,
        SubmitRunRequest,
        Task,
        TaskAttemptMetrics,
        TransferTotals,
        TaskLog,
        TaskStatus,
    )),
    tags(
        (name = "runs", description = "Run management endpoints"),
        (name = "tasks", description = "Task management endpoints"),
        (name = "sessions", description = "Session management endpoints"),
        (name = "server", description = "Server metadata endpoints")
    )
)]
pub struct ApiDoc;

/// Create the V1 API router.
pub fn create_router(state: AppState) -> Router {
    Router::new()
        .route(
            paths::route_template(paths::LIST_RUNS),
            post(submit_run).get(list_runs),
        )
        .route(paths::route_template(paths::GET_RUN), get(get_run))
        .route(paths::route_template(paths::CANCEL_RUN), post(cancel_run))
        .route(
            paths::route_template(paths::GET_RUN_OUTPUTS),
            get(get_run_outputs),
        )
        .route(
            paths::route_template(paths::LIST_RUN_TASKS),
            get(list_run_tasks),
        )
        .route(
            paths::route_template(paths::RUN_TASK_COUNTS),
            get(get_run_task_counts),
        )
        .route(
            paths::route_template(paths::RUN_METRICS),
            get(get_run_metrics),
        )
        .route(
            paths::route_template(paths::LIST_SESSIONS),
            get(list_sessions),
        )
        .route(paths::route_template(paths::GET_SESSION), get(get_session))
        .route(paths::route_template(paths::LIST_TASKS), get(list_tasks))
        .route(paths::route_template(paths::GET_TASK), get(get_task))
        .route(
            paths::route_template(paths::GET_TASK_LOGS),
            get(get_task_logs),
        )
        .route(
            paths::route_template(paths::SERVER_INFO),
            get(get_server_info),
        )
        .with_state(state)
}

/// Sends a command to the manager and receives the response.
///
/// This helper method is around to keep things DRY.
pub async fn send_command<T, E>(
    manager: &mpsc::Sender<RunManagerCmd>,
    build_command: impl FnOnce(oneshot::Sender<Result<T, E>>) -> RunManagerCmd,
) -> Result<T, Error>
where
    Error: From<E>,
{
    let (tx, rx) = oneshot::channel();

    manager.send(build_command(tx)).await.map_err(|e| {
        error!("failed to send command to manager: {}", e);
        Error::Internal
    })?;

    match rx.await {
        Err(e) => {
            error!("manager dropped response channel: {:#}", e);
            Err(Error::Internal)
        }
        Ok(Err(e)) => {
            // A rejection can echo a submitted URL, including its credentials.
            warn!("manager rejected command");
            Err(Error::from(e))
        }
        Ok(Ok(response)) => Ok(response),
    }
}

/// The default number of records returned by a paginated endpoint.
const DEFAULT_PAGE_LIMIT: i64 = 100;

/// The maximum number of records returned by a paginated endpoint.
const MAX_PAGE_LIMIT: i64 = 1000;

/// Validated pagination parameters.
#[derive(Debug, Clone)]
pub(super) struct Pagination {
    /// Number of records to return.
    pub(super) limit: i64,
    /// The cursor to start after, if any.
    pub(super) after: Option<Cursor>,
}

impl Pagination {
    /// Validates pagination query parameters.
    pub(super) fn new(limit: Option<i64>, next_token: Option<&str>) -> Result<Self, Error> {
        let limit = limit.unwrap_or(DEFAULT_PAGE_LIMIT);
        if !(1..=MAX_PAGE_LIMIT).contains(&limit) {
            return Err(Error::BadRequest(format!(
                "`limit` must be between `1` and `{MAX_PAGE_LIMIT}`"
            )));
        }

        let after = next_token
            .map(|token| {
                Cursor::decode(token)
                    .ok_or_else(|| Error::BadRequest(format!("invalid `next_token`: `{token}`")))
            })
            .transpose()?;

        Ok(Self { limit, after })
    }
}

/// Returns the `next_token` for a page's next cursor.
pub(super) fn next_token(next: Option<&Cursor>) -> Option<String> {
    next.map(Cursor::encode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::v1::exec::svc::run_manager::commands;

    #[tokio::test]
    async fn send_command_returns_manager_response() {
        let (manager_tx, mut manager_rx) = mpsc::channel(1);
        let manager = tokio::spawn(async move {
            // SAFETY: the test sends one command before awaiting this task.
            let command = manager_rx.recv().await.unwrap();
            let RunManagerCmd::ListSessions { limit, after, rx } = command else {
                panic!("expected list sessions command");
            };

            assert_eq!(limit, Some(10));
            assert_eq!(after, None);
            rx.send(Ok(commands::ListSessionsResponse {
                sessions: Vec::new(),
                total: 0,
                next: None,
            }))
            // SAFETY: `send_command` is awaiting the response channel.
            .unwrap();
        });

        let response = send_command(&manager_tx, |rx| RunManagerCmd::ListSessions {
            limit: Some(10),
            after: None,
            rx,
        })
        .await
        // SAFETY: the spawned manager sends a successful response.
        .unwrap();

        assert_eq!(response.total, 0);
        assert!(response.sessions.is_empty());
        // SAFETY: the spawned manager task completes after replying.
        manager.await.unwrap();
    }

    #[tokio::test]
    async fn send_command_maps_closed_manager_to_internal_error() {
        let (manager_tx, manager_rx) = mpsc::channel(1);
        drop(manager_rx);

        let error = send_command(&manager_tx, |rx| RunManagerCmd::ListSessions {
            limit: None,
            after: None,
            rx,
        })
        .await
        .unwrap_err();

        assert!(matches!(error, Error::Internal));
    }

    /// Asserts that a [`Pagination::new`] result is a `BadRequest` whose
    /// message contains the given substring.
    fn assert_bad_request(result: Result<Pagination, Error>, contains: &str) {
        match result {
            Err(Error::BadRequest(msg)) => assert!(
                msg.contains(contains),
                "expected message to contain `{contains}`, got `{msg}`"
            ),
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }

    #[test]
    fn defaults_when_unspecified() {
        let pagination = Pagination::new(None, None).unwrap();
        assert_eq!(pagination.limit, DEFAULT_PAGE_LIMIT);
        assert_eq!(pagination.after, None);
    }

    #[test]
    fn accepts_positive_limit_and_valid_token() {
        let cursor = Cursor {
            created_at: "2026-12-07 10:00:00".to_string(),
            id: 42,
        };
        let token = next_token(Some(&cursor)).unwrap();

        let pagination = Pagination::new(Some(50), Some(&token)).unwrap();
        assert_eq!(pagination.limit, 50);
        assert_eq!(pagination.after, Some(cursor));
    }

    #[test]
    fn no_next_token_without_cursor() {
        assert_eq!(next_token(None), None);
    }

    #[test]
    fn rejects_zero_limit() {
        assert_bad_request(Pagination::new(Some(0), None), "`limit` must be between");
    }

    #[test]
    fn rejects_negative_limit() {
        assert_bad_request(Pagination::new(Some(-1), None), "`limit` must be between");
    }

    #[test]
    fn rejects_limit_above_maximum() {
        assert_bad_request(
            Pagination::new(Some(MAX_PAGE_LIMIT + 1), None),
            "`limit` must be between",
        );
    }

    #[test]
    fn rejects_unparsable_next_token() {
        assert_bad_request(Pagination::new(None, Some("nope")), "invalid `next_token`");
        assert_bad_request(Pagination::new(None, Some("")), "invalid `next_token`");
        // An old offset token is not a valid cursor.
        assert_bad_request(Pagination::new(None, Some("100")), "invalid `next_token`");
    }
}
