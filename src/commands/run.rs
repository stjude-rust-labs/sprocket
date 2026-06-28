//! Implementation of the `run` subcommand.

use std::collections::HashMap;
use std::collections::HashSet;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::fs::File;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use chrono::Utc;
use clap::Parser;
use clap::ValueEnum;
use colored::Colorize as _;
use crankshaft::events::Event as CrankshaftEvent;
use futures::FutureExt as _;
use indexmap::IndexMap;
use indexmap::IndexSet;
use indicatif::ProgressStyle;
use serde_json::Value as JsonValue;
use tokio::select;
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;
use tracing::Level;
use tracing::error;
use tracing::span;
use tracing::warn;
use tracing_indicatif::span_ext::IndicatifSpanExt as _;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::layer;
use url::Url;
use wdl::analysis::Document;
use wdl::ast::AstNode as _;
use wdl::ast::Severity;
use wdl::diagnostics::emit_diagnostics;
use wdl::diagnostics::emit_diagnostics_with_backtrace;
use wdl::engine::CLEANUP_TASK_NAME_PREFIX;
use wdl::engine::CancellationContext;
use wdl::engine::CancellationContextState;
use wdl::engine::Config as EngineConfig;
use wdl::engine::Engine;
use wdl::engine::EngineEvent;
use wdl::engine::EvaluationError;
use wdl::engine::EvaluationPath;
use wdl::engine::Events;
use wdl::engine::ImageOverrideResolutionFailureMode;
use wdl::engine::Inputs;
use wdl::engine::TaskInputs;
use wdl::engine::WorkflowInputs;
use wdl::engine::config::CallCachingMode;
use wdl::engine::config::RetryConfig;
use wdl::engine::config::SecretString;

use crate::Config;
use crate::FileReloadHandle;
use crate::FilterReloadHandle;
use crate::analysis::Analysis;
use crate::analysis::Source;
use crate::commands::CommandError;
use crate::commands::CommandOutput;
use crate::commands::CommandResult;
use crate::commands::lock::LOCK_FILE;
use crate::commands::uses_docker_backend;
use crate::commands::warn_docker_termination;
use crate::for_each_line;
use crate::inputs::Invocation;
use crate::lock::file::LockFile;
use crate::log_output;
use crate::system::v1::db::Database;
use crate::system::v1::db::RunBackend;
use crate::system::v1::db::SprocketCommand;
use crate::system::v1::db::retry_on_lock;
use crate::system::v1::exec::HeartbeatGuard;
use crate::system::v1::exec::RunContext;
use crate::system::v1::exec::Target;
use crate::system::v1::exec::create_run_directory;
use crate::system::v1::exec::create_run_record;
use crate::system::v1::exec::create_session;
use crate::system::v1::exec::execute_target;
use crate::system::v1::exec::open_database;
use crate::system::v1::exec::select_target;
use crate::system::v1::exec::spawn_heartbeat;
use crate::system::v1::fs::FileSystemLock;
use crate::system::v1::fs::IndexPath;
use crate::system::v1::fs::OutputDirectory;
use crate::system::v1::fs::RunDirectory;

mod help;

/// The delay in showing the progress bar.
///
/// This is to prevent the progress bar from flashing on the screen for
/// very short analyses.
const PROGRESS_BAR_DELAY_BEFORE_RENDER: Duration = Duration::from_secs(2);

/// The name for the "latest" symlink.
#[cfg(not(target_os = "windows"))]
const LATEST: &str = "_latest";

/// The log file in the output directory for writing `sprocket` output to
const LOG_FILE_NAME: &str = "output.log";

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum LockTarget {
    /// Fail if a container image is missing from the `sprocket.lock`.
    Images,
    /// Fail if `module-lock.json` is missing or out of date instead of
    /// regenerating it before evaluation.
    Modules,
}

/// Arguments to the `run` subcommand.
#[derive(Parser, Debug)]
#[clap(disable_version_flag = true, disable_help_flag = true)]
pub struct Args {
    /// The WDL source file to run.
    ///
    /// The source file may be specified by either a local file path, a URL, or
    /// a WDL module directory containing a `module.json`.
    #[clap(value_name = "SOURCE", required_unless_present = "help")]
    pub source: Option<Source>,

    /// The inputs for the task or workflow.
    ///
    /// An input can be a key-value pair (e.g., `task.name=value`), an input
    /// file prefixed with `@` (e.g., `@inputs.json`), or a bare value that
    /// is appended to the preceding key's array.
    pub inputs: Vec<String>,

    /// The name of the task or workflow to run.
    ///
    /// When no inputs are provided and `target` is not specified, the
    /// target is inferred from the document: a workflow is selected if exactly
    /// one exists, otherwise a single task is selected. If the target remains
    /// ambiguous (for example, the document has multiple workflows), an error
    /// is returned.
    ///
    /// If `target` is not specified but inputs are provided, all input
    /// keys (from both files and key-value pairs) are expected to be
    /// prefixed with the name of the workflow or task being run.
    ///
    /// If `target` is specified, it is prepended (with a `.` delimiter)
    /// to any input key that does not already carry the target prefix.
    /// This applies to both file inputs and key-value pairs on the
    /// command line.
    #[clap(short, long, value_name = "NAME")]
    pub target: Option<String>,

    /// The output directory; defaults to `./out`.
    ///
    /// Individual runs are stored at `<output_dir>/runs/<target>/<timestamp>/`.
    /// On Unix systems, the latest run is symlinked at
    /// `<output_dir>/runs/<target>/_latest`.
    #[clap(short, long, value_name = "OUTPUT_DIR")]
    pub output_dir: Option<PathBuf>,

    /// Force the execution to use existing lockfiles.
    #[clap(long, num_args = 0.., require_equals = true, value_delimiter = ',', default_missing_value = "images,modules", value_name = "LOCK_TARGETS")]
    pub locked: Option<Vec<LockTarget>>,

    /// Run without locking container images to digests.
    #[clap(long, conflicts_with = "locked")]
    pub unlocked: bool,

