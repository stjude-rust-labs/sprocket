//! Exercise both command builders without submitting a job or pulling an image.

use std::env;
use std::iter;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;

use crankshaft::events::next_task_id;
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::fs;
use tokio::fs::File;

use super::*;
use crate::ContentKind;
use crate::EvaluationPath;
use crate::Events;
use crate::GuestPath;
use crate::ImageSource;
use crate::ONE_GIBIBYTE;
use crate::backend::ApptainerRuntime;
use crate::backend::Input;
use crate::backend::apptainer::APPTAINER_EXIT_CODE_FILE_NAME;
use crate::backend::hpc::APPTAINER_COMMAND_FILE_NAME;
use crate::backend::tests::EvalContext;
use crate::config::DEFAULT_TASK_SHELL;

/// Compare command text verbatim, including shell escapes and line
/// continuations.
fn compare(root: &Path, file: &str, actual: &str) -> Result<()> {
    let path = Path::new("tests/lsf-apptainer").join(file);
    let actual = actual.replace(root.to_str().unwrap(), "/test");
    if env::var_os("BLESS").is_some() {
        std::fs::write(path, actual)?;
    } else {
        let expected = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read `{}`", path.display()))?;
        assert_eq!(expected, actual, "{file}");
    }
    Ok(())
}

/// Check the exact argument boundaries passed to LSF and the script it runs.
async fn check_commands(
    root: &Path,
    runtime: &ApptainerRuntime,
    config: &LsfApptainerBackendConfig,
    request: &ExecuteTaskRequest<'_>,
) -> Result<String> {
    let path = request.attempt_dir.join(APPTAINER_COMMAND_FILE_NAME);
    let command = LsfScheduler::build_bsub_command(config, request, &path).await?;
    let command = command.as_std();
    let args: Vec<_> = iter::once(command.get_program())
        .chain(command.get_args())
        .map(|arg| arg.to_str().unwrap())
        .collect();
    compare(
        root,
        &format!("{}.json", request.name),
        &format!("{}\n", serde_json::to_string_pretty(&args)?),
    )?;

    let (script, _) = runtime
        .generate_script(
            &config.apptainer,
            DEFAULT_TASK_SHELL,
            request,
            next_task_id(),
        )
        .await?
        .expect("task should not be canceled");
    compare(root, &format!("{}.sh", request.name), &script)?;
    Ok(script)
}

/// Run the generated script locally in the same layout used by an LSF job.
async fn run_apptainer(request: &ExecuteTaskRequest<'_>, script: &str) -> Result<()> {
    fs::create_dir_all(request.work_dir()).await?;
    fs::write(request.backend_inputs[0].local_path().unwrap(), "input\n").await?;
    fs::write(request.command_path(), request.command).await?;
    fs::set_permissions(
        request.command_path(),
        std::fs::Permissions::from_mode(0o700),
    )
    .await?;
    File::create(request.stdout_path()).await?;
    File::create(request.stderr_path()).await?;

    let status = Command::new("bash").arg("-c").arg(script).status().await?;
    let stderr = fs::read_to_string(request.stderr_path()).await?;
    let runtime_log = fs::read_to_string(request.attempt_dir.join("apptainer.stderr")).await?;
    assert_eq!(status.code(), Some(7), "{runtime_log}\n{stderr}");
    assert_eq!(
        fs::read_to_string(request.stdout_path()).await?,
        "today's forecast\ntwo words\ninput\n"
    );
    assert_eq!(stderr, "task stderr\n");
    assert_eq!(
        fs::read_to_string(request.attempt_dir.join(APPTAINER_EXIT_CODE_FILE_NAME)).await?,
        "7\n"
    );
    Ok(())
}

#[tokio::test]
async fn submission_commands() -> Result<()> {
    // Keep shell quoting independent of spaces in the developer's TMPDIR.
    let dir = TempDir::new_in("/tmp")?;
    let root = dir.path();
    let runtime = ApptainerRuntime::new(root.join("cache")).await?;
    let context = EvalContext::new(Events::default(), Default::default()).await;
    let standard = ExecuteTaskRequest {
        context: &context,
        name: "standard",
        command: "true",
        inputs: &TaskInputs::default(),
        backend_inputs: &[],
        requirements: &Object::empty(),
        hints: &Object::empty(),
        env: &Default::default(),
        constraints: &TaskExecutionConstraints {
            sources: vec![ImageSource::SifFile(root.join("image.sif"))],
            cpu: 1.5,
            memory: 3 * ONE_GIBIBYTE as u64,
            gpu: Default::default(),
            fpga: Default::default(),
            disks: Default::default(),
        },
        base_dir: &EvaluationPath::from_local_path(root.into()),
        attempt_dir: &root.join("attempts/0"),
        temp_dir: &root.join("temp"),
        preemptions: 0,
    };
    let config = Config::builder()
        .with_file_source("tests/configs/lsf-apptainer.toml")
        .try_build()?
        .config;
    let backend = config.backend()?;
    check_commands(
        root,
        &runtime,
        backend.as_lsf_apptainer().unwrap(),
        &standard,
    )
    .await?;

    // A GPU queue takes precedence over both short-task and default queues.
    let config = toml_spanner::from_str(
        r#"
        default_lsf_queue.name = "normal"
        short_task_lsf_queue.name = "short"
        gpu_lsf_queue.name = "accelerated"
    "#,
    )?;
    let gpu = ExecuteTaskRequest {
        name: "gpu",
        requirements: &Object::new([("gpu".into(), true.into())].into()),
        hints: &Object::new(
            [
                ("gpu".into(), 2_i64.into()),
                ("short_task".into(), true.into()),
            ]
            .into(),
        ),
        ..standard
    };
    check_commands(root, &runtime, &config, &gpu).await?;

    let config = toml_spanner::from_str(
        r#"
        job_name_prefix = "test"
        bsub.args = ["-P", "project name"]
        bsub.conditional = [
            { condition = "cpu > 2", args = ["-W", "60"] },
            { condition = "cpu > 1", args = ["-W", "30"] },
            { condition = "true", args = ["-W", "10"] },
        ]
        apptainer.extra_args = ["--env", "LABEL=two words"]
    "#,
    )?;
    let custom = ExecuteTaskRequest {
        name: "custom",
        command: r#"#!/usr/bin/env bash
set -eu
echo "$MESSAGE"
echo "$LABEL"
cat "/mnt/task/inputs/0/forecast (1).txt"
echo "task stderr" >&2
exit 7
"#,
        backend_inputs: &[Input::new(
            ContentKind::File,
            EvaluationPath::from_local_path(root.join("forecast (1).txt")),
            Some(GuestPath::new("/mnt/task/inputs/0/forecast (1).txt")),
        )],
        env: &[("MESSAGE".into(), "today's forecast".into())].into(),
        ..standard
    };
    let script = check_commands(root, &runtime, &config, &custom).await?;
    if let Some(image) = env::var_os("SPROCKET_TEST_APPTAINER_SIF") {
        symlink(std::path::absolute(image)?, root.join("image.sif"))?;
        run_apptainer(&custom, &script).await?;
    }
    Ok(())
}
