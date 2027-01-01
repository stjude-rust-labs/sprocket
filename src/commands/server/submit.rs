//! Implementation of the `submit` subcommand.

use anyhow::Context;
use clap::Args as ClapArgs;
use clap::Parser;

use super::client::ServerConnectionArgs;
use super::client::send_json;
use crate::analysis::Source;
use crate::analysis::analyze_singular_source;
use crate::analysis::ensure_no_analysis_errors;
use crate::commands::CommandOutput;
use crate::commands::CommandResult;
use crate::commands::run::inputs_to_json;
use crate::commands::validate::validate_inputs;
use crate::config::Config;
use crate::server::SubmitRunRequest;
use crate::server::paths;
use crate::system::v1::fs::IndexPath;

/// CLI arguments for specifying the body of the [`SubmitRunRequest`].
#[derive(ClapArgs, Debug)]
pub struct SubmitRunRequestArgs {
    /// The WDL source file to submit.
    ///
    /// The source file may be specified by either a local file path, a URL, or
    /// a WDL module directory containing a `module.json`.
    #[clap(value_name = "SOURCE")]
    source: Source,

    /// The inputs for the task or workflow.
    ///
    /// An input can be a key-value pair (e.g., `task.name=value`), an input
    /// file prefixed with `@` (e.g., `@inputs.json`), or a bare value that
    /// is appended to the preceding key's array.
    inputs: Vec<String>,

    /// The name of the task or workflow to submit.
    ///
    /// This argument is required if submitting a task or workflow without
    /// any inputs.
    ///
    /// If `target` is not specified, all inputs (from both files and
    /// key-value pairs) are expected to be prefixed with the name of the
    /// workflow or task being submitted.
    ///
    /// If `target` is specified, it will be appended with a `.` delimiter
    /// and then prepended to all key-value pair inputs on the command line.
    /// Keys specified within files are unchanged by this argument.
    #[clap(short, long, value_name = "NAME")]
    target: Option<String>,

    /// The index path to index the run outputs under.
    ///
    /// If provided, the server symlinks the run outputs into the `index`
    /// directory of its output directory at this path. The path must be
    /// relative and cannot contain `.` or `..` components.
    #[clap(long, value_name = "INDEX_PATH")]
    index_on: Option<IndexPath>,

    /// Fail if `module-lock.json` is missing or out of date instead of
    /// regenerating it before submission.
    #[clap(long)]
    locked: bool,

    /// Disables the use of the cache for this run.
    #[clap(long)]
    no_cache: bool,
}

/// Arguments for the `submit` subcommand.
#[derive(Parser, Debug)]
#[command(author, version, about)]
pub struct Args {
    #[command(flatten)]
    client_args: ServerConnectionArgs,

    #[command(flatten)]
    run_request_args: SubmitRunRequestArgs,
}