    /// The index path to index the run outputs under.
    ///
    /// If provided, the run's output files and directories are symlinked into
    /// `<output_dir>/index/<index_path>/`, along with a symlink to the run's
    /// `outputs.json` file. The path must be relative and cannot contain `.` or
    /// `..` components.
    ///
    /// The path is used verbatim, so group results by a value of your own
    /// choosing by interpolating it in the shell (e.g. `--index-on
    /// "project/$name"`).
    #[clap(long, value_name = "INDEX_PATH")]
    pub index_on: Option<IndexPath>,

    /// The Azure Storage account name to use.
    #[clap(long, env, value_name = "NAME", requires = "azure_access_key")]
    pub azure_account_name: Option<String>,

    /// The Azure Storage access key to use.
    #[clap(
        long,
        env,
        hide_env_values(true),
        value_name = "KEY",
        requires = "azure_account_name"
    )]
    pub azure_access_key: Option<SecretString>,

    /// The AWS Access Key ID to use; overrides configuration.
    #[clap(long, env, value_name = "ID", requires = "aws_secret_access_key")]
    pub aws_access_key_id: Option<String>,

    /// The AWS Secret Access Key to use; overrides configuration.
    #[clap(
        long,
        env,
        hide_env_values(true),
        value_name = "KEY",
        requires = "aws_access_key_id"
    )]
    pub aws_secret_access_key: Option<SecretString>,

    /// The default AWS region; overrides configuration.
    #[clap(long, env, value_name = "REGION")]
    pub aws_default_region: Option<String>,

    /// The AWS endpoint URL; overrides configuration.
    #[clap(long, value_name = "URL")]
    pub aws_endpoint_url: Option<Url>,

    /// The Google Cloud Storage HMAC access key to use; overrides
    /// configuration.
    #[clap(long, env, value_name = "KEY", requires = "google_hmac_secret")]
    pub google_hmac_access_key: Option<String>,

    /// The Google Cloud Storage HMAC secret to use; overrides configuration.
    #[clap(
        long,
        env,
        hide_env_values(true),
        value_name = "SECRET",
        requires = "google_hmac_access_key"
    )]
    pub google_hmac_secret: Option<SecretString>,

    /// Disables the use of the call cache for this run.
    #[clap(long)]
    pub no_call_cache: bool,

    /// Disable retries for all task evaluations for this run.
    #[clap(long)]
    pub disable_retries: bool,

    /// Show task stderr during execution.
    ///
    /// Note that not all execution backends support this option.
    // An explicit `display_order` is set on this and the following argument so
    // that they sort deterministically in `--help`. Without it, these two
    // trailing arguments are auto-assigned the same clap display order as the
    // globally propagated `--verbose`/`--quiet` flags, and the resulting tie is
    // broken by argument insertion order, which is sensitive to build details
    // and therefore not stable across configurations. Placing them past the
    // propagated global arguments removes the tie. The rationale lives in a
    // non-doc comment so it does not leak into the user-facing help text.
    #[clap(long, display_order = 100)]
    pub show_task_stderr: bool,

    /// Optional suffix to append to the run directory name.
    // See `show_task_stderr` for why an explicit `display_order` is set.
    #[clap(long, value_name = "SUFFIX", display_order = 101)]
    pub suffix: Option<String>,

    /// Emit a Workflow Run RO-Crate (`ro-crate-metadata.json`) into the run
    /// directory on success.
    #[clap(long)]
    pub ro_crate: bool,

    /// Fail the command if requested RO-Crate emission fails.
    #[clap(long, requires = "ro_crate")]
    pub ro_crate_strict: bool,

    /// Skip SHA-256 digests for files in the RO-Crate (faster on large
    /// outputs).
    #[clap(long, requires = "ro_crate")]
    pub no_ro_crate_checksums: bool,

    /// Do not localize input/output data values into stable crate-relative
    /// paths.
    #[clap(long, requires = "ro_crate")]
    pub no_ro_crate_localize: bool,

    /// Print help information.
    // See `show_task_stderr` for why an explicit `display_order` is set.
    #[arg(
        short = 'h',
        long = "help",
        action = clap::ArgAction::SetTrue,
        help = "Print help",
        long_help = "Print help (see a summary with '-h')",
        display_order = 102
    )]
    pub help: bool,
}

impl Args {
    /// Applies the CLI arguments to the given engine configuration.
    fn apply_engine_config(&self, config: &mut EngineConfig) {
        // Apply the Azure auth to the engine config
        if self.azure_account_name.is_some() || self.azure_access_key.is_some() {
            let auth = config.storage.azure.auth.get_or_insert_default();
            if let Some(key) = &self.azure_account_name {
                auth.account_name = key.clone();
            }

            if let Some(access_key) = &self.azure_access_key {
                auth.access_key = access_key.clone();
            }
        }

        // Apply the AWS default region to the engine config
        if let Some(region) = &self.aws_default_region {
            config.storage.s3.region = Some(region.clone());
        }

        // Apply the S3 endpoint URL to the engine config
        if let Some(endpoint) = &self.aws_endpoint_url {
            config.storage.s3.endpoint = Some(endpoint.clone());
        }

        // Apply the AWS auth to the engine config
        if self.aws_access_key_id.is_some() || self.aws_secret_access_key.is_some() {
            let auth = config.storage.s3.auth.get_or_insert_default();
            if let Some(key) = &self.aws_access_key_id {
                auth.access_key_id = key.clone();
            }

            if let Some(secret) = &self.aws_secret_access_key {
                auth.secret_access_key = secret.clone();
            }
        }

        // Apply the Google auth to the engine config
        if self.google_hmac_access_key.is_some() || self.google_hmac_secret.is_some() {
            let auth = config.storage.google.auth.get_or_insert_default();
            if let Some(key) = &self.google_hmac_access_key {
                auth.access_key = key.clone();
            }

            if let Some(secret) = &self.google_hmac_secret {
                auth.secret = secret.clone();
            }
        }

        // Disable the call cache if requested
        if self.no_call_cache {
            config.task.cache = CallCachingMode::Off;
        }
    }
}

/// Helper for displaying task names.
struct Tasks<'a>(&'a IndexSet<Arc<String>>);

