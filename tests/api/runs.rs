//! Run API end-to-end tests.

use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use axum::http::StatusCode;
use http_body_util::BodyExt;
use serde_json::json;
use sprocket::FallbackVersion;
use sprocket::ServerConfig;
use sprocket::server::AppState;
use sprocket::server::ServerFailureMode;
use sprocket::server::create_router;
use sprocket::server::paths;
use sprocket::system::v1::db::Database;
use sprocket::system::v1::db::Run;
use sprocket::system::v1::db::RunStatus;
use sprocket::system::v1::db::SprocketCommand;
use sprocket::system::v1::db::SqliteDatabase;
use sprocket::system::v1::db::TaskStatus;
use sprocket::system::v1::exec::local_configs;
use sprocket::system::v1::exec::svc::RunManagerCmd;
use sprocket::system::v1::exec::svc::RunManagerSvc;
use tempfile::TempDir;
use tokio::sync::oneshot;
use tower::ServiceExt;
use tower_http::cors::CorsLayer;
use url::Url;
use wdl::analysis::FeatureFlags;
use wdl::diagnostics::Mode;
use wdl::engine::CancellationContext;
use wdl::engine::ContainerImageOverrides;
use wdl::engine::config::FailureMode;
use wdl_modules::resolver::ModulesConfig;

/// Create a test server with real database and filesystem.
#[bon::builder]
async fn create_test_server(
    pool: sqlx::SqlitePool,
    dir: &TempDir,
    max_concurrent_runs: Option<usize>,
    eval_config: Option<wdl::engine::EvaluationConfig>,
    allowed_urls: Option<Vec<Url>>,
) -> (axum::Router, Arc<dyn Database>) {
    // Create a directory for WDL files and allow it
    let wdl_dir = dir.path().join("wdl");
    std::fs::create_dir(&wdl_dir).unwrap();

    let mut eval_config = eval_config.unwrap_or_default();
    eval_config.engine.output_dir = dir.path().into();

    let mut server_config = ServerConfig {
        allowed_file_paths: vec![wdl_dir],
        allowed_urls: allowed_urls.unwrap_or_default(),
        max_concurrent_runs: max_concurrent_runs.into(),
        ..Default::default()
    };
    server_config.validate().unwrap();
    let output_dir = eval_config.engine.output_dir.display().to_string();

    let db = SqliteDatabase::from_pool(pool).await.unwrap();
    let db: Arc<dyn Database> = Arc::new(db);

    let (_, run_manager_tx) = RunManagerSvc::spawn(
        1000,
        server_config,
        eval_config,
        ModulesConfig::default(),
        FallbackVersion::default(),
        FeatureFlags::default(),
        false,
        Mode::default(),
        true,
        db.clone(),
        ContainerImageOverrides::default(),
        CancellationContext::default(),
    )
    .await
    .expect("failed to create run manager service");

    // Wait manager to be ready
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

    (router, db)
}

/// Poll database until run matches a predicate or timeout.
async fn poll_for_run<F>(
    db: &Arc<dyn Database>,
    run_id: uuid::Uuid,
    predicate: F,
    timeout_secs: u64,
    error_msg: &str,
) -> Result<RunStatus, String>
where
    F: Fn(&Run) -> bool,
{
    let poll_interval = std::time::Duration::from_millis(100);
    let max_polls = (timeout_secs * 1000) / 100;

    let mut last_status = None;
    for _ in 0..max_polls {
        tokio::time::sleep(poll_interval).await;

        let run = db
            .get_run(run_id)
            .await
            .map_err(|e| format!("database error: {}", e))?
            .ok_or_else(|| "run not found".to_string())?;

        last_status = Some(run.status);
        if predicate(&run) {
            return Ok(run.status);
        }
    }

    Err(format!(
        "{} (timeout: {} seconds, last status: {:?})",
        error_msg, timeout_secs, last_status
    ))
}

/// Poll until run reaches any terminal state with `completed_at` set.
async fn poll_for_completion(
    db: &Arc<dyn Database>,
    run_id: uuid::Uuid,
    timeout_secs: u64,
) -> Result<RunStatus, String> {
    poll_for_run(
        db,
        run_id,
        |run| {
            matches!(
                run.status,
                RunStatus::Completed | RunStatus::Failed | RunStatus::Canceled
            ) && run.completed_at.is_some()
        },
        timeout_secs,
        "run did not complete",
    )
    .await
}

/// Poll until run reaches a specific status.
async fn poll_for_status(
    db: &Arc<dyn Database>,
    run_id: uuid::Uuid,
    expected: RunStatus,
    timeout_secs: u64,
) -> Result<RunStatus, String> {
    poll_for_run(
        db,
        run_id,
        |run| run.status == expected,
        timeout_secs,
        &format!("run did not reach status {:?}", expected),
    )
    .await
}

/// Poll until at least one task matching `prefix` reaches `Running` status.
async fn poll_for_task_running(
    db: &Arc<dyn Database>,
    run_id: uuid::Uuid,
    prefix: &str,
    timeout_secs: u64,
) -> Result<(), String> {
    let poll_interval = std::time::Duration::from_millis(250);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    loop {
        let tasks = db
            .list_tasks(Some(run_id), None, None, None)
            .await
            .map_err(|e| format!("database error: {}", e))?
            .records;
        if tasks
            .iter()
            .any(|t| t.name.starts_with(prefix) && t.status == TaskStatus::Running)
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            let statuses: Vec<_> = tasks
                .iter()
                .map(|t| format!("{}: {:?}", t.name, t.status))
                .collect();
            return Err(format!(
                "timed out waiting for task `{}` to reach Running (timeout: {}s, tasks: [{}])",
                prefix,
                timeout_secs,
                statuses.join(", ")
            ));
        }
        tokio::time::sleep(poll_interval).await;
    }
}

/// Simple WDL workflow for testing.
const SIMPLE_WORKFLOW: &str = r#"
version 1.2