/// Handles the `submit` subcommand.
///
/// Submits a workflow to a Sprocket server based on the Args / Config.
pub async fn submit(args: Args, config: Config, output: CommandOutput) -> CommandResult<()> {
    let report_mode = config.common.report_mode;
    let source = match args.run_request_args.source {
        Source::Directory(ref dir) => crate::analysis::resolve_module_entrypoint(dir)?,
        ref other => other.clone(),
    };

    // Bring a stale or missing module lockfile up to date before submitting so
    // the workflow runs against a consistent, reproducible tree, unless
    // `--locked` asked for the submission to fail instead.
    if let Some(dir) = source.local_start_dir() {
        let policy = if args.run_request_args.locked {
            crate::commands::module::auto_lock::LockfilePolicy::RequireCurrent
        } else {
            crate::commands::module::auto_lock::LockfilePolicy::Regenerate
        };
        crate::commands::module::auto_lock::ensure_lockfile_current(&config, &dir, policy).await?;
    }

    let document = analyze_singular_source(
        &source,
        config.common.wdl.fallback_version.into(),
        config.modules.clone(),
        config.common.wdl.feature_flags,
        config.common.ignore_filename(),
        report_mode,
        output.colorize(),
    )
    .await?;

    ensure_no_analysis_errors(&document, report_mode, output.colorize())?;

    let (target, inputs) = validate_inputs(
        &document,
        &args.run_request_args.inputs,
        args.run_request_args.target.clone(),
    )
    .await?;

    let target_json_inputs = serde_json::from_str(&inputs_to_json(&target, &inputs)?)
        .context("deserializing previously serialized inputs shouldn't fail")?;

    let url = format!(
        "{base}{path}",
        base = args.client_args.base_url(&config),
        path = paths::SUBMIT_RUN,
    );

    let source_str = match &source {
        Source::File(url) => url
            .to_file_path()
            .ok()
            .and_then(|p| p.to_str().map(String::from))
            .unwrap_or_else(|| url.to_string()),
        other => other.to_string(),
    };

    let request = SubmitRunRequest {
        source: source_str,
        inputs: target_json_inputs,
        target: args.run_request_args.target,
        index_on: args.run_request_args.index_on.map(|path| path.to_string()),
        no_call_cache: args.run_request_args.no_cache,
    };

    let submit_response: serde_json::Value = send_json(
        reqwest::Client::new().post(url).json(&request),
        "run submission",
    )
    .await?;

    output.payload(
        serde_json::to_string_pretty(&submit_response)
            .context("failed to pretty-print response")?,
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tempfile::NamedTempFile;
    use tempfile::TempDir;
    use tokio::net::TcpListener;

    use super::super::client::ServerConnectionArgs;
    use super::super::submit::Args;
    use super::super::submit::SubmitRunRequestArgs;
    use super::super::submit::submit;
    use crate::Config;
    use crate::analysis::Source;
    use crate::commands::CommandError;
    use crate::commands::CommandOutput;
    use crate::server::paths;
    use crate::server::run_with_listener;

    struct ServerTestFixture {
        server_task: tokio::task::JoinHandle<anyhow::Result<()>>,
        wdl_file: NamedTempFile,
        out_dir: TempDir,
        config: Config,
        base_url: String,
        port: u16,
    }

    async fn start_server() -> anyhow::Result<ServerTestFixture> {
        let mut config = Config::default();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let wdl_file = NamedTempFile::new()?;

        let prefix = wdl_file
            .path()
            .parent()
            .unwrap()
            .canonicalize()
            .expect("temp dir should be canonicalizable");

        config.server.allowed_file_paths.push(prefix);

        let out_dir = tempfile::tempdir()?;
        config.server.engine.output_dir = out_dir.path().into();

        let port = listener.local_addr()?.port();
        let server_config = config.clone();
        let server_task = tokio::task::spawn(async {
            run_with_listener(
                server_config,
                Default::default(),
                CommandOutput::new(false),
                listener,
            )
            .await?;
            anyhow::Result::<()>::Ok(())
        });

        let base_url = format!("http://127.0.0.1:{port}");

        Ok(ServerTestFixture {
            base_url,
            port,
            wdl_file,
            out_dir,
            config,
            server_task,
        })
    }

    const EXAMPLE_WDL_FILE: &str = r#"
version 1.4

task my_task {

input {
    String name
}

command <<<>>>
}"#;

    const INVALID_FILE: &str = r#"this is not valid wdl"#;

    #[tokio::test]
    #[cfg_attr(docker_tests_disabled, ignore = "Docker tests are disabled")]
    pub async fn can_submit_and_complete() -> anyhow::Result<()> {
        let ServerTestFixture {
            server_task,
            mut wdl_file,
            out_dir: _out_dir,
            config,
            base_url,
            port,
        } = start_server().await?;

        wdl_file.write_all(EXAMPLE_WDL_FILE.as_bytes())?;

        let client = reqwest::Client::new();

        submit(
            Args {
                client_args: ServerConnectionArgs {
                    host: Some("127.0.0.1".to_string()),
                    port: Some(port),
                },
                run_request_args: SubmitRunRequestArgs {
                    source: Source::File(
                        url::Url::from_file_path(wdl_file.path())
                            .expect("tempfile path should work"),
                    ),
                    inputs: Vec::from(["name=Brendon".to_string()]),
                    index_on: None,
                    target: Some("my_task".to_string()),
                    locked: false,
                    no_cache: false,
                },
            },
            config,
            CommandOutput::new(false),
        )
        .await
        .expect("should be able to submit file");

        if !cfg!(docker_tests_disabled) {
            let runs: serde_json::Value = client
                .get(format!("{base_url}{path}", path = paths::LIST_RUNS))
                .send()
                .await?
                .json()
                .await?;

            let uuid = runs["runs"][0]["uuid"]
                .as_str()
                .expect("should have at least one run");

            let poll_url = format!(
                "{base_url}{path}",
                path = paths::get_run(uuid.parse().expect("uuid should parse")),
            );
            let mut status = String::new();

            for _ in 0..600 {
                let run: serde_json::Value = client.get(&poll_url).send().await?.json().await?;
                status = run["status"]
                    .as_str()
                    .expect("run should have a status")
                    .to_string();

                if status != "queued" && status != "analyzing" && status != "running" {
                    break;
                }

                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }

            assert_eq!(status, "completed", "run should reach `completed`");
        }

        assert!(!server_task.is_finished());
        server_task.abort();
        let _ = server_task.await;

        Ok(())
    }

    #[tokio::test]
    pub async fn missing_input_fail() -> anyhow::Result<()> {
        let mut wdl_file = NamedTempFile::new()?;
        wdl_file.write_all(EXAMPLE_WDL_FILE.as_bytes())?;

        let submit_result = submit(
            Args {
                client_args: ServerConnectionArgs {
                    host: Some("127.0.0.1".to_string()),
                    port: Some(1234),
                },
                run_request_args: SubmitRunRequestArgs {
                    source: Source::File(
                        url::Url::from_file_path(wdl_file.path())
                            .expect("tempfile path should work"),
                    ),
                    inputs: Vec::new(),
                    index_on: None,
                    target: Some("my_task".to_string()),
                    locked: false,
                    no_cache: false,
                },
            },
            Config::default(),
            CommandOutput::new(false),
        )
        .await;

        let Err(CommandError::Single(err)) = submit_result else {
            anyhow::bail!("did not fail in expected way: {:?}", submit_result);
        };

        assert_eq!(
            err.to_string(),
            "missing required input `name` to task `my_task`".to_string()
        );

        Ok(())
    }

    #[tokio::test]
    pub async fn invalid_wdl_fails() -> anyhow::Result<()> {
        let mut wdl_file = NamedTempFile::new()?;
        wdl_file.write_all(INVALID_FILE.as_bytes())?;

        let submit_result = submit(
            Args {
                client_args: ServerConnectionArgs {
                    host: Some("127.0.0.1".to_string()),
                    port: Some(1234),
                },
                run_request_args: SubmitRunRequestArgs {
                    source: Source::File(
                        url::Url::from_file_path(wdl_file.path())
                            .expect("tempfile path should work"),
                    ),
                    inputs: Vec::new(),
                    index_on: None,
                    target: Some("my_task".to_string()),
                    locked: false,
                    no_cache: false,
                },
            },
            Config::default(),
            CommandOutput::new(false),
        )
        .await;

        let Err(CommandError::Single(err)) = submit_result else {
            anyhow::bail!("did not fail in expected way: {:?}", submit_result);
        };

        assert_eq!(
            err.to_string(),
            "source contains analysis errors".to_string()
        );

        Ok(())
    }
}