impl std::fmt::Display for Tasks<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        /// The maximum number of executing task names to display at a time
        const MAX_TASKS: usize = 10;

        let mut first = true;
        for (i, name) in self.0.iter().enumerate() {
            if i == MAX_TASKS {
                write!(f, "...")?;
                break;
            }

            if first {
                first = false;
            } else {
                write!(f, ", ")?;
            }

            write!(f, "{name}", name = name.magenta().bold())?;
        }

        Ok(())
    }
}

/// Represents information about a Crankshaft task.
struct Task {
    /// The name of the task.
    name: Arc<String>,
    /// The per-task cancellation token.
    ///
    /// This is used to cancel Crankshaft tasks that haven't yet executed.
    token: CancellationToken,
    /// Buffer for the task's stderr output.
    stderr_buffer: Vec<u8>,
}

impl Task {
    fn new(name: Arc<String>, token: CancellationToken) -> Self {
        Self {
            name,
            token,
            stderr_buffer: Vec::new(),
        }
    }
}

/// The phase of a task that has begun evaluation but has not yet been
/// submitted to an execution backend.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Preparation {
    /// The engine is evaluating the task's sections.
    Initializing,
    /// The task is transferring its inputs.
    Localizing,
}

struct ImagePullState {
    /// The displayed currently being pulled.
    displayed_image: Option<(String, tracing::Span)>,
    /// Images actively being pulled.
    pulling_images: IndexMap<String, usize>,
    /// The collapsed footer span for multi-image pulls.
    collapsed_images_span: tracing::Span,
}

/// Represents state for reporting evaluation progress.
struct State {
    /// The progress bar span.
    progress_bar: tracing::Span,
    /// The style of sub-tasks under the main runner status.
    sub_task_style: ProgressStyle,
    /// The map of task identifiers to names.
    tasks: HashMap<u64, Task>,
    /// The set of currently executing tasks.
    executing: IndexSet<Arc<String>>,
    /// The state of container image pulls.
    images: ImagePullState,
    /// The number of failed tasks.
    failed: usize,
    /// The number of completed tasks.
    completed: usize,
    /// The number of canceled tasks.
    canceled: usize,
    /// The tasks that have begun evaluation but have not yet been submitted to
    /// an execution backend, along with the phase each is in.
    preparing: IndexMap<Arc<String>, Preparation>,
    /// The names of tasks that have left preparation.
    ///
    /// Engine and Crankshaft events arrive on independent channels with no
    /// ordering between them, so a task's submission may be observed before
    /// the engine events that precede it. Remembering what has already left
    /// preparation keeps a late event from resurrecting it.
    departed: HashSet<Arc<String>>,
    /// The number of parked tasks.
    parked: usize,
    /// The number of task results reused from the cache.
    cached: usize,
}

impl State {
    fn new(progress_bar: tracing::Span, colorize: bool) -> Self {
        let sub_task_style_template = if colorize {
            "{span_child_prefix}[{elapsed_precise:.cyan/blue}] {msg}"
        } else {
            "{span_child_prefix}[{elapsed_precise}] {msg}"
        };
        let sub_task_style = ProgressStyle::with_template(sub_task_style_template).unwrap();

        Self {
            progress_bar,
            sub_task_style,
            tasks: Default::default(),
            executing: Default::default(),
            images: ImagePullState {
                displayed_image: None,
                pulling_images: IndexMap::new(),
                collapsed_images_span: tracing::Span::none(),
            },
            failed: 0,
            preparing: IndexMap::new(),
            departed: HashSet::new(),
            canceled: 0,
            parked: 0,
            cached: 0,
            completed: 0,
        }
    }

    /// Records that a task has entered the given preparation phase.
    ///
    /// Phases only ever advance: a task that has already left preparation is
    /// not re-entered, and a task already localizing is not moved back to
    /// initializing.
    fn enter_preparation(&mut self, name: String, phase: Preparation) {
        let name = Arc::new(name);
        if self.departed.contains(&name) {
            return;
        }

        match self.preparing.entry(name) {
            indexmap::map::Entry::Occupied(mut e) => {
                if phase == Preparation::Localizing {
                    e.insert(phase);
                }
            }
            indexmap::map::Entry::Vacant(e) => {
                e.insert(phase);
            }
        }
    }

    /// Records that a task has left preparation, either by being submitted to
    /// a backend or by having its result served from the call cache.
    fn depart(&mut self, name: &Arc<String>) {
        self.preparing.shift_remove(name);
        self.departed.insert(name.clone());
    }

    /// The number of images that are being pulled, but not displayed.
    fn collapsed_image_count(&self) -> usize {
        let displayed = self
            .images
            .displayed_image
            .as_ref()
            .map(|(name, _)| name.as_str());

        self.images
            .pulling_images
            .keys()
            .filter(|name| Some(name.as_str()) != displayed)
            .count()
    }

    /// Set a new image to be displayed.
    fn display_image_pull(&mut self, name: String) {
        let span = span!(parent: self.progress_bar.clone(), Level::WARN, "pull image");
        span.pb_set_style(&self.sub_task_style);
        span.pb_set_message(&format!("pulling image `{}`", name.green()));
        span.pb_start();

        self.images.displayed_image.replace((name, span));
    }

    /// Update the collapsed image progress bar.
    fn update_collapsed_image_pull_status(&mut self) {
        static PENDING_FOOTER_STYLE: LazyLock<ProgressStyle> =
            LazyLock::new(|| ProgressStyle::with_template("    ...and {msg} more").unwrap());

        let collapsed = self.collapsed_image_count();
        if collapsed == 0 {
            self.images.collapsed_images_span = tracing::Span::none();
            return;
        }

        if self.images.collapsed_images_span.is_none() {
            self.images.collapsed_images_span =
                span!(parent: self.progress_bar.clone(), Level::WARN, "pulling images");
            self.images
                .collapsed_images_span
                .pb_set_style(&PENDING_FOOTER_STYLE);
            self.images.collapsed_images_span.pb_start();
        }

        self.images
            .collapsed_images_span
            .pb_set_message(&collapsed.to_string());
    }

    /// Add an image to the pull progress bar.
    fn start_image_pull(&mut self, name: String) {
        let no_images = self.images.pulling_images.is_empty();

        self.images
            .pulling_images
            .entry(name.clone())
            .and_modify(|count| *count += 1)
            .or_insert(1);

        if no_images {
            self.display_image_pull(name);
        }

        self.update_collapsed_image_pull_status();
    }

