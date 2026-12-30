//! Task API end-to-end tests.

use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use axum::http::StatusCode;
use chrono::Utc;
use http_body_util::BodyExt;
use sprocket::Config;
use sprocket::ServerConfig;
use sprocket::server::AppState;
use sprocket::server::ServerFailureMode;
use sprocket::server::create_router;
use sprocket::server::paths;
use sprocket::system::v1::db::Database;
use sprocket::system::v1::db::LogSource;
use sprocket::system::v1::db::NewTask;
use sprocket::system::v1::db::RunBackend;
use sprocket::system::v1::db::RunStatus;
use sprocket::system::v1::db::SprocketCommand;
use sprocket::system::v1::db::SqliteDatabase;
use sprocket::system::v1::db::TaskStatus;
use sprocket::system::v1::exec::svc::RunManagerCmd;
use sprocket::system::v1::exec::svc::RunManagerSvc;
use tempfile::TempDir;
use tokio::sync::oneshot;
use tower::ServiceExt;
use tower_http::cors::CorsLayer;
use uuid::Uuid;
use wdl::diagnostics::Mode;
use wdl::engine::CancellationContext;
use wdl::engine::ContainerImageOverrides;

/// Create a test server with a real database and filesystem.
async fn create_test_server(pool: sqlx::SqlitePool) -> (axum::Router, Arc<dyn Database>, TempDir) {
    let temp = TempDir::new().unwrap();

    let mut server_config = ServerConfig {
        engine: wdl::engine::Config {
            output_dir: temp.path().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    server_config.validate().unwrap();
    let output_dir = server_config.engine.output_dir.display().to_string();

    let db = SqliteDatabase::from_pool(pool).await.unwrap();
    let db: Arc<dyn Database> = Arc::new(db);

    let (_, run_manager_tx) = RunManagerSvc::spawn(
        1000,
        Config {
            server: server_config,
            ..Default::default()
        },
        Mode::default(),
        true,
        db.clone(),
        ContainerImageOverrides::default(),
        CancellationContext::default(),
    )
    .await
    .expect("failed to create run manager service");

    // Wait for the manager to be ready.
    let (tx, rx) = oneshot::channel();
    run_manager_tx
        .send(RunManagerCmd::Ping { rx: tx })
        .await
        .unwrap();
    rx.await.unwrap().unwrap();

    let state = AppState::builder()
        .run_manager_tx(run_manager_tx)
        .database(db.clone())
        .failure_mode(ServerFailureMode::Slow)
        .output_dir(output_dir)
        .build();
    let router = create_router()
        .state(state)
        .cors_layer(CorsLayer::new())
        .call();

    (router, db, temp)
}

/// Seed a run with the given name and return its UUID.
async fn seed_run(db: &Arc<dyn Database>, session_id: Uuid, name: &str) -> Uuid {
    let run_id = Uuid::new_v4();
    db.create_run(run_id, session_id, name, "test.wdl", Some("wf"), "{}")
        .await
        .unwrap();
    run_id
}

async fn response_json(response: axum::response::Response) -> serde_json::Value {
    let body = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).expect("response should be valid JSON")
}

async fn seed_completed_task(db: &Arc<dyn Database>) -> Uuid {
    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "tester")
        .await
        .unwrap();

    let run_id = seed_run(db, session_id, "run-name").await;
    db.update_run_status(run_id, RunStatus::Running)
        .await
        .unwrap();
    db.create_task(NewTask::from_backend_event(
        "task-one",
        run_id,
        TaskStatus::Pending,
    ))
    .await
    .unwrap();
    db.update_task_started("task-one", Utc::now())
        .await
        .unwrap();
    db.update_task_completed("task-one", Some(0), None, Utc::now())
        .await
        .unwrap();
    db.insert_task_log("task-one", LogSource::Stdout, b"hello")
        .await
        .unwrap();
    db.insert_task_log("task-one", LogSource::Stderr, b"warning")
        .await
        .unwrap();

    run_id
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn run_task_counts_groups_by_status(pool: sqlx::SqlitePool) {
    let (app, db, _temp) = create_test_server(pool).await;

    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "test-user")
        .await
        .unwrap();

    let run_id = seed_run(&db, session_id, "counts-run").await;

    // Two pending (left as created), one running, one completed, one failed,
    // one canceled. No preempted tasks.
    for name in ["t1", "t2", "t3", "t4", "t5", "t6"] {
        db.create_task(NewTask::from_backend_event(
            name,
            run_id,
            TaskStatus::Pending,
        ))
        .await
        .unwrap();
    }
    assert!(db.update_task_started("t3", Utc::now()).await.unwrap());
    assert!(
        db.update_task_completed("t4", Some(0), None, Utc::now())
            .await
            .unwrap()
    );
    assert!(
        db.update_task_failed("t5", "boom", Utc::now())
            .await
            .unwrap()
    );
    assert!(db.update_task_canceled("t6", Utc::now()).await.unwrap());

    // A task on a different run must not be counted.
    let other_run_id = seed_run(&db, session_id, "other-run").await;
    db.create_task(NewTask::from_backend_event(
        "other",
        other_run_id,
        TaskStatus::Pending,
    ))
    .await
    .unwrap();

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(paths::run_task_counts(run_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let counts: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(counts["pending"], 2);
    assert_eq!(counts["running"], 1);
    assert_eq!(counts["completed"], 1);
    assert_eq!(counts["failed"], 1);
    assert_eq!(counts["canceled"], 1);
    assert_eq!(counts["preempted"], 0);
    assert_eq!(counts["total"], 6);
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn run_task_counts_unknown_run_is_all_zero(pool: sqlx::SqlitePool) {
    let (app, _db, _temp) = create_test_server(pool).await;

    let unknown = Uuid::new_v4();

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(paths::run_task_counts(unknown))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    // Mirrors `GET /runs/{id}/tasks`: unknown runs are not an error.
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let counts: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(counts["pending"], 0);
    assert_eq!(counts["running"], 0);
    assert_eq!(counts["completed"], 0);
    assert_eq!(counts["failed"], 0);
    assert_eq!(counts["canceled"], 0);
    assert_eq!(counts["preempted"], 0);
    assert_eq!(counts["total"], 0);
}

/// Sends a `GET /api/v1/runs/{id}/tasks` request with the given query string
/// (appended after `?`) and returns the response status and parsed JSON body.
async fn list_run_tasks(
    app: &axum::Router,
    run_id: Uuid,
    query: &str,
) -> (StatusCode, serde_json::Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "{path}?{query}",
                    path = paths::list_run_tasks(run_id),
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, json)
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_run_tasks_rejects_non_positive_limit(pool: sqlx::SqlitePool) {
    let (app, db, _temp) = create_test_server(pool).await;

    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "test-user")
        .await
        .unwrap();
    let run_id = seed_run(&db, session_id, "pagination-run").await;

    for limit in ["0", "-1", "-100"] {
        let (status, body) = list_run_tasks(&app, run_id, &format!("limit={limit}")).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "limit={limit} should be rejected"
        );
        assert_eq!(body["kind"], "BadRequest");
        assert!(
            body["message"]
                .as_str()
                .unwrap_or_default()
                .contains("`limit` must be between"),
            "unexpected message: {}",
            body["message"]
        );
    }
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_run_tasks_rejects_offset_next_token(pool: sqlx::SqlitePool) {
    let (app, db, _temp) = create_test_server(pool).await;

    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "test-user")
        .await
        .unwrap();
    let run_id = seed_run(&db, session_id, "pagination-run").await;

    let (status, body) = list_run_tasks(&app, run_id, "next_token=-1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["kind"], "BadRequest");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("invalid `next_token`"),
        "unexpected message: {}",
        body["message"]
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_run_tasks_rejects_unparsable_next_token(pool: sqlx::SqlitePool) {
    let (app, db, _temp) = create_test_server(pool).await;

    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "test-user")
        .await
        .unwrap();
    let run_id = seed_run(&db, session_id, "pagination-run").await;

    let (status, body) = list_run_tasks(&app, run_id, "next_token=nope").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("invalid `next_token`"),
        "unexpected message: {}",
        body["message"]
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_run_tasks_accepts_valid_pagination(pool: sqlx::SqlitePool) {
    let (app, db, _temp) = create_test_server(pool).await;

    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "test-user")
        .await
        .unwrap();
    let run_id = seed_run(&db, session_id, "pagination-run").await;

    // Defaults (no `limit`, no `next_token`) are accepted.
    let (status, _) = list_run_tasks(&app, run_id, "").await;
    assert_eq!(status, StatusCode::OK);

    // Positive `limit` and a `next_token` from a previous page are accepted.
    for name in ["t1", "t2"] {
        db.create_task(NewTask::from_backend_event(
            name,
            run_id,
            TaskStatus::Pending,
        ))
        .await
        .unwrap();
    }
    let (status, page) = list_run_tasks(&app, run_id, "limit=1").await;
    assert_eq!(status, StatusCode::OK);
    let token = page["next_token"]
        .as_str()
        .expect("`next_token` should be set when more tasks remain");
    let (status, _) = list_run_tasks(&app, run_id, &format!("limit=10&next_token={token}")).await;
    assert_eq!(status, StatusCode::OK);
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_run_tasks_filters_by_run(pool: sqlx::SqlitePool) {
    let (app, db, _temp) = create_test_server(pool).await;

    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "test-user")
        .await
        .unwrap();

    let run_a = seed_run(&db, session_id, "run-a").await;
    let run_b = seed_run(&db, session_id, "run-b").await;

    for name in ["a1", "a2", "a3"] {
        db.create_task(NewTask::from_backend_event(
            name,
            run_a,
            TaskStatus::Pending,
        ))
        .await
        .unwrap();
    }
    for name in ["b1", "b2"] {
        db.create_task(NewTask::from_backend_event(
            name,
            run_b,
            TaskStatus::Pending,
        ))
        .await
        .unwrap();
    }

    let (status, body) = list_run_tasks(&app, run_a, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 3);

    let tasks = body["tasks"].as_array().expect("tasks should be an array");
    assert_eq!(tasks.len(), 3);

    let returned_names: std::collections::HashSet<&str> = tasks
        .iter()
        .map(|t| t["name"].as_str().expect("name is a string"))
        .collect();
    let expected_names: std::collections::HashSet<&str> = ["a1", "a2", "a3"].into_iter().collect();
    assert_eq!(returned_names, expected_names);

    // Every returned task must be scoped to `run_a`.
    let run_a_str = run_a.to_string();
    for task in tasks {
        assert_eq!(
            task["run_uuid"].as_str().expect("run_uuid is a string"),
            run_a_str
        );
    }
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_run_tasks_filters_by_status(pool: sqlx::SqlitePool) {
    let (app, db, _temp) = create_test_server(pool).await;

    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "test-user")
        .await
        .unwrap();
    let run_id = seed_run(&db, session_id, "status-filter-run").await;

    // Two pending (untouched), one running, one completed, one failed, one
    // canceled, no preempted.
    for name in ["s1", "s2", "s3", "s4", "s5", "s6"] {
        db.create_task(NewTask::from_backend_event(
            name,
            run_id,
            TaskStatus::Pending,
        ))
        .await
        .unwrap();
    }
    assert!(db.update_task_started("s3", Utc::now()).await.unwrap());
    assert!(
        db.update_task_completed("s4", Some(0), None, Utc::now())
            .await
            .unwrap()
    );
    assert!(
        db.update_task_failed("s5", "boom", Utc::now())
            .await
            .unwrap()
    );
    assert!(db.update_task_canceled("s6", Utc::now()).await.unwrap());

    // `pending` returns the two untouched tasks.
    let (status, body) = list_run_tasks(&app, run_id, "status=pending").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 2);
    let tasks = body["tasks"].as_array().expect("tasks should be an array");
    assert_eq!(tasks.len(), 2);
    for task in tasks {
        assert_eq!(task["status"].as_str().unwrap(), "pending");
    }

    // Single-row statuses.
    for (status_param, expected_name) in [
        ("running", "s3"),
        ("completed", "s4"),
        ("failed", "s5"),
        ("canceled", "s6"),
    ] {
        let (resp_status, body) =
            list_run_tasks(&app, run_id, &format!("status={status_param}")).await;
        assert_eq!(resp_status, StatusCode::OK);
        assert_eq!(body["total"], 1, "status={status_param} total mismatch");
        let tasks = body["tasks"].as_array().expect("tasks should be an array");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["name"].as_str().unwrap(), expected_name);
        assert_eq!(tasks[0]["status"].as_str().unwrap(), status_param);
    }

    // Empty filter result is a 200 with an empty list, not an error.
    let (status, body) = list_run_tasks(&app, run_id, "status=preempted").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0);
    assert!(
        body["tasks"]
            .as_array()
            .expect("tasks should be an array")
            .is_empty()
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_run_tasks_paginates(pool: sqlx::SqlitePool) {
    let (app, db, _temp) = create_test_server(pool).await;

    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "test-user")
        .await
        .unwrap();
    let run_id = seed_run(&db, session_id, "paginate-run").await;

    for name in ["t1", "t2", "t3", "t4", "t5"] {
        db.create_task(NewTask::from_backend_event(
            name,
            run_id,
            TaskStatus::Pending,
        ))
        .await
        .unwrap();
    }

    // Helper: collect a page's task names.
    fn names_of(body: &serde_json::Value) -> Vec<String> {
        body["tasks"]
            .as_array()
            .expect("tasks should be an array")
            .iter()
            .map(|t| t["name"].as_str().expect("name is a string").to_string())
            .collect()
    }

    // Page 1: limit=2, no token. Expect 2 items and a `next_token`.
    let (status, page1) = list_run_tasks(&app, run_id, "limit=2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page1["total"], 5);
    assert_eq!(page1["tasks"].as_array().unwrap().len(), 2);
    let token1 = page1["next_token"]
        .as_str()
        .expect("page 1 should have a `next_token`");

    // Page 2: follow the token. Expect 2 items and a `next_token`.
    let (status, page2) =
        list_run_tasks(&app, run_id, &format!("limit=2&next_token={token1}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page2["total"], 5);
    assert_eq!(page2["tasks"].as_array().unwrap().len(), 2);
    let token2 = page2["next_token"]
        .as_str()
        .expect("page 2 should have a `next_token`");

    // Page 3: follow the token. Expect 1 item and no `next_token`.
    let (status, page3) =
        list_run_tasks(&app, run_id, &format!("limit=2&next_token={token2}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page3["total"], 5);
    assert_eq!(page3["tasks"].as_array().unwrap().len(), 1);
    assert!(
        page3["next_token"].is_null(),
        "expected absent `next_token` on last page, got {}",
        page3["next_token"]
    );

    // Set-based union: every seeded task appears exactly once across the pages
    // (Option A: avoids depending on the SQLite tie-break order when multiple
    // rows share a `created_at` timestamp).
    let mut all_names: Vec<String> = Vec::new();
    all_names.extend(names_of(&page1));
    all_names.extend(names_of(&page2));
    all_names.extend(names_of(&page3));
    let unique: std::collections::HashSet<&String> = all_names.iter().collect();
    assert_eq!(
        unique.len(),
        all_names.len(),
        "duplicates across pages: {all_names:?}"
    );
    let expected: std::collections::HashSet<String> = ["t1", "t2", "t3", "t4", "t5"]
        .into_iter()
        .map(String::from)
        .collect();
    let returned: std::collections::HashSet<String> = all_names.into_iter().collect();
    assert_eq!(returned, expected);
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_run_tasks_unknown_run_returns_empty(pool: sqlx::SqlitePool) {
    let (app, _db, _temp) = create_test_server(pool).await;

    let unknown = Uuid::new_v4();
    let (status, body) = list_run_tasks(&app, unknown, "").await;

    // Mirrors `GET /runs/{id}/tasks/counts`: unknown runs are not an error.
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0);
    assert!(
        body["tasks"]
            .as_array()
            .expect("tasks should be an array")
            .is_empty()
    );
    assert!(
        body["next_token"].is_null(),
        "expected absent `next_token`, got {}",
        body["next_token"]
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_tasks_returns_empty_initially(pool: sqlx::SqlitePool) {
    let (app, ..) = create_test_server(pool).await;

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(paths::LIST_TASKS)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let json = response_json(response).await;
    assert_eq!(json["total"], 0);
    assert!(
        json["tasks"]
            .as_array()
            .expect("tasks should be an array")
            .is_empty()
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn task_endpoints_return_seeded_task_and_logs(pool: sqlx::SqlitePool) {
    let (app, db, ..) = create_test_server(pool).await;
    let run_id = seed_completed_task(&db).await;

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(paths::LIST_TASKS)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json = response_json(response).await;
    assert_eq!(json["total"], 1);
    assert_eq!(json["tasks"][0]["name"], "task-one");
    assert_eq!(json["tasks"][0]["run_uuid"], run_id.to_string());
    assert_eq!(json["tasks"][0]["status"], "completed");

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "{}?run_uuid={run_id}&status=completed&limit=1",
                    paths::LIST_TASKS
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json = response_json(response).await;
    assert_eq!(json["total"], 1);
    assert_eq!(json["tasks"].as_array().unwrap().len(), 1);
    assert!(json["next_token"].is_null());

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(paths::get_task("task-one"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json = response_json(response).await;
    assert_eq!(json["name"], "task-one");
    assert_eq!(json["status"], "completed");
    assert_eq!(json["exit_status"], 0);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("{}?limit=1", paths::get_task_logs("task-one")))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json = response_json(response).await;
    assert_eq!(json["total"], 2);
    assert_eq!(json["logs"].as_array().unwrap().len(), 1);
    let logs_token = json["next_token"]
        .as_str()
        .expect("`next_token` should be set when more logs remain")
        .to_string();

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "{}?source=stdout",
                    paths::get_task_logs("task-one")
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json = response_json(response).await;
    assert_eq!(json["total"], 1);
    assert_eq!(json["logs"][0]["source"], "stdout");
    assert_eq!(
        json["logs"][0]["chunk"],
        serde_json::json!([104, 101, 108, 108, 111])
    );

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "{}?next_token={logs_token}",
                    paths::get_task_logs("task-one")
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json = response_json(response).await;
    assert_eq!(json["total"], 2);
    assert_eq!(json["logs"].as_array().unwrap().len(), 1);
    assert!(json["next_token"].is_null());
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn task_endpoints_return_expected_errors(pool: sqlx::SqlitePool) {
    let (app, db, ..) = create_test_server(pool).await;
    seed_completed_task(&db).await;

    let cases = [
        (
            format!("{}?next_token=bad", paths::LIST_TASKS),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("{}?status=bad", paths::LIST_TASKS),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("{}?next_token=bad", paths::get_task_logs("task-one")),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("{}?source=bad", paths::get_task_logs("task-one")),
            StatusCode::BAD_REQUEST,
        ),
        (paths::get_task("missing-task"), StatusCode::NOT_FOUND),
        (paths::get_task_logs("missing-task"), StatusCode::NOT_FOUND),
    ];

    for (uri, status) in cases {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri.as_str())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status, "unexpected status for `{uri}`");
    }
}

/// Metrics must group attempts by call, report timings, constraints, and
/// retry causes, and total the attempts, retries, and cache hits.
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
#[sqlx::test]
async fn run_metrics_groups_attempts_by_call(pool: sqlx::SqlitePool) {
    let (app, db, _temp) = create_test_server(pool).await;

    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "tester")
        .await
        .unwrap();
    let run_id = seed_run(&db, session_id, "metrics-run").await;
    db.start_run(run_id, Utc::now()).await.unwrap();
    let backend = RunBackend::new(
        "hpc",
        &wdl::engine::config::BackendConfig::LsfApptainer {
            config: Default::default(),
        },
    );
    db.update_run_backend(run_id, &backend).await.unwrap();
    db.update_run_transfer_totals(run_id, r#"{"downloaded_bytes":1024,"uploaded_bytes":0}"#)
        .await
        .unwrap();

    // Call `wf-a`: a failed attempt that was retried, then a successful one.
    db.create_task(NewTask {
        name: "wf-a-x1",
        run_id,
        status: TaskStatus::Initializing,
        call_id: Some("wf-a"),
        attempt: 0,
        created_at: Utc::now(),
    })
    .await
    .unwrap();
    db.update_task_constraints("wf-a-x1", r#"{"cpu":2.0,"memory":1024}"#)
        .await
        .unwrap();
    db.update_task_pending("wf-a-x1", Utc::now()).await.unwrap();
    db.update_task_started("wf-a-x1", Utc::now()).await.unwrap();
    db.update_task_completed("wf-a-x1", Some(137), Some(9), Utc::now())
        .await
        .unwrap();
    assert!(
        db.update_task_termination_reason("wf-a-x1", "OUT_OF_MEMORY")
            .await
            .unwrap()
    );
    db.update_task_retry_cause("wf-a-x1", r#"{"kind":"unacceptable_exit_code","code":137}"#)
        .await
        .unwrap();

    db.create_task(NewTask {
        name: "wf-a-x2",
        run_id,
        status: TaskStatus::Initializing,
        call_id: Some("wf-a"),
        attempt: 1,
        created_at: Utc::now(),
    })
    .await
    .unwrap();
    db.update_task_started("wf-a-x2", Utc::now()).await.unwrap();
    db.update_task_completed("wf-a-x2", Some(0), None, Utc::now())
        .await
        .unwrap();
    db.update_task_utilization(
        "wf-a-x2",
        r#"{"max_memory":241172480,"cpu_time_ms":324000}"#,
    )
    .await
    .unwrap();

    // Call `wf-b`: served from the call cache.
    db.create_task(NewTask {
        name: "wf-b-x1",
        run_id,
        status: TaskStatus::Initializing,
        call_id: Some("wf-b"),
        attempt: 0,
        created_at: Utc::now(),
    })
    .await
    .unwrap();
    db.update_task_cached("wf-b-x1", Utc::now()).await.unwrap();

    // A legacy row without attempt attribution groups under its own name.
    db.create_task(NewTask::from_backend_event(
        "legacy-x1",
        run_id,
        TaskStatus::Pending,
    ))
    .await
    .unwrap();

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(paths::run_metrics(run_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json = response_json(response).await;

    // Run summary, including the execution environment and transfer proxy.
    assert_eq!(json["run"]["uuid"], run_id.to_string().as_str());
    assert_eq!(json["run"]["name"], "metrics-run");
    assert_eq!(json["run"]["backend"]["name"], "hpc");
    assert_eq!(json["run"]["backend"]["type"], "lsf_apptainer");
    assert_eq!(
        json["run"]["backend"]["info"]["max_concurrency"],
        serde_json::Value::Null
    );
    assert!(json["run"]["sprocket_version"].is_string());
    assert_eq!(json["run"]["transfer"]["downloaded_bytes"], 1024);
    assert_eq!(json["run"]["transfer"]["uploaded_bytes"], 0);

    // Totals.
    assert_eq!(json["totals"]["attempts"], 4);
    assert_eq!(json["totals"]["retries"], 1);
    assert_eq!(json["totals"]["cached"], 1);
    assert_eq!(json["totals"]["preempted"], 0);

    // Calls group their attempts.
    let calls = json["calls"].as_array().expect("calls should be an array");
    assert_eq!(calls.len(), 3);

    let wf_a = calls
        .iter()
        .find(|c| c["call_id"] == "wf-a")
        .expect("wf-a should be present");
    // A top-level call's short name is its identifier.
    assert_eq!(wf_a["name"], "wf-a");
    let attempts = wf_a["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);

    // The retried attempt reports its exit status, constraints, retry cause,
    // timings, and a log reference. Its status is `completed` — exit-code
    // interpretation lives in the engine, and the retry cause is what records
    // that the attempt was rejected and retried.
    assert_eq!(attempts[0]["name"], "wf-a-x1");
    assert_eq!(attempts[0]["attempt"], 0);
    assert_eq!(attempts[0]["status"], "completed");
    assert_eq!(attempts[0]["exit_status"], 137);
    assert_eq!(attempts[0]["exit_signal"], 9);
    assert_eq!(attempts[0]["termination_reason"], "OUT_OF_MEMORY");
    assert_eq!(attempts[0]["constraints"]["cpu"], 2.0);
    assert_eq!(attempts[0]["constraints"]["memory"], 1024);
    assert_eq!(attempts[0]["retry_cause"]["kind"], "unacceptable_exit_code");
    assert_eq!(attempts[0]["retry_cause"]["code"], 137);
    assert!(attempts[0]["wall_time_ms"].as_i64().unwrap() >= 0);
    assert!(attempts[0]["queued_ms"].as_i64().unwrap() >= 0);
    // The submitted attempt reports scheduler-pending time and allocated CPU
    // time (2 CPUs times its execution wall time).
    assert!(attempts[0]["pending_ms"].as_i64().unwrap() >= 0);
    assert_eq!(
        attempts[0]["allocated_cpu_time_ms"].as_i64().unwrap(),
        2 * attempts[0]["wall_time_ms"].as_i64().unwrap()
    );
    // Totals include the allocated CPU time.
    assert_eq!(
        json["totals"]["allocated_cpu_time_ms"],
        attempts[0]["allocated_cpu_time_ms"]
    );
    assert_eq!(json["totals"]["preemption_wasted_ms"], 0);
    // The unsubmitted attempt has no pending time.
    assert!(attempts[1]["pending_ms"].is_null());
    assert_eq!(attempts[0]["logs"], paths::get_task_logs("wf-a-x1"));

    // The successful attempt has no retry cause; its utilization (recorded
    // by the backend at termination) is reported.
    assert_eq!(attempts[1]["name"], "wf-a-x2");
    assert_eq!(attempts[1]["attempt"], 1);
    assert_eq!(attempts[1]["status"], "completed");
    assert!(attempts[1]["exit_signal"].is_null());
    assert!(attempts[1]["termination_reason"].is_null());
    assert!(attempts[1]["retry_cause"].is_null());
    assert_eq!(attempts[1]["utilization"]["max_memory"], 241172480);
    assert_eq!(attempts[1]["utilization"]["cpu_time_ms"], 324000);

    // The retried attempt has no utilization recorded.
    assert!(attempts[0]["utilization"].is_null());

    // The cached attempt reports no wall time (it never started executing).
    let wf_b = calls
        .iter()
        .find(|c| c["call_id"] == "wf-b")
        .expect("wf-b should be present");
    assert_eq!(wf_b["attempts"][0]["status"], "cached");
    assert!(wf_b["attempts"][0]["wall_time_ms"].is_null());
    assert!(wf_b["attempts"][0]["constraints"].is_null());

    // The legacy row falls back to its own name as the call id.
    assert!(calls.iter().any(|c| c["call_id"] == "legacy-x1"));
}

/// Transfer totals recorded before a run fails must still be reported by the
/// metrics endpoint: transfer accounting reflects data actually moved during
/// localization/delocalization, independent of whether the run went on to
/// succeed or fail.
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
#[sqlx::test]
async fn run_metrics_reports_transfer_totals_for_failed_run(pool: sqlx::SqlitePool) {
    let (app, db, _temp) = create_test_server(pool).await;

    let session_id = Uuid::new_v4();
    db.create_session(session_id, SprocketCommand::Server, "tester")
        .await
        .unwrap();
    let run_id = seed_run(&db, session_id, "failed-metrics-run").await;
    db.start_run(run_id, Utc::now()).await.unwrap();
    db.update_run_transfer_totals(run_id, r#"{"downloaded_bytes":2048,"uploaded_bytes":512}"#)
        .await
        .unwrap();

    db.create_task(NewTask {
        name: "wf-a-x1",
        run_id,
        status: TaskStatus::Initializing,
        call_id: Some("wf-a"),
        attempt: 0,
        created_at: Utc::now(),
    })
    .await
    .unwrap();
    db.update_task_started("wf-a-x1", Utc::now()).await.unwrap();
    db.update_task_completed("wf-a-x1", Some(1), None, Utc::now())
        .await
        .unwrap();

    db.fail_run(run_id, "task `wf-a-x1` failed", Utc::now())
        .await
        .unwrap();

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(paths::run_metrics(run_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json = response_json(response).await;

    assert_eq!(json["run"]["status"], "failed");
    assert_eq!(json["run"]["transfer"]["downloaded_bytes"], 2048);
    assert_eq!(json["run"]["transfer"]["uploaded_bytes"], 512);
}

/// Metrics for an unknown run must return 404.
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
#[sqlx::test]
async fn run_metrics_for_unknown_run_returns_404(pool: sqlx::SqlitePool) {
    let (app, _db, _temp) = create_test_server(pool).await;

    let id = Uuid::new_v4();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(paths::run_metrics(id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "NotFound");
    assert_eq!(body["message"], format!("run not found: `{id}`"));
}