workflow test {
    output {
        String message = "hello world"
        Int number = 42
    }
}
"#;

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn submit_run_and_verify_completion(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    // Write WDL to a file in the allowed directory
    let wdl_file = temp.path().join("wdl").join("test.wdl");
    std::fs::write(&wdl_file, SIMPLE_WORKFLOW).unwrap();

    // Submit run using file path
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let run_id = submit_response["uuid"].as_str().unwrap();
    let run_name = submit_response["name"].as_str().unwrap();

    // Verify run was created in database
    let run = db
        .get_run(run_id.parse().unwrap())
        .await
        .unwrap()
        .expect("run should exist in database");

    assert_eq!(run.name, run_name);

    // Wait for run to complete
    let run_id_uuid = run_id.parse().unwrap();
    let status = poll_for_completion(&db, run_id_uuid, 120)
        .await
        .expect("run should complete");

    assert_eq!(status, RunStatus::Completed);

    // Verify final database state
    let run = db.get_run(run_id_uuid).await.unwrap().unwrap();

    assert_eq!(run.status, RunStatus::Completed);
    assert!(run.started_at.is_some());
    assert!(run.completed_at.is_some());
    assert!(run.outputs.is_some());

    let outputs: serde_json::Value = serde_json::from_str(&run.outputs.unwrap()).unwrap();
    assert_eq!(outputs["test.message"], "hello world");
    assert_eq!(outputs["test.number"], 42);

    // Verify filesystem artifacts
    let run_dir = temp.path().join("runs").join("test");
    assert!(run_dir.exists(), "run directory should exist");

    // Find the timestamped execution directory
    let mut execution_dirs: Vec<_> = std::fs::read_dir(&run_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| !p.file_name().unwrap().to_str().unwrap().starts_with('_'))
        .collect();
    assert_eq!(
        execution_dirs.len(),
        1,
        "should have exactly one execution directory"
    );
    let execution_dir = execution_dirs.pop().unwrap();

    let outputs_file = execution_dir.join("outputs.json");
    assert!(outputs_file.exists(), "`outputs.json` should exist");

    let outputs_content = std::fs::read_to_string(outputs_file).unwrap();
    let outputs_json: serde_json::Value = serde_json::from_str(&outputs_content).unwrap();
    assert_eq!(outputs_json["test.message"], "hello world");
    assert_eq!(outputs_json["test.number"], 42);

    // Verify `_latest` symlink exists and points to the execution directory
    let latest_symlink = run_dir.join("_latest");
    assert!(
        latest_symlink.exists(),
        "`_latest` symlink should exist at `{}`",
        latest_symlink.display()
    );

    let metadata = std::fs::symlink_metadata(&latest_symlink).unwrap();
    assert!(metadata.is_symlink(), "`_latest` should be a symlink");

    let target = std::fs::read_link(&latest_symlink).unwrap();
    let resolved = latest_symlink.parent().unwrap().join(&target);
    assert!(resolved.exists(), "symlink should point to valid directory");

    // Verify symlink points to the execution directory we found
    assert_eq!(
        std::fs::canonicalize(&resolved).unwrap(),
        std::fs::canonicalize(&execution_dir).unwrap(),
        "`_latest` should point to the timestamped execution directory"
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn latest_symlink_updates_with_subsequent_runs(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    let wdl_file = temp.path().join("wdl").join("test.wdl");
    std::fs::write(&wdl_file, SIMPLE_WORKFLOW).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    // Submit first run
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id_1 = submit_response["uuid"].as_str().unwrap();

    // Wait for first run to complete
    let status = poll_for_completion(&db, run_id_1.parse().unwrap(), 120)
        .await
        .expect("first run should complete");
    assert_eq!(status, RunStatus::Completed);

    let run_dir = temp.path().join("runs").join("test");
    let latest_symlink = run_dir.join("_latest");

    // Get first execution directory
    let execution_dirs: Vec<_> = std::fs::read_dir(&run_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| !p.file_name().unwrap().to_str().unwrap().starts_with('_'))
        .collect();
    assert_eq!(execution_dirs.len(), 1);
    let first_execution_dir = &execution_dirs[0];

    // Verify `_latest` points to first run
    let target = std::fs::read_link(&latest_symlink).unwrap();
    let resolved = latest_symlink.parent().unwrap().join(&target);
    assert_eq!(
        std::fs::canonicalize(&resolved).unwrap(),
        std::fs::canonicalize(first_execution_dir).unwrap(),
        "`_latest` should point to first run"
    );

    // Submit second run
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id_2 = submit_response["uuid"].as_str().unwrap();

    // Wait for second run to complete
    let status = poll_for_completion(&db, run_id_2.parse().unwrap(), 120)
        .await
        .expect("second run should complete");
    assert_eq!(status, RunStatus::Completed);

    // Get all execution directories
    let execution_dirs: Vec<_> = std::fs::read_dir(&run_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| !p.file_name().unwrap().to_str().unwrap().starts_with('_'))
        .collect();
    assert_eq!(
        execution_dirs.len(),
        2,
        "should have two execution directories"
    );

    // Find the second execution directory (most recent)
    let second_execution_dir = execution_dirs
        .iter()
        .find(|p| *p != first_execution_dir)
        .unwrap();

    // Verify `_latest` now points to second run
    let target = std::fs::read_link(&latest_symlink).unwrap();
    let resolved = latest_symlink.parent().unwrap().join(&target);
    assert_eq!(
        std::fs::canonicalize(&resolved).unwrap(),
        std::fs::canonicalize(second_execution_dir).unwrap(),
        "`_latest` should be updated to point to second run"
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn cancel_running_run_lazy(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    // Write a WDL workflow whose single task sleeps briefly, produces output,
    // then completes. The sleep must be long enough for us to issue a cancel
    // while the task is still running.
    let wdl_content = r#"
version 1.2

workflow long_test {
    call sleep_task

    output {
        String result = sleep_task.result
    }
}

task sleep_task {
    command <<<
        sleep 5
        echo -n "completed"
    >>>

    output {
        String result = read_string(stdout())
    }

    runtime {
        container: "ubuntu:latest"
    }
}
"#;
    let wdl_file = temp.path().join("wdl").join("long.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    // Submit workflow
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id = submit_response["uuid"].as_str().unwrap();

    // Wait for the task to actually be running inside Docker before canceling
    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Running, 30)
        .await
        .expect("workflow should start running");
    poll_for_task_running(&db, run_id.parse().unwrap(), "sleep_task-", 60)
        .await
        .expect("sleep_task should be running");

    // Send a single cancel in slow (default) failure mode. This transitions
    // to the `Waiting` state, which prevents new tasks from starting but
    // lets currently running tasks finish. Since the only task is already
    // executing, it should complete successfully.
    let cancel_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(cancel_response.status(), StatusCode::OK);

    // The run should complete successfully despite the lazy cancellation
    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Completed, 30)
        .await
        .expect("run should complete successfully after lazy cancellation");

    let run = db.get_run(run_id.parse().unwrap()).await.unwrap().unwrap();
    assert!(run.started_at.is_some());
    assert!(run.completed_at.is_some());
    assert!(
        run.outputs.is_some(),
        "lazy-canceled run that completed should have outputs"
    );

    let outputs: serde_json::Value = serde_json::from_str(&run.outputs.unwrap()).unwrap();
    assert_eq!(
        outputs["long_test.result"], "completed",
        "task output should be preserved after lazy cancellation"
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn cancel_running_run_force(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    // Write a WDL workflow whose task sleeps long enough for us to issue two
    // cancel requests (lazy then force) while it is still running.
    let wdl_content = r#"
version 1.2

workflow long_test {
    call sleep_task

    output {
        String result = sleep_task.result
    }
}

task sleep_task {
    command <<<
        sleep 30
        echo -n "completed"
    >>>

    output {
        String result = read_string(stdout())
    }

    runtime {
        container: "ubuntu:latest"
    }
}
"#;
    let wdl_file = temp.path().join("wdl").join("long.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    // Submit workflow
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id = submit_response["uuid"].as_str().unwrap();

    // Wait for the task to actually be running inside Docker before canceling
    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Running, 30)
        .await
        .expect("workflow should start running");
    poll_for_task_running(&db, run_id.parse().unwrap(), "sleep_task-", 60)
        .await
        .expect("sleep_task should be running");

    // First cancel: transitions to `Waiting` (lazy cancel)
    let cancel_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(cancel_response.status(), StatusCode::OK);

    // Wait for the lazy cancel to be reflected in the database
    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Canceling, 15)
        .await
        .expect("run should reach `Canceling` status after first cancel");

    // Second cancel: transitions to `Canceling` (force cancel)
    let cancel_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(cancel_response.status(), StatusCode::OK);

    // The run should be canceled
    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Canceled, 15)
        .await
        .expect("run should reach `Canceled` status after force cancellation");

    let run = db.get_run(run_id.parse().unwrap()).await.unwrap().unwrap();
    assert!(run.started_at.is_some());
    assert!(run.completed_at.is_some());
    assert!(
        run.outputs.is_none(),
        "force-canceled run should not have outputs"
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn cancel_running_run_lazy_prevents_new_tasks(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    // Write a workflow with three sequential tasks. The first completes
    // immediately, the second sleeps (giving us time to cancel), and the third
    // depends on the second so it has not yet started when the cancel arrives.
    //
    // With lazy cancel:
    //   - `fast_task`: already completed before the cancel
    //   - `slow_task`: in-flight, allowed to finish
    //   - `final_task`: not yet started, should be canceled
    //
    // Because `final_task` never runs, the workflow cannot produce its outputs,
    // so the overall run ends as `Canceled`.
    let wdl_content = r#"
version 1.2

workflow sequential_test {
    call fast_task
    call slow_task { input: dep = fast_task.result }
    call final_task { input: dep = slow_task.result }

    output {
        String fast = fast_task.result
        String slow = slow_task.result
        String final_result = final_task.result
    }
}

task fast_task {
    command <<<
        echo -n "fast_done"
    >>>

    output {
        String result = read_string(stdout())
    }

    runtime {
        container: "ubuntu:latest"
    }
}

task slow_task {
    input {
        String dep
    }

    command <<<
        sleep 5
        echo -n "slow_done"
    >>>

    output {
        String result = read_string(stdout())
    }

    runtime {
        container: "ubuntu:latest"
    }
}

task final_task {
    input {
        String dep
    }

    command <<<
        echo -n "final_done"
    >>>

    output {
        String result = read_string(stdout())
    }

    runtime {
        container: "ubuntu:latest"
    }
}
"#;
    let wdl_file = temp.path().join("wdl").join("sequential.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    // Submit workflow
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id = submit_response["uuid"].as_str().unwrap();

    // Wait for workflow to start running
    let run_uuid: uuid::Uuid = run_id.parse().unwrap();
    poll_for_status(&db, run_uuid, RunStatus::Running, 30)
        .await
        .expect("workflow should start running");

    // Wait for `slow_task` to actually be running inside Docker before
    // canceling
    poll_for_task_running(&db, run_uuid, "slow_task-", 60)
        .await
        .expect("slow_task should be running");

    // Send a single cancel (lazy). `slow_task` should finish but `final_task`
    // should never start.
    let cancel_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(cancel_response.status(), StatusCode::OK);

    // The run should be canceled because the workflow could not fully complete.
    // Use `poll_for_completion` rather than `poll_for_status` to avoid a race
    // where the status is updated to `Canceled` before `completed_at` is set.
    let status = poll_for_completion(&db, run_uuid, 30)
        .await
        .expect("run should reach a terminal status after lazy cancellation");
    assert_eq!(status, RunStatus::Canceled);

    let run = db.get_run(run_uuid).await.unwrap().unwrap();
    assert!(run.started_at.is_some());
    assert!(
        run.outputs.is_none(),
        "partially-canceled workflow should not have outputs"
    );

    // Verify individual task statuses via the database.
    let tasks = db
        .list_tasks(Some(run_uuid), None, None, None)
        .await
        .unwrap()
        .records;

    // Only WDL tasks are recorded: work a backend runs on its own behalf, such
    // as the Docker backend's `chown` of a work directory, is not a task the
    // user submitted and must not appear among the run's tasks.
    for task in &tasks {
        assert!(
            !task.name.starts_with(wdl::engine::CLEANUP_TASK_NAME_PREFIX),
            "internal task `{name}` should not be recorded",
            name = task.name
        );
    }

    let wdl_tasks: Vec<_> = tasks
        .iter()
        .filter(|t| {
            t.name.starts_with("fast_task-")
                || t.name.starts_with("slow_task-")
                || t.name.starts_with("final_task-")
        })
        .collect();

    // `fast_task` and `slow_task` should have been created and completed
    // with successful exit statuses; `final_task` must never have started,
    // because the lazy cancel stopped the workflow before it could be
    // submitted to a backend.
    let fast_task = wdl_tasks
        .iter()
        .find(|t| t.name.starts_with("fast_task-"))
        .expect("fast_task should exist");
    assert_eq!(fast_task.status, TaskStatus::Completed);
    assert_eq!(fast_task.exit_status, Some(0));
    assert!(fast_task.completed_at.is_some());

    let slow_task = wdl_tasks
        .iter()
        .find(|t| t.name.starts_with("slow_task-"))
        .expect("slow_task should exist");
    assert_eq!(slow_task.status, TaskStatus::Completed);
    assert_eq!(slow_task.exit_status, Some(0));
    assert!(slow_task.completed_at.is_some());

    // Whether `final_task` is recorded at all depends on how far the workflow
    // got before the cancel landed: the engine creates the task's record when
    // it starts evaluating it, which is before it decides not to run it.
    // Either way it must never have executed.
    if let Some(final_task) = wdl_tasks.iter().find(|t| t.name.starts_with("final_task-")) {
        assert_eq!(final_task.status, TaskStatus::Canceled);
        assert!(
            final_task.started_at.is_none(),
            "final_task should never have started"
        );
        assert!(final_task.exit_status.is_none());
    }
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn cancel_running_run_fast_mode(pool: sqlx::SqlitePool) {
    // Create evaluation config with fast failure mode
    let temp = TempDir::new().unwrap();
    let (_server_config, eval_config) = local_configs(temp.path(), FailureMode::Fast).await;

    let (app, db) = create_test_server()
        .pool(pool)
        .dir(&temp)
        .eval_config(eval_config)
        .call()
        .await;

    // Write long-running WDL to a file
    let wdl_content = r#"
version 1.2

workflow long_test {
    call sleep_task
}

task sleep_task {
    command <<<
        sleep 30
    >>>

    runtime {
        container: "ubuntu:latest"
    }
}
"#;
    let wdl_file = temp.path().join("wdl").join("long.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    // Submit workflow
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id = submit_response["uuid"].as_str().unwrap();

    // Wait for the task to actually be running inside Docker before canceling
    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Running, 30)
        .await
        .expect("workflow should start running");
    poll_for_task_running(&db, run_id.parse().unwrap(), "sleep_task-", 60)
        .await
        .expect("sleep_task should be running");

    // With fast failure mode, single cancel request should go straight to
    // Cancelled
    let cancel_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(cancel_response.status(), StatusCode::OK);

    // Poll for the run to reach `Canceled` status
    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Canceled, 30)
        .await
        .expect("run should reach `Canceled` status after cancel");

    let run = db.get_run(run_id.parse().unwrap()).await.unwrap().unwrap();
    assert!(run.started_at.is_some());
    assert!(run.completed_at.is_some());
    assert!(run.outputs.is_none());
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn cancel_task_target_lazy(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    let wdl_content = r#"
version 1.2

task sleep_task {
    command <<<
        sleep 5
        echo -n "completed"
    >>>

    output {
        String result = read_string(stdout())
    }

    runtime {
        container: "ubuntu:latest"
    }
}
"#;
    let wdl_file = temp.path().join("wdl").join("task.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
        "target": "sleep_task",
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id = submit_response["uuid"].as_str().unwrap();

    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Running, 30)
        .await
        .expect("task should start running");
    poll_for_task_running(&db, run_id.parse().unwrap(), "sleep_task-", 60)
        .await
        .expect("sleep_task should be running");

    // Lazy cancel while the task is in-flight. Since this is the only task
    // and it is already executing, it should complete with its actual results.
    let cancel_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(cancel_response.status(), StatusCode::OK);

    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Completed, 30)
        .await
        .expect("task target should complete after lazy cancellation");

    let run = db.get_run(run_id.parse().unwrap()).await.unwrap().unwrap();
    assert!(run.started_at.is_some());
    assert!(run.completed_at.is_some());
    assert!(
        run.outputs.is_some(),
        "lazy-canceled task target should have outputs"
    );

    let outputs: serde_json::Value = serde_json::from_str(&run.outputs.unwrap()).unwrap();
    assert_eq!(
        outputs["sleep_task.result"], "completed",
        "task output should be preserved after lazy cancellation"
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn cancel_task_target_force(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    let wdl_content = r#"
version 1.2

task sleep_task {
    command <<<
        sleep 30
        echo -n "completed"
    >>>

    output {
        String result = read_string(stdout())
    }

    runtime {
        container: "ubuntu:latest"
    }
}
"#;
    let wdl_file = temp.path().join("wdl").join("task.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
        "target": "sleep_task",
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id = submit_response["uuid"].as_str().unwrap();

    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Running, 30)
        .await
        .expect("task should start running");
    poll_for_task_running(&db, run_id.parse().unwrap(), "sleep_task-", 60)
        .await
        .expect("sleep_task should be running");

    // First cancel: lazy
    let cancel_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(cancel_response.status(), StatusCode::OK);

    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Canceling, 15)
        .await
        .expect("task target should reach `Canceling` after first cancel");

    // Second cancel: force
    let cancel_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(cancel_response.status(), StatusCode::OK);

    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Canceled, 15)
        .await
        .expect("task target should reach `Canceled` after force cancellation");

    let run = db.get_run(run_id.parse().unwrap()).await.unwrap().unwrap();
    assert!(run.started_at.is_some());
    assert!(run.completed_at.is_some());
    assert!(
        run.outputs.is_none(),
        "force-canceled task target should not have outputs"
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn cancel_task_target_fast_mode(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (_server_config, eval_config) = local_configs(temp.path(), FailureMode::Fast).await;

    let (app, db) = create_test_server()
        .pool(pool)
        .dir(&temp)
        .eval_config(eval_config)
        .call()
        .await;

    let wdl_content = r#"
version 1.2

task sleep_task {
    command <<<
        sleep 30
    >>>

    runtime {
        container: "ubuntu:latest"
    }
}
"#;
    let wdl_file = temp.path().join("wdl").join("task.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
        "target": "sleep_task",
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id = submit_response["uuid"].as_str().unwrap();

    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Running, 30)
        .await
        .expect("task should start running");
    poll_for_task_running(&db, run_id.parse().unwrap(), "sleep_task-", 60)
        .await
        .expect("sleep_task should be running");

    let cancel_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(cancel_response.status(), StatusCode::OK);

    poll_for_status(&db, run_id.parse().unwrap(), RunStatus::Canceled, 30)
        .await
        .expect("task target should reach `Canceled` after fast mode cancel");

    let run = db.get_run(run_id.parse().unwrap()).await.unwrap().unwrap();
    assert!(run.started_at.is_some());
    assert!(run.completed_at.is_some());
    assert!(run.outputs.is_none());
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn submit_run_with_invalid_wdl(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    // Write invalid WDL to a file
    let wdl_content = r#"
version 1.2

this is not valid WDL syntax
"#;
    let wdl_file = temp.path().join("wdl").join("invalid.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    // Submit workflow
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    // Run is now accepted and analysis happens async
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id: uuid::Uuid = submit_response["uuid"].as_str().unwrap().parse().unwrap();

    let status = poll_for_completion(&db, run_id, 120).await.unwrap();
    assert_eq!(
        status,
        RunStatus::Failed,
        "run should fail due to invalid WDL"
    );

    let run = db.get_run(run_id).await.unwrap().unwrap();
    assert!(run.error.is_some(), "error message should be set");
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn submit_run_with_forbidden_file_path(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, _) = create_test_server().pool(pool).dir(&temp).call().await;

    // Write WDL to a file outside the allowed directory
    let forbidden_dir = temp.path().join("forbidden");
    std::fs::create_dir(&forbidden_dir).unwrap();

    let wdl_file = forbidden_dir.join("test.wdl");
    std::fs::write(&wdl_file, SIMPLE_WORKFLOW).unwrap();

    // Submit workflow using forbidden file path
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn submit_run_with_invalid_index_path(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    let wdl_file = temp.path().join("test.wdl");
    std::fs::write(&wdl_file, SIMPLE_WORKFLOW).unwrap();

    // An index path that escapes the index directory is rejected before the run
    // is created.
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
        "index_on": "../escape",
    });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        db.list_runs(None, None, None)
            .await
            .unwrap()
            .records
            .is_empty()
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn get_run_not_found(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, ..) = create_test_server().pool(pool).dir(&temp).call().await;

    let fake_id = uuid::Uuid::new_v4();

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(paths::get_run(fake_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_runs_with_filtering(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    // Submit multiple workflows
    let wdl_file = temp.path().join("wdl").join("test.wdl");
    std::fs::write(&wdl_file, SIMPLE_WORKFLOW).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    // Submit 3 workflows and collect their IDs
    let mut run_ids = Vec::new();
    for _ in 0..3 {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(paths::LIST_RUNS)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
        run_ids.push(submit_response["uuid"].as_str().unwrap().to_string());
    }

    // Wait for all workflows to complete
    for run_id in &run_ids {
        poll_for_completion(&db, run_id.parse().unwrap(), 120)
            .await
            .expect("workflow should complete");
    }

    // Verify no running workflows
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("{}?status=running", paths::LIST_RUNS))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_response: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(list_response["total"], 0);
    assert_eq!(list_response["runs"].as_array().unwrap().len(), 0);

    // List all workflows
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(paths::LIST_RUNS)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_response: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(list_response["total"], 3);
    assert_eq!(list_response["runs"].as_array().unwrap().len(), 3);

    // List with limit
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("{}?limit=2", paths::LIST_RUNS))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_response: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(list_response["total"], 3);
    assert_eq!(list_response["runs"].as_array().unwrap().len(), 2);
    let first_page: Vec<_> = list_response["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["uuid"].clone())
        .collect();
    let next_token = list_response["next_token"]
        .as_str()
        .expect("`next_token` should be set when more runs remain")
        .to_string();

    // Follow the `next_token` to the last page
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "{}?limit=2&next_token={next_token}",
                    paths::LIST_RUNS
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_response: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(list_response["total"], 3);
    let runs = list_response["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert!(
        !first_page.contains(&runs[0]["uuid"]),
        "the second page should not repeat runs from the first page"
    );
    assert!(
        list_response["next_token"].is_null(),
        "`next_token` should be `null` on the last page"
    );

    // List with status filter (completed)
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("{}?status=completed", paths::LIST_RUNS))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_response: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(list_response["total"], 3);
    assert_eq!(list_response["runs"].as_array().unwrap().len(), 3);

    // Verify all are completed
    for workflow in list_response["runs"].as_array().unwrap() {
        assert_eq!(workflow["status"], "completed");
    }
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn cancel_already_completed_run(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    // Submit and wait for completion
    let wdl_file = temp.path().join("wdl").join("test.wdl");
    std::fs::write(&wdl_file, SIMPLE_WORKFLOW).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id = submit_response["uuid"].as_str().unwrap();

    // Wait for completion
    let status = poll_for_completion(&db, run_id.parse().unwrap(), 120)
        .await
        .expect("workflow should complete");
    assert_eq!(status, RunStatus::Completed);

    // Get workflow outputs
    let outputs_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(paths::get_run_outputs(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(outputs_response.status(), StatusCode::OK);

    let body = outputs_response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let outputs_json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(outputs_json["outputs"]["test.message"], "hello world");
    assert_eq!(outputs_json["outputs"]["test.number"], 42);

    // Try to cancel already completed run - should fail
    let cancel_response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        cancel_response.status(),
        StatusCode::CONFLICT,
        "should not be able to cancel a completed run"
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn run_with_indexing(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    let wdl_file = temp.path().join("wdl").join("test.wdl");
    std::fs::write(&wdl_file, SIMPLE_WORKFLOW).unwrap();

    // Submit workflow with index_on parameter
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
        "index_on": "index_test/sample",
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id = submit_response["uuid"].as_str().unwrap();

    // Wait for completion
    let status = poll_for_completion(&db, run_id.parse().unwrap(), 120)
        .await
        .expect("workflow should complete");
    assert_eq!(status, RunStatus::Completed);

    // Verify final database state
    let run = db.get_run(run_id.parse().unwrap()).await.unwrap().unwrap();

    assert_eq!(run.status, RunStatus::Completed);
    assert!(run.started_at.is_some());
    assert!(run.completed_at.is_some());
    assert!(
        run.error.is_none(),
        "completed workflow should not have error"
    );
    assert!(
        run.outputs.is_some(),
        "completed workflow should have outputs"
    );

    // Verify that `index_directory` was set
    assert!(
        run.index_directory.is_some(),
        "index_directory should be set when index_on is provided"
    );

    assert_eq!(
        run.index_directory.as_deref(),
        Some("./index/index_test/sample")
    );

    let index_path = temp.path().join("index").join("index_test").join("sample");

    assert!(
        index_path.exists(),
        "index directory should exist at {:?}",
        index_path
    );

    // Verify `outputs.json` was created in the index directory
    let outputs_json_path = index_path.join("outputs.json");
    assert!(
        outputs_json_path.exists(),
        "outputs.json should exist in index directory at {:?}",
        outputs_json_path
    );

    // Verify we can read and parse the outputs
    let outputs_content =
        std::fs::read_to_string(&outputs_json_path).expect("should be able to read outputs.json");
    let outputs: serde_json::Value =
        serde_json::from_str(&outputs_content).expect("outputs.json should be valid JSON");

    // The outputs are serialized with the workflow name as a prefix
    assert_eq!(outputs["test.message"], "hello world");
    assert_eq!(outputs["test.number"], 42);
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn max_concurrent_runs_limit(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server()
        .pool(pool)
        .dir(&temp)
        .max_concurrent_runs(1)
        .call()
        .await;

    // Create a workflow that takes a bit of time to complete
    let wdl_content = r#"
version 1.2

workflow slow_test {
    call slow_task
}

task slow_task {
    command <<<
        sleep 1
    >>>

    runtime {
        container: "ubuntu:latest"
    }
}
"#;
    let wdl_file = temp.path().join("wdl").join("slow.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    // Submit two workflows quickly
    let mut run_ids = vec![];
    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(paths::LIST_RUNS)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
        run_ids.push(submit_response["uuid"].as_str().unwrap().to_string());
    }

    // Check that at least one is `queued` while the other is `running`
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let mut statuses = vec![];
    for id in &run_ids {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(paths::get_run(id.parse().unwrap()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let status_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        statuses.push(status_json["status"].as_str().unwrap().to_string());
    }

    // With `max_concurrent_workflows=1`, one run holds the permit and the other
    // waits for it
    assert!(
        statuses.contains(&"running".to_string())
            || statuses.contains(&"analyzing".to_string())
            || statuses.contains(&"queued".to_string()),
        "at least one workflow should be `running`, `analyzing`, or `queued`, got {:?}",
        statuses
    );

    // Wait both to complete
    for id in &run_ids {
        poll_for_completion(&db, id.parse().unwrap(), 120)
            .await
            .expect("run should complete");
    }

    // Verify both `completed` successfully
    for id in &run_ids {
        let run = db.get_run(id.parse().unwrap()).await.unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Completed);
    }
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn execute_task_with_explicit_target(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    // Create a WDL with both a workflow and a task
    let wdl_content = r#"
version 1.2

workflow main_workflow {
    call my_task

    output {
        String result = my_task.message
    }
}

task my_task {
    command <<<
    >>>

    output {
        String message = "hello from task"
    }
}
"#;
    let wdl_file = temp.path().join("wdl").join("task.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
        "target": "my_task",
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id = submit_response["uuid"].as_str().unwrap();

    // Wait for task to complete
    let status = poll_for_completion(&db, run_id.parse().unwrap(), 120)
        .await
        .expect("task should complete");
    assert_eq!(status, RunStatus::Completed);

    // Get outputs to verify task was executed
    let outputs_response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(paths::get_run_outputs(run_id.parse().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(outputs_response.status(), StatusCode::OK);

    let body = outputs_response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let outputs_json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(
        outputs_json["outputs"]["my_task.message"]
            .as_str()
            .unwrap()
            .trim(),
        "hello from task",
        "should execute the task with explicit target"
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn ambiguous_document_requires_target(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    // Create a WDL with multiple tasks and no workflow
    let wdl_content = r#"
version 1.2

task task_one {
    command <<< echo "one" >>>
    runtime { container: "ubuntu:latest" }
}

task task_two {
    command <<< echo "two" >>>
    runtime { container: "ubuntu:latest" }
}
"#;
    let wdl_file = temp.path().join("wdl").join("ambiguous.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    // Submit without specifying target
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    // Run is accepted and analysis happens async
    assert_eq!(response.status(), StatusCode::OK, "run should be accepted");

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id: uuid::Uuid = submit_response["uuid"].as_str().unwrap().parse().unwrap();

    let status = poll_for_completion(&db, run_id, 120).await.unwrap();
    assert_eq!(
        status,
        RunStatus::Failed,
        "run should fail when target is ambiguous"
    );

    let run = db.get_run(run_id).await.unwrap().unwrap();
    let error_message = run.error.as_ref().unwrap();
    assert!(
        error_message.contains("a target cannot be inferred"),
        "error message should indicate target is required, got: {}",
        error_message
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn target_not_found_fails_run(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    let wdl_file = temp.path().join("wdl").join("test.wdl");
    std::fs::write(&wdl_file, SIMPLE_WORKFLOW).unwrap();

    // Submit with non-existent target
    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
        "target": "nonexistent_workflow",
    });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    // Run is accepted and analysis happens async
    assert_eq!(response.status(), StatusCode::OK, "run should be accepted");

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id: uuid::Uuid = submit_response["uuid"].as_str().unwrap().parse().unwrap();

    let status = poll_for_completion(&db, run_id, 120).await.unwrap();
    assert_eq!(
        status,
        RunStatus::Failed,
        "run should fail when target not found"
    );

    let run = db.get_run(run_id).await.unwrap().unwrap();
    let error_message = run.error.as_ref().unwrap();
    assert!(
        error_message.contains("nonexistent_workflow"),
        "error message should include target name, got: {}",
        error_message
    );
    assert!(
        error_message.contains("not found"),
        "error message should indicate target not found, got: {}",
        error_message
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn empty_document_fails_run(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;

    // Create a WDL with no workflow and no tasks
    let wdl_content = r#"
version 1.2
"#;
    let wdl_file = temp.path().join("wdl").join("empty.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    // Run is accepted and analysis happens async
    assert_eq!(response.status(), StatusCode::OK, "run should be accepted");

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id: uuid::Uuid = submit_response["uuid"].as_str().unwrap().parse().unwrap();

    let status = poll_for_completion(&db, run_id, 120).await.unwrap();
    assert_eq!(
        status,
        RunStatus::Failed,
        "run should fail when document has no executable target"
    );

    let run = db.get_run(run_id).await.unwrap().unwrap();
    let error_message = run.error.as_ref().unwrap();
    assert!(
        error_message.contains("there must be at least one task, workflow, or struct definition"),
        "error message should indicate no executable target, got: {}",
        error_message
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn events_are_received_during_execution(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (server_config, eval_config) = local_configs(temp.path(), FailureMode::default()).await;

    let db: Arc<dyn Database> = Arc::new(SqliteDatabase::from_pool(pool).await.unwrap());

    // Create events and subscribe to crankshaft events
    let (_, manager) = RunManagerSvc::spawn(
        1000,
        server_config,
        eval_config,
        ModulesConfig::default(),
        FallbackVersion::default(),
        FeatureFlags::default(),
        false,
        Mode::default(),
        true,
        db.clone(),
        ContainerImageOverrides::default(),
        CancellationContext::default(),
    )
    .await
    .expect("failed to create run manager service");

    // Write workflow with task that will generate events
    let workflow_path = temp.path().join("test.wdl");
    std::fs::write(
        &workflow_path,
        r#"
version 1.2

task hello {
    input { String name }
    command <<< echo "Hello, ~{name}!" >>>
    output { String message = read_string(stdout()) }
}

workflow test {
    input { String name }
    call hello { input: name = name }
    output { String message = hello.message }
}
"#,
    )
    .unwrap();

    // Submit run
    let (tx, rx) = oneshot::channel();
    manager
        .send(RunManagerCmd::Submit {
            source: workflow_path.to_str().unwrap().to_string(),
            inputs: json!({"test.name": "World"}).as_object().unwrap().clone(),
            target: None,
            index_on: None,
            rx: tx,
        })
        .await
        .unwrap();
    let submit_response = rx.await.unwrap().unwrap();
    let mut events_rx = submit_response.events.subscribe_crankshaft().unwrap();
    // Wait for the task to finish.
    submit_response.handle.await.unwrap();

    // Collect events - we should have received some crankshaft events
    let mut event_count = 0;
    while let Ok(event) = events_rx.try_recv() {
        event_count += 1;
        drop(event); // Just count them
    }
    assert!(event_count > 0, "should receive crankshaft events");
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn invalid_next_token_returns_error(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, _db) = create_test_server().pool(pool).dir(&temp).call().await;

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("{}?next_token=not_a_number", paths::LIST_RUNS))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("invalid `next_token`")
    );
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn list_runs_returns_empty_initially(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, _) = create_test_server().pool(pool).dir(&temp).call().await;

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/runs")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["total"], 0);
    assert!(json["runs"].as_array().unwrap().is_empty());
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn get_run_returns_seeded_run(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, db) = create_test_server().pool(pool).dir(&temp).call().await;
    let session_id = uuid::Uuid::new_v4();
    let run_id = uuid::Uuid::new_v4();

    db.create_session(session_id, SprocketCommand::Server, "tester")
        .await
        .unwrap();
    db.create_run(
        run_id,
        session_id,
        "seeded-run",
        "workflow.wdl",
        Some("workflow"),
        r#"{"workflow.message":"hello"}"#,
    )
    .await
    .unwrap();
    db.update_run_outputs(run_id, r#"{"workflow.result":"ok"}"#)
        .await
        .unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/runs/{run_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["uuid"], run_id.to_string());
    assert_eq!(json["session_uuid"], session_id.to_string());
    assert_eq!(json["name"], "seeded-run");
    assert_eq!(json["source"], "workflow.wdl");
    assert_eq!(json["target"], "workflow");
    assert_eq!(json["status"], "queued");
    assert_eq!(json["inputs"], r#"{"workflow.message":"hello"}"#);
    assert_eq!(json["outputs"], r#"{"workflow.result":"ok"}"#);
}

#[sqlx::test]
async fn submit_run_records_backend(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (mut server_config, eval_config) = local_configs(temp.path(), FailureMode::default()).await;
    server_config.backend = "my-local".into();

    let (app, db) = create_test_server()
        .pool(pool)
        .dir(&temp)
        .eval_config(eval_config)
        .call()
        .await;

    let wdl_file = temp.path().join("wdl").join("test.wdl");
    std::fs::write(&wdl_file, SIMPLE_WORKFLOW).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id: uuid::Uuid = submit_response["uuid"].as_str().unwrap().parse().unwrap();

    // The backend is recorded when execution starts.
    let status = poll_for_completion(&db, run_id, 120)
        .await
        .expect("run should complete");
    assert_eq!(status, RunStatus::Completed);

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/runs/{run_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json["backend"],
        json!({"name": "my-local", "type": "local", "info": {"cpu": null, "memory": null}})
    );
}

#[sqlx::test]
async fn backend_secrets_are_never_persisted(pool: sqlx::SqlitePool) {
    use wdl::engine::config::BackendConfig;
    use wdl::engine::config::BasicAuthConfig;
    use wdl::engine::config::TesBackendAuthConfig;
    use wdl::engine::config::TesBackendConfig;

    const SECRETS: &[&str] = &[
        "basic-password",
        "service-password",
        "service-query-token",
        "inputs-sas-token",
        "outputs-sas-token",
    ];

    let temp = TempDir::new().unwrap();
    // The TES service is unreachable, so the run fails after the backend is
    // recorded.
    let eval_config = wdl::engine::EvaluationConfig {
        backend: BackendConfig::Tes {
            config: TesBackendConfig {
                cgroup_usage: true,
                resource_usage_metadata: false,
                service: "http://user:service-password@127.0.0.1:9/?token=service-query-token"
                    .parse()
                    .unwrap(),
                auth: Some(TesBackendAuthConfig::Basic {
                    config: BasicAuthConfig {
                        username: "user".into(),
                        password: Some("basic-password".into()),
                    },
                }),
                inputs: "s3://bucket/inputs/?sig=inputs-sas-token".parse().unwrap(),
                outputs: "s3://bucket/outputs/?sig=outputs-sas-token"
                    .parse()
                    .unwrap(),
                interval: None,
                retries: Some(0),
                max_concurrency: None,
                insecure: true,
            },
        },
        ..Default::default()
    };

    let (app, db) = create_test_server()
        .pool(pool.clone())
        .dir(&temp)
        .eval_config(eval_config)
        .call()
        .await;

    let wdl_file = temp.path().join("wdl").join("test.wdl");
    std::fs::write(&wdl_file, SIMPLE_WORKFLOW).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": {},
    });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id: uuid::Uuid = submit_response["uuid"].as_str().unwrap().parse().unwrap();

    poll_for_completion(&db, run_id, 120)
        .await
        .expect("run should finish");

    let run = db.get_run(run_id).await.unwrap().expect("run should exist");
    assert_eq!(
        run.backend.as_deref(),
        Some(
            r#"{"name":"cloud","type":"tes","info":{"service":"http://127.0.0.1:9/","max_concurrency":null}}"#
        )
    );

    // Check every value in every table, not just the backend columns.
    let tables: Vec<String> =
        sqlx::query_scalar("select name from sqlite_master where type = 'table'")
            .fetch_all(&pool)
            .await
            .unwrap();
    for table in tables {
        let columns: Vec<String> = sqlx::query_scalar("select name from pragma_table_info(?)")
            .bind(&table)
            .fetch_all(&pool)
            .await
            .unwrap();
        for column in columns {
            let values: Vec<Option<Vec<u8>>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                r#"select cast("{column}" as blob) from "{table}""#
            )))
            .fetch_all(&pool)
            .await
            .unwrap();
            for value in values.into_iter().flatten() {
                let value = String::from_utf8_lossy(&value);
                for secret in SECRETS {
                    assert!(
                        !value.contains(secret),
                        "secret `{secret}` was persisted in `{table}.{column}`: {value}"
                    );
                }
            }
        }
    }
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn submit_run_rejects_non_object_inputs(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, _) = create_test_server().pool(pool).dir(&temp).call().await;
    let submit_request = json!({
        "source": "workflow.wdl",
        "inputs": [],
    });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/runs")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["message"], "inputs must be a JSON object");
}

#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn missing_run_action_endpoints_return_404(pool: sqlx::SqlitePool) {
    let temp = TempDir::new().unwrap();
    let (app, _) = create_test_server().pool(pool).dir(&temp).call().await;
    let run_id = uuid::Uuid::new_v4();

    for (method, uri) in [
        ("POST", format!("/api/v1/runs/{run_id}/cancel")),
        ("GET", format!("/api/v1/runs/{run_id}/outputs")),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}

/// Canceling a run that is transferring an input must record the run as
/// canceled rather than failed.
///
/// Tearing down a transfer surfaces as an ordinary evaluation error rather than
/// as the cancellation that task execution reports, so the run's outcome has to
/// be classified from the cancellation context.
#[sqlx::test]
#[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
async fn cancel_run_during_input_transfer(pool: sqlx::SqlitePool) {
    use tokio::io::AsyncReadExt as _;
    use tokio::io::AsyncWriteExt as _;

    let temp = TempDir::new().unwrap();
    let (_, eval_config) = local_configs(temp.path(), FailureMode::default()).await;

    /// The advertised size of the input the origin never finishes sending.
    const INPUT_SIZE: usize = 1024 * 1024;

    // An origin that answers the existence probe but stalls part way through
    // the body, so the run is stuck transferring the input until it is
    // canceled.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match stream.read(&mut chunk).await {
                        Ok(0) => return,
                        Ok(n) => {
                            request.extend_from_slice(&chunk[..n]);
                            if request.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                }

                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {INPUT_SIZE}\r\nContent-Type: \
                     application/octet-stream\r\n\r\n"
                );
                if stream.write_all(head.as_bytes()).await.is_err() {
                    return;
                }

                if !request.starts_with(b"HEAD") {
                    // Send a token amount of the body and then never finish it.
                    let _ = stream.write_all(&[0u8; 64]).await;
                    std::future::pending::<()>().await
                }
            });
        }
    });

    let (app, db) = create_test_server()
        .dir(&temp)
        .pool(pool)
        .eval_config(eval_config)
        .allowed_urls(vec![format!("http://127.0.0.1:{port}/").parse().unwrap()])
        .call()
        .await;

    let wdl_content = r#"
version 1.2

task measure {
    input {
        File data
    }

    command <<<
        wc -c < '~{data}'
    >>>

    output {
        String size = read_string(stdout())
    }

    runtime {
        container: "ubuntu:latest"
    }
}

workflow transfer_test {
    input {
        File data
    }

    call measure { input: data }

    output {
        String size = measure.size
    }
}
"#;
    let wdl_file = temp.path().join("wdl").join("transfer.wdl");
    std::fs::write(&wdl_file, wdl_content).unwrap();

    let submit_request = json!({
        "source": wdl_file.to_str().unwrap(),
        "inputs": { "transfer_test.data": format!("http://127.0.0.1:{port}/input.txt") },
    });

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::LIST_RUNS)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&submit_request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let run_id: uuid::Uuid = submit_response["uuid"].as_str().unwrap().parse().unwrap();

    // Wait until evaluation has begun and is therefore stalled on the transfer.
    poll_for_status(&db, run_id, RunStatus::Running, 60)
        .await
        .expect("run should start running");

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(paths::cancel_run(run_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let status = poll_for_completion(&db, run_id, 60)
        .await
        .expect("run should reach a terminal status");

    assert_eq!(
        status,
        RunStatus::Canceled,
        "a canceled transfer should be reported as a cancellation, not a failure"
    );

    // No task may be left claiming to be working once the run is over.
    let tasks = db
        .list_tasks(Some(run_id), None, None, None)
        .await
        .unwrap()
        .records;
    for task in tasks {
        assert!(
            matches!(
                task.status,
                TaskStatus::Completed
                    | TaskStatus::Cached
                    | TaskStatus::Failed
                    | TaskStatus::Canceled
                    | TaskStatus::Preempted
            ),
            "task `{name}` was left in status `{status}`",
            name = task.name,
            status = task.status
        );
    }

    origin.abort();
}