    /// Remove an image from the pull progress bar.
    fn end_image_pull(&mut self, name: String) {
        let Some(count) = self.images.pulling_images.get_mut(&name) else {
            return;
        };

        *count = count.saturating_sub(1);
        if *count > 0 {
            return;
        }

        self.images.pulling_images.shift_remove(&name);

        if self
            .images
            .displayed_image
            .as_ref()
            .is_some_and(|(current, _)| current == &name)
        {
            self.images.displayed_image.take();

            // Promote the next image to be displayed
            if let Some(next) = self.images.pulling_images.keys().next().cloned() {
                self.display_image_pull(next);
            }
        }

        self.update_collapsed_image_pull_status();
    }
}

/// Displays evaluation progress.
async fn progress(
    progress_bar: tracing::Span,
    show_stderr: bool,
    colorize: bool,
    target: Arc<Target>,
    mut crankshaft: Receiver<CrankshaftEvent>,
    mut engine: Receiver<EngineEvent>,
    token: CancellationToken,
) {
    /// Helper for formatting the progress bar
    fn message(state: &mut State) -> String {
        fn append(message: &mut String, count: usize, kind: impl std::fmt::Display) {
            if count == 0 {
                return;
            }

            let comma = if message.is_empty() {
                message.push_str(" -");
                false
            } else {
                true
            };

            let _ = write!(
                message,
                "{comma} {count} {kind} task{s}",
                comma = if comma { "," } else { "" },
                s = if count == 1 { "" } else { "s" }
            );
        }

        let mut message = String::new();
        append(&mut message, state.completed, "completed".green());
        append(&mut message, state.cached, "cached".green());
        append(&mut message, state.failed, "failed".red());
        append(&mut message, state.canceled, "canceled".red());
        append(
            &mut message,
            (state.tasks.len() - state.executing.len()) + state.parked,
            "waiting".yellow(),
        );
        let localizing = state
            .preparing
            .values()
            .filter(|p| **p == Preparation::Localizing)
            .count();
        append(
            &mut message,
            state.preparing.len() - localizing,
            "preparing".yellow(),
        );
        append(&mut message, localizing, "localizing".yellow());
        append(&mut message, state.executing.len(), "executing".cyan());

        if !state.executing.is_empty() {
            let _ = write!(&mut message, ": {tasks}", tasks = Tasks(&state.executing));
        }

        message
    }

    let run_kind = match &*target {
        Target::Task(_) => "task",
        Target::Workflow(_) => "workflow",
    };

    let template = if colorize {
        format!(
            "[{{elapsed_precise:.cyan/blue}}] {{spinner:.cyan/blue}} {running} {run_kind} \
             {target}{{msg}}",
            running = "running".cyan(),
            target = target.name().magenta().bold()
        )
    } else {
        format!(
            "[{{elapsed_precise}}] {{spinner}} running {run_kind} {target}{{msg}}",
            target = target.name()
        )
    };

    progress_bar.pb_set_style(&ProgressStyle::with_template(&template).unwrap());

    let mut state = State::new(progress_bar.clone(), colorize);
    let mut lagged = false;
    let mut tasks_canceled = false;

    progress_bar.pb_set_message(&message(&mut state));
    progress_bar.pb_start();

    loop {
        tokio::select! {
            _ = token.cancelled(), if !tasks_canceled => {
                // Upon the initial cancellation, immediately cancel any Crankshaft task that is not executing.
                for task in state.tasks.values().filter(|t| !state.executing.contains(&t.name)) {
                    task.token.cancel();
                }

                tasks_canceled = true;
            }
            r = crankshaft.recv() => match r {
                Ok(event) if !lagged => {
                    let removed = match event {
                        CrankshaftEvent::ImagePullStarted { name, .. } => {
                            state.start_image_pull(name);
                            None
                        }
                        CrankshaftEvent::ImagePullFailed { name, .. } | CrankshaftEvent::ImagePullFinished { name, .. } => {
                            state.end_image_pull(name);
                            None
                        }
                        CrankshaftEvent::TaskCreated { id, name, token: task_token, .. } => {
                            // Work a backend runs on its own behalf is not a task of
                            // the workflow, so it is left out of the counts entirely.
                            // Dropping its id is enough: every other event is
                            // resolved through `state.tasks`.
                            if name.starts_with(CLEANUP_TASK_NAME_PREFIX) {
                                continue;
                            }

                            // If there has already been an initial cancellation, immediately signal the new task to cancel
                            if token.is_cancelled() {
                                task_token.cancel();
                            }

                            let name: Arc<String> = Arc::new(name);
                            state.depart(&name);
                            state.tasks.insert(id, Task::new(name, task_token));
                            None
                        }
                        CrankshaftEvent::TaskStarted { id } => {
                            if let Some(task) = state.tasks.get(&id) {
                                state.executing.insert(task.name.clone());
                            }

                            None
                        }
                        CrankshaftEvent::TaskCompleted { id, .. } => {
                            if !state.tasks.contains_key(&id) {
                                continue;
                            }

                            state.completed += 1;
                            Some(id)
                        }
                        CrankshaftEvent::TaskFailed { id, .. } | CrankshaftEvent::TaskPreempted { id } => {
                            if !state.tasks.contains_key(&id) {
                                continue;
                            }

                            state.failed += 1;
                            Some(id)
                        }
                        CrankshaftEvent::TaskCanceled { id } => {
                            if !state.tasks.contains_key(&id) {
                                continue;
                            }

                            state.canceled += 1;
                            Some(id)
                        }
                        CrankshaftEvent::TaskResourceUsage { .. } => {
                            // Utilization is recorded by the metrics
                            // collector, not displayed in the progress bar.
                            continue;
                        }
                        CrankshaftEvent::TaskStderr { id, message } if show_stderr => {
                            let Some(task) = state.tasks.get_mut(&id) else {
                                continue;
                            };

                            for_each_line(&message, &mut task.stderr_buffer, |line| {
                                log_output!(tracing::Level::DEBUG, "task-stderr", task.name, line);
                            });

                            continue
                        }
                        CrankshaftEvent::TaskContainerCreated { .. }
                        | CrankshaftEvent::TaskContainerExited { .. }
                        | CrankshaftEvent::TaskStdout { .. }
                        | CrankshaftEvent::TaskStderr { .. } => continue,
                    };

                    if let Some(id) = removed && let Some(mut task) = state.tasks.remove(&id) {
                        if !task.stderr_buffer.is_empty() {
                            log_output!(
                                tracing::Level::DEBUG,
                                "task-stderr",
                                task.name,
                                &String::from_utf8_lossy(&task.stderr_buffer)
                            );
                            task.stderr_buffer.clear();
                        }
                        state.executing.swap_remove(&task.name);
                    }

                    progress_bar.pb_set_message(&message(&mut state));
                }
                Ok(_) => continue,
                Err(RecvError::Closed) => break,
                Err(RecvError::Lagged(_)) => {
                    lagged = true;
                    progress_bar.pb_set_message(" - progress is unavailable due to missed events");
                }
            },
            r = engine.recv() => match r {
                Ok(event) if !lagged => {
                    match event {
                        EngineEvent::TaskInitializing { name, .. } => {
                            state.enter_preparation(name, Preparation::Initializing);
                        }
                        EngineEvent::TaskLocalizing { name } => {
                            state.enter_preparation(name, Preparation::Localizing);
                        }
                        EngineEvent::TaskExecuting { .. } => {
                            // Submission to the backend is reported by the
                            // Crankshaft `TaskCreated` event; the constraints
                            // this event carries are not displayed here.
                        }
                        EngineEvent::TaskRetrying { prior_name, .. } => {
                            // The failed attempt is finished; the retry is
                            // announced separately and re-enters preparation.
                            state.depart(&Arc::new(prior_name));
                        }
                        EngineEvent::TaskDiskUsage { .. } => {
                            // Disk usage is recorded by the metrics
                            // collector, not displayed in the progress bar.
                        }
                        EngineEvent::ReusedCachedExecutionResult { name, .. } => {
                            state.depart(&Arc::new(name));
                            state.cached += 1;
                        }
                        EngineEvent::TaskParked => {
                            state.parked += 1;
                        }
                        EngineEvent::TaskUnparked { canceled } => {
                            state.parked = state.parked.saturating_sub(1);

                            if canceled {
                                state.canceled += 1;
                            }
                        }
                        _ => {}
                    };

                    progress_bar.pb_set_message(&message(&mut state));
                }
                Ok(_) => continue,
                Err(RecvError::Closed) => break,
                Err(RecvError::Lagged(_)) => {
                    lagged = true;
                    progress_bar.pb_set_message(" - progress is unavailable due to missed events");
                }
            }
        }
    }
}

/// Determines the timestamped execution directory and performs any necessary
/// staging prior to execution.
///
/// Staging includes writing a `.sprocketignore` file with contents `*` in the
/// `root` if an existing ignorefile is not found.
///
/// Notably, this function does not actually create the execution directory at
/// the returned path, as that is handled by execution itself.
///
/// If running on a Unix system, a symlink to the returned path will be created
/// at `<root>/<target>/_latest`.
pub fn setup_run_dir(root: &Path, target: &str) -> Result<PathBuf> {
    // Create the target root directory
    let target_root = root.join(target);
    fs::create_dir_all(&target_root).with_context(|| {
        format!(
            "failed to create target directory `{path}`",
            path = target_root.display()
        )
    })?;

    // Create an ignore file at the root if one doesn't exist
    let ignore_path = root.join(crate::IGNORE_FILENAME);
    if !ignore_path.exists() {
        fs::write(&ignore_path, "*").with_context(|| {
            format!(
                "failed to write ignorefile `{path}`",
                path = ignore_path.display()
            )
        })?;
    }

    // Format an output directory path
    let timestamp = chrono::Utc::now().format("%F_%H%M%S%f").to_string();
    let output = target_root.join(&timestamp);
    if output.exists() {
        bail!(
            "timestamped execution directory `{dir}` existed before execution began",
            dir = output.display()
        );
    }

    // Replace the latest symlink to the new output path
    #[cfg(not(target_os = "windows"))]
    {
        let latest = target_root.join(LATEST);
        let _ = fs::remove_file(&latest);
        if let Err(e) = std::os::unix::fs::symlink(&timestamp, &latest) {
            tracing::warn!("failed to create latest run symlink: {e}")
        }
    }

    Ok(output)
}

/// Serializes engine inputs to JSON with the target name prefix on each key.
pub fn inputs_to_json(target: &str, inputs: &Inputs) -> Result<String> {
    let serialized = serde_json::to_value(inputs)?;

    let mut map = serde_json::Map::new();
    if let JsonValue::Object(obj) = serialized {
        for (key, value) in obj {
            map.insert(format!("{target}.{key}"), value);
        }
    }

    Ok(serde_json::to_string(&map)?)
}

/// The main function for the `run` subcommand.
pub async fn run(
    mut args: Args,
    mut config: Config,
    output: CommandOutput,
    handle: FileReloadHandle,
    filter_handle: FilterReloadHandle,
) -> CommandResult<()> {
    if args.help {
        return help::display_help(&args, &config, output).await;
    }

    let source = match args.source.as_ref() {
        Some(Source::Directory(dir)) => crate::analysis::resolve_module_entrypoint(dir)?,
        Some(other) => other.clone(),
        // The source is required by Clap unless `--help` is given, which is
        // handled above.
        None => unreachable!("the source is required unless `--help` is given"),
    };
    assert!(source.is_singular());

    if args.show_task_stderr {
        filter_handle
            .modify(|filter| {
                let current_directives = filter.to_string();
                *filter = EnvFilter::builder()
                    .parse_lossy(format!("{},task-stderr=debug", current_directives));
            })
            .context("failed to modify tracing filter")?;
    }

    let report_mode = config.common.report_mode;

    let lock_file = if args.unlocked {
        LockFile::default()
    } else {
        let file = LockFile::locate(&source, report_mode, output)?;
        if args
            .locked
            .as_ref()
            .is_some_and(|targets| targets.contains(&LockTarget::Images))
            && file.is_none()
        {
            return Err(anyhow!("--locked cannot be used without a `{LOCK_FILE}` present").into());
        }

        file.unwrap_or_default()
    };

    if let Some(output_dir) = &args.output_dir {
        config.run.engine.output_dir.clone_from(output_dir);
    }

    // Respect the AWS SDK environment variables for endpoint
    // Order of precedence is: CLI option, AWS_ENDPOINT_URL_S3, AWS_ENDPOINT_URL
    args.aws_endpoint_url = args.aws_endpoint_url.take().or(
        if !env::var("AWS_IGNORE_CONFIGURED_ENDPOINT_URLS")
            .map(|v| v == "true")
            .unwrap_or(false)
        {
            env::var("AWS_ENDPOINT_URL_S3")
                .ok()
                .or_else(|| env::var("AWS_ENDPOINT_URL").ok())
                .map(|s| {
                    s.parse()
                        .with_context(|| format!("invalid endpoint URL `{s}`"))
                })
                .transpose()?
        } else {
            None
        },
    );

    args.apply_engine_config(&mut config.run.engine);

    // Bring a stale or missing module lockfile up to date before executing so
    // the run proceeds against a consistent, reproducible tree, unless
    // `--locked` asked for the run to fail instead.
    if let Some(dir) = source.local_start_dir() {
        let policy = if args
            .locked
            .as_ref()
            .is_some_and(|targets| targets.contains(&LockTarget::Modules))
        {
            crate::commands::module::auto_lock::LockfilePolicy::RequireCurrent
        } else {
            crate::commands::module::auto_lock::LockfilePolicy::Regenerate
        };
        crate::commands::module::auto_lock::ensure_lockfile_current(&config, &dir, policy)
            .await
            .map_err(CommandError::from)?;
    }

    let progress_bar = tracing::span!(Level::WARN, "progress");
    let start = std::time::Instant::now();

    let results = Analysis::default()
        .add_source(source.clone())
        .fallback_version(config.common.wdl.fallback_version.into())
        .init({
            let progress_bar = progress_bar.clone();

            let template = if output.colorize() {
                "[{elapsed_precise:.cyan/blue}] {bar:40.cyan/blue} {msg} {pos}/{len}"
            } else {
                "[{elapsed_precise}] {bar:40} {msg} {pos}/{len}"
            };

            let style = ProgressStyle::with_template(template).unwrap();
            Box::new(move || {
                progress_bar.pb_set_style(&style);
            })
        })
        .progress(move |kind, completed, total| {
            let progress_bar = progress_bar.clone();
            async move {
                if start.elapsed() < PROGRESS_BAR_DELAY_BEFORE_RENDER {
                    return;
                }

                if completed == 0 {
                    progress_bar.pb_start();
                    progress_bar.pb_set_length(total.try_into().unwrap());
                    progress_bar.pb_set_message(&format!("{kind}"));
                }

                progress_bar.pb_set_position(completed.try_into().unwrap());
            }
            .boxed()
        })
        .modules_config(config.modules.clone())
        .feature_flags(config.common.wdl.feature_flags)
        .ignore_filename(config.common.ignore_filename())
        .run(report_mode, output.colorize())
        .await
        .map_err(CommandError::from)?;

    // Emit all diagnostics for all analyzed documents, but only track `Error`s
    let mut errors = 0;
    for result in results.as_slice() {
        let mut diagnostics = result.document().diagnostics().peekable();
        if diagnostics.peek().is_some() {
            let path = result.document().path().to_string();
            let source = result.document().root().text().to_string();

            errors += diagnostics
                .filter(|d| d.severity() == Severity::Error)
                .count();

            emit_diagnostics(
                &path,
                &source,
                result.document().diagnostics(),
                report_mode,
                output.colorize(),
            )
            .context("failed to emit diagnostics")?;
        }
    }

    if errors > 0 {
        return Err(anyhow!(
            "aborting due to previous {errors} error{s}",
            s = if errors == 1 { "" } else { "s" }
        )
        .into());
    }

    // NOTE: earlier we asserted `source.is_singular()` so the below filter will
    // only return one Document.
    //
    // SAFETY: input source was added to the analysis so must be in the results.
    let document = results.filter(&[&source]).next().unwrap().document();
    let (target, inputs) = resolve_inputs(&args, document).await?;

    // Held for the rest of this function: dropping it stops the heartbeat and
    // would make this run look abandoned while it is still executing.
    let (ctx, run_dir, db, _heartbeat) =
        setup_run_context(handle, &args, &config, &source, &target, &inputs).await?;

    if args.disable_retries {
        config.run.engine.task.retries = RetryConfig::Disabled;
    }

    let uses_docker = uses_docker_backend(&config.run.engine);
    let cancellation = CancellationContext::new(config.run.engine.failure_mode);
    // Capture the backend before the engine configuration is moved into
    // execution; used for the run's metrics summary.
    let backend = config
        .run
        .engine
        .backend()
        .ok()
        .map(|b| RunBackend::new(&config.run.engine.backend, &b));

    let engine = Engine::new(config.run.engine)
        .await
        .context("failed to create WDL evaluation engine")?;

    let events_capacity = config
        .run
        .events_capacity
        .try_into()
        .context("invalid events capacity")?;

    // Determined here as the engine configuration is moved into evaluation
    // below.
    let events = Events::default()
        .with_engine(events_capacity)
        .with_crankshaft(events_capacity)
        .with_transfer(events_capacity);
    let transfer_progress = tokio::spawn(cloud_copy::cli::handle_events(
        events
            .subscribe_transfer()
            .expect("should have transfer events"),
        output.colorize(),
        cancellation.second().clone(),
    ));

    let crankshaft_progress = tokio::spawn(progress(
        tracing::span!(Level::WARN, "progress"),
        args.show_task_stderr,
        output.colorize(),
        target.clone(),
        events
            .subscribe_crankshaft()
            .expect("should have Crankshaft events"),
        events
            .subscribe_engine()
            .expect("should have engine events"),
        cancellation.second().clone(),
    ));

    // Collect execution metrics alongside evaluation; the collector returns
    // once evaluation completes and the event channels close.
    let metrics_collector = tokio::spawn(crate::metrics::collect_metrics(
        events
            .subscribe_crankshaft()
            .expect("should have Crankshaft events"),
        events
            .subscribe_engine()
            .expect("should have engine events"),
        events
            .subscribe_transfer()
            .expect("should have transfer events"),
    ));

    // Since CLI pre-resolves paths via `into_resolved_json()`, the `base_dir`
    // passed to `execute_target()` is not used for path resolution. We pass
    // CWD as a placeholder.
    let cwd = std::env::current_dir().context("failed to get current working directory")?;
    let base_dir = EvaluationPath::from(cwd.as_path());

    let mut image_overrides = lock_file.as_container_overrides();
    if args
        .locked
        .as_ref()
        .is_some_and(|targets| targets.contains(&LockTarget::Images))
        && let Some(overrides) = image_overrides.as_mut()
    {
        overrides.set_failure_mode(ImageOverrideResolutionFailureMode::Error);
    }

    let ro_crate = crate::system::v1::rocrate::RoCrateOptions {
        include_log_contents: config.run.ro_crate.logs.include_contents,
        ..crate::system::v1::rocrate::RoCrateOptions::from_flags(
            args.ro_crate,
            args.ro_crate_strict,
            args.no_ro_crate_checksums,
            args.no_ro_crate_localize,
        )
    };

    let mut execute = Box::pin(execute_target(
        db.clone(),
        &ctx,
        document.clone(),
        engine,
        events,
        cancellation.clone(),
        image_overrides.unwrap_or_default(),
        &target,
        inputs,
        &run_dir,
        &base_dir,
        args.index_on.as_ref(),
        ro_crate,
    ));

    loop {
        select! {
            // Always prefer the CTRL-C signal to the evaluation returning.
            biased;

            _ = tokio::signal::ctrl_c() => {
                // If we've already been waiting for executing tasks to cancel, immediately bail out
                if cancellation.state() == CancellationContextState::Canceling {
                    return Err(anyhow!("evaluation was interrupted").into());
                }

                // Log the message indicating whether we're waiting on completion or waiting on cancellation
                match cancellation.cancel() {
                    CancellationContextState::NotCanceled => unreachable!("should be canceled"),
                    CancellationContextState::Waiting => {
                        error!("waiting for executing tasks to complete: use Ctrl-C to cancel executing tasks");
                    },
                    CancellationContextState::Canceling => {
                        error!("waiting for executing tasks to cancel: use Ctrl-C to immediately terminate Sprocket");

                        if uses_docker {
                            warn_docker_termination();
                        }
                    },
                }
            },
            res = &mut execute => {
                let _ = transfer_progress.await;
                let _ = crankshaft_progress.await;

                // Write the collected execution metrics to the run directory.
                // This is best-effort: a failure to write metrics must not
                // fail the run.
                if let Ok(collector) = metrics_collector.await {
                    let status = match &res {
                        Ok(()) if cancellation.state() == CancellationContextState::NotCanceled => {
                            crate::system::v1::db::RunStatus::Completed
                        }
                        Ok(()) | Err(EvaluationError::Canceled) => {
                            crate::system::v1::db::RunStatus::Canceled
                        }
                        Err(_) => crate::system::v1::db::RunStatus::Failed,
                    };
                    let summary = crate::metrics::local_run_summary(
                        ctx.run_id,
                        &ctx.run_generated_name,
                        status,
                        ctx.started_at,
                        backend.clone(),
                        collector.transfer_totals(),
                    );
                    let response = collector.into_response(summary);
                    let metrics_file = run_dir.root().join("metrics.json");
                    match serde_json::to_string_pretty(&response) {
                        Ok(json) => {
                            if let Err(e) = std::fs::write(&metrics_file, json) {
                                warn!(
                                    "failed to write metrics file `{path}`: {e:#}",
                                    path = metrics_file.display()
                                );
                            }
                        }
                        Err(e) => warn!("failed to serialize run metrics: {e:#}"),
                    }
                }

                return match res {
                    Ok(()) => {
                        // Check if execution was canceled
                        if cancellation.state() != CancellationContextState::NotCanceled {
                            return Err(anyhow!("evaluation was interrupted").into());
                        }

                        // Read outputs from the outputs file
                        let outputs_file = run_dir.outputs_file();
                        if outputs_file.exists() {
                            let outputs_json = std::fs::read_to_string(&outputs_file)
                                .context("failed to read outputs file")?;
                            output.payload(outputs_json);
                            output.stderr(format!(
                                "outputs were also written to `{path}`",
                                path = outputs_file.display()
                            ));
                        }
                        Ok(())
                    }
                    Err(EvaluationError::Canceled) => {
                        Err(anyhow!("evaluation was interrupted").into())
                    }
                    Err(EvaluationError::Source(e)) => {
                        let source = e.document.root().text().to_string();
                        emit_diagnostics_with_backtrace(
                            &e.document.path(),
                            &source,
                            &[e.diagnostic],
                            &e.backtrace,
                            report_mode,
                            output.colorize()
                        )?;
                        Err(anyhow!("aborting due to evaluation error").into())
                    }
                    Err(EvaluationError::Other(e)) => Err(e.into())
                };
            },
        }
    }
}

/// Parse and resolve inputs.
async fn resolve_inputs(args: &Args, document: &Document) -> Result<(Arc<Target>, Inputs)> {
    // The `into_resolved_json()` method resolves
    // relative paths using per-input origins before serializing to JSON.
    let (target, inputs) = match Invocation::coalesce(&args.inputs, args.target.clone())
        .await
        .with_context(|| {
            format!(
                "failed to parse inputs from `{sources}`",
                sources = args.inputs.join("`, `")
            )
        })?
        .into_engine_inputs(document)
        .await?
    {
        Some((target, inputs)) => {
            let target = select_target(document, Some(&target)).map_err(|e| anyhow!(e))?;
            (Arc::new(target), inputs)
        }
        None => {
            let target = select_target(document, args.target.as_deref()).map_err(|e| anyhow!(e))?;

            let inputs = match target {
                Target::Task(_) => TaskInputs::default().into(),
                Target::Workflow(_) => WorkflowInputs::default().into(),
            };

            (Arc::new(target), inputs)
        }
    };

    match (&*target, &inputs) {
        (Target::Task(task), Inputs::Task(inputs)) => {
            let Some(task) = document.local_task_by_name(task) else {
                bail!("task '{task}' not found in document");
            };

            inputs.validate(document, task, None).with_context(|| {
                format!(
                    "failed to validate the inputs to task `{task}`",
                    task = task.name()
                )
            })?;
        }
        (Target::Workflow(workflow), Inputs::Workflow(inputs)) => {
            let Some(workflow) = document.local_workflow_by_name(workflow) else {
                bail!("workflow '{workflow}' not found in document");
            };

            inputs.validate(document, workflow, None).with_context(|| {
                format!(
                    "failed to validate the inputs to workflow `{workflow}`",
                    workflow = workflow.name()
                )
            })?;
        }
        _ => unreachable!(),
    }

    Ok((target, inputs))
}

/// Setup the run output directory and database for a run.
async fn setup_run_context(
    log_handle: FileReloadHandle,
    args: &Args,
    config: &Config,
    source: &Source,
    target: &Target,
    inputs: &Inputs,
) -> Result<(RunContext, RunDirectory, Arc<dyn Database>, HeartbeatGuard)> {
    // Set up output directory structure
    let output_dir = OutputDirectory::new(config.run.engine.output_dir.clone());

    // Acquire an exclusive lock on the output directory to serialize setup
    // operations across concurrent processes (e.g., database creation,
    // directory structure initialization, and symlink management).
    //
    // NOTE: this lock covers setup only. Creating index entries after a run
    // succeeds takes a separate lock so that new runs do not wait for it.
    let _lock = FileSystemLock::acquire(output_dir.root())
        .await
        .context("failed to acquire lock on output directory")?;

    // Create the run directory
    let run_dir = create_run_directory(&output_dir, target.name(), args.suffix.as_deref())?;

    // Now that the run directory is created, initialize file logging
    initialize_file_logging(log_handle, run_dir.root())?;

    tracing::info!(
        "`{dir}` will be used as the execution directory",
        dir = run_dir.root().display()
    );

    // Open or create the database for provenance tracking
    let db_path = config.server.database.resolve_url(output_dir.root());
    let db = open_database(&db_path).await?;

    // Create session and run records
    let session = create_session(db.as_ref(), SprocketCommand::Run)
        .await
        .context("failed to create session")?;

    // This process owns the session's runs, so it reports liveness while they
    // are in flight; a `sprocket run` killed outright leaves them non-terminal
    // for the sweep to close out.
    let heartbeat = spawn_heartbeat(db.clone(), session.uuid, config.server.heartbeat_interval());

    let (run_id, run_name, _run) = create_run_record(
        db.as_ref(),
        session.uuid,
        source,
        Some(target.name()),
        &inputs_to_json(target.name(), inputs).context("failed to serialize inputs")?,
    )
    .await
    .context("failed to create run record")?;

    // Update the run directory in the database. Store the path relative to
    // the output directory (matching the format used by dev-server-initiated
    // runs in `system::v1::exec`) so API clients can reliably combine it with
    // the server's output-directory root to form an absolute path.
    let run_dir_str = run_dir
        .relative_path()
        .to_str()
        .context("run directory path is not valid UTF-8")?;
    retry_on_lock(|| db.update_run_directory(run_id, run_dir_str))
        .await
        .context("failed to update run directory")?;

    let ctx = RunContext {
        run_id,
        run_generated_name: run_name,
        started_at: Utc::now(),
    };

    Ok((ctx, run_dir, db, heartbeat))
}

/// Initializes logging to `output.log` in the given run directory.
fn initialize_file_logging(handle: FileReloadHandle, run_dir: &Path) -> Result<()> {
    fs::create_dir_all(run_dir).with_context(|| {
        format!(
            "failed to create directory `{path}`",
            path = run_dir.display()
        )
    })?;

    let log_file_path = run_dir.join(LOG_FILE_NAME);
    let log_file = File::create(&log_file_path).with_context(|| {
        format!(
            "failed to create log file `{path}`",
            path = log_file_path.display()
        )
    })?;

    handle
        .reload(layer().with_ansi(false).with_writer(log_file))
        .context("failed to initialize file logging")
}

#[cfg(test)]
mod tests {
    use wdl::engine::Value;

    use super::*;

    /// Regression test for <https://github.com/stjude-rust-labs/sprocket/issues/1051>.
    ///
    /// Reproduces the reported repro: a workflow input (`wf.name`) plus a
    /// `requirements` override on a nested call
    /// (`wf.hello.requirements.memory`). Both must survive the
    /// `inputs_to_json` round-trip used by `dev server submit`/`retry`.
    #[test]
    fn inputs_to_json_preserves_nested_call_requirements() {
        let mut task_inputs = TaskInputs::default();
        task_inputs.override_requirement("memory", Value::from("2 GB".to_string()));

        let mut workflow_inputs = WorkflowInputs::default();
        workflow_inputs.set("name", Value::from("sprocket".to_string()));
        workflow_inputs
            .calls_mut()
            .insert("hello".to_string(), Inputs::Task(task_inputs));

        let json = inputs_to_json("wf", &Inputs::Workflow(workflow_inputs))
            .expect("should serialize to JSON");
        let value: serde_json::Value = serde_json::from_str(&json).expect("should be valid JSON");
        let obj = value.as_object().expect("should be a JSON object");

        assert_eq!(
            obj.get("wf.name").and_then(JsonValue::as_str),
            Some("sprocket")
        );
        assert_eq!(
            obj.get("wf.hello.requirements.memory")
                .and_then(JsonValue::as_str),
            Some("2 GB")
        );
    }

    // A URL source parses without a filesystem-existence check, isolating the
    // flag behavior under test.
    const SOURCE: &str = "https://example.com/wf.wdl";

    #[test]
    fn parses_ro_crate_flags() {
        let args = Args::parse_from([
            "run",
            SOURCE,
            "--ro-crate",
            "--no-ro-crate-checksums",
            "--no-ro-crate-localize",
        ]);
        assert!(args.ro_crate);
        assert!(args.no_ro_crate_checksums);
        assert!(args.no_ro_crate_localize);
        assert!(!args.ro_crate_strict);
    }

    #[test]
    fn strict_requires_ro_crate() {
        let res = Args::try_parse_from(["run", SOURCE, "--ro-crate-strict"]);
        assert!(res.is_err(), "strict without --ro-crate should error");
    }
}
