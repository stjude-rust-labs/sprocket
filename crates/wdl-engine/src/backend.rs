//! Implementation of task execution backends.

use std::fmt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;

use anyhow::Context as _;
use anyhow::Result;
use anyhow::bail;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use tracing::warn;

use crate::CancellationContext;
use crate::ContentKind;
use crate::EvaluationHttpClient;
use crate::EvaluationPath;
use crate::Events;
use crate::GuestPath;
use crate::ImageSource;
use crate::ONE_GIBIBYTE;
use crate::Object;
use crate::TaskInputs;
use crate::Value;
use crate::config::Config;
use crate::config::TaskResourceLimitBehavior;
use crate::digest::DigestCalculator;
use crate::http::Location;

mod apptainer;
mod docker;
mod hpc;
mod local;
mod lsf_apptainer;
pub(crate) mod manager;
mod slurm_apptainer;
mod tes;
mod usage;

pub use apptainer::*;
pub use docker::*;
pub use local::*;
pub use lsf_apptainer::*;
pub use slurm_apptainer::*;
pub use tes::*;

use crate::ContainerImageOverrides;

/// The default root guest path for inputs.
const GUEST_INPUTS_DIR: &str = "/mnt/task/inputs/";

/// The default work directory name.
pub(crate) const WORK_DIR_NAME: &str = "work";

/// The default command file name.
pub(crate) const COMMAND_FILE_NAME: &str = "command";

/// The default stdout file name.
pub(crate) const STDOUT_FILE_NAME: &str = "stdout";

/// The default stderr file name.
pub(crate) const STDERR_FILE_NAME: &str = "stderr";

/// The timeout for HPC scheduler commands that query or cancel jobs (e.g.,
/// `sacct`, `scancel`, `bjobs`, and `bkill`).
///
/// These commands are safe to kill and retry; a timeout prevents an
/// unresponsive scheduler or file system from stalling the engine.
const SCHEDULER_COMMAND_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Spawns the given command and waits for it to exit, collecting its output.
///
/// If the command does not exit within the given timeout, it is killed and an
/// error is returned.
async fn output_with_timeout(
    command: &mut tokio::process::Command,
    timeout: Duration,
) -> Result<Output> {
    let program = command
        .as_std()
        .get_program()
        .to_string_lossy()
        .into_owned();

    let child = command
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("failed to spawn `{program}`"))?;

    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(output) => output.with_context(|| format!("failed to wait for `{program}` to exit")),
        Err(_) => bail!(
            "`{program}` did not exit within {secs} seconds and was terminated",
            secs = timeout.as_secs()
        ),
    }
}

/// The source of a CPU or memory limit applied to a task.
///
/// This determines how the limit is described in diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourceLimitSource {
    /// The limit is the amount of the resource available on the host.
    Host,
    /// The limit is the maximum the execution backend can provision.
    Backend,
}

/// Enforces a CPU limit on a task's CPU requirement.
///
/// The `max_cpu_display` value is used to describe the limit in diagnostics;
/// this allows integer limits to be displayed without loss of precision.
///
/// Returns the CPU requirement to use for the task: the original requirement
/// if it does not exceed the limit, or the limit itself if the configured
/// behavior is to try with the maximum.
///
/// Returns an error if the requirement exceeds the limit and the configured
/// behavior is to deny the task.
fn enforce_cpu_limit(
    cpu: f64,
    max_cpu: f64,
    max_cpu_display: impl fmt::Display,
    config: &Config,
    source: ResourceLimitSource,
) -> Result<f64> {
    if cpu <= max_cpu || cpu.is_nan() || max_cpu.is_nan() {
        return Ok(cpu);
    }

    let env_specific = if config.suppress_env_specific_output {
        String::new()
    } else {
        match source {
            ResourceLimitSource::Host => {
                format!(", but the host only has {max_cpu_display} available")
            }
            ResourceLimitSource::Backend => {
                format!(", but the execution backend has a maximum of {max_cpu_display}")
            }
        }
    };

    let s = if cpu == 1.0 { "" } else { "s" };
    match config.task.cpu_limit_behavior {
        TaskResourceLimitBehavior::TryWithMax => {
            warn!("task requires at least {cpu} CPU{s}{env_specific}");
            // Clamp the reported constraint to what's available
            Ok(max_cpu)
        }
        TaskResourceLimitBehavior::Deny => {
            bail!("task requires at least {cpu} CPU{s}{env_specific}");
        }
    }
}

/// Enforces a memory limit, in bytes, on a task's memory requirement, in
/// bytes.
///
/// Returns the memory requirement to use for the task: the original
/// requirement if it does not exceed the limit, or the limit itself if the
/// configured behavior is to try with the maximum.
///
/// Returns an error if the requirement exceeds the limit and the configured
/// behavior is to deny the task.
fn enforce_memory_limit(
    memory: u64,
    max_memory: u64,
    config: &Config,
    source: ResourceLimitSource,
) -> Result<u64> {
    if memory <= max_memory {
        return Ok(memory);
    }

    // Display memory in GiB, as it is the most common unit for memory
    let env_specific = if config.suppress_env_specific_output {
        String::new()
    } else {
        let max_memory = max_memory as f64 / ONE_GIBIBYTE;
        match source {
            ResourceLimitSource::Host => {
                format!(", but the host only has {max_memory} GiB available")
            }
            ResourceLimitSource::Backend => {
                format!(", but the execution backend has a maximum of {max_memory} GiB")
            }
        }
    };

    let memory_gib = memory as f64 / ONE_GIBIBYTE;
    match config.task.memory_limit_behavior {
        TaskResourceLimitBehavior::TryWithMax => {
            warn!("task requires at least {memory_gib} GiB of memory{env_specific}");
            // Clamp the reported constraint to what's available
            Ok(max_memory)
        }
        TaskResourceLimitBehavior::Deny => {
            bail!("task requires at least {memory_gib} GiB of memory{env_specific}");
        }
    }
}

/// Represents a `File` or `Directory` input to a backend.
#[derive(Debug, Clone)]
pub(crate) struct Input {
    /// The content kind of the input.
    kind: ContentKind,
    /// The path for the input.
    path: EvaluationPath,
    /// The guest path for the input.
    ///
    /// This is `None` when the backend isn't mapping input paths.
    guest_path: Option<GuestPath>,
    /// The download location for the input.
    ///
    /// This is `Some` if the input has been downloaded to a known location.
    location: Option<Location>,
    /// Whether or not the input is cacheable by the call cache.
    ///
    /// A value of `None` and `Some(true)` indicates cacheable.
    ///
    /// For an input to *not* be cacheable, all calls to `update_cacheable` must
    /// be passed `false`.
    cacheable: Option<bool>,
}

impl Input {
    /// Creates a new input with the given path and guest path.
    pub fn new(kind: ContentKind, path: EvaluationPath, guest_path: Option<GuestPath>) -> Self {
        Self {
            kind,
            path,
            guest_path,
            location: None,
            cacheable: None,
        }
    }

    /// Gets the content kind of the input.
    pub fn kind(&self) -> ContentKind {
        self.kind
    }

    /// Gets the path to the input.
    ///
    /// The path of the input may be local or remote.
    pub fn path(&self) -> &EvaluationPath {
        &self.path
    }

    /// Gets the guest path for the input.
    ///
    /// This is `None` for inputs to backends that don't use containers.
    pub fn guest_path(&self) -> Option<&GuestPath> {
        self.guest_path.as_ref()
    }

    /// Gets the local path of the input.
    ///
    /// Returns `None` if the input is remote and has not been localized.
    pub fn local_path(&self) -> Option<&Path> {
        self.location.as_deref().or_else(|| self.path.as_local())
    }

    /// Sets the location of the input.
    ///
    /// This is used during localization to set a local path for remote inputs.
    pub fn set_location(&mut self, location: Location) {
        self.location = Some(location);
    }

    /// Determines if the input is cacheable by the call cache.
    pub fn cacheable(&self) -> bool {
        !matches!(self.cacheable, Some(false))
    }

    /// Updates the cacheability of the input.
    ///
    /// For an input to _not_ be cacheable, every call to `update_cacheable`
    /// must pass `false`.
    pub fn update_cacheable(&mut self, cacheable: bool) {
        match self.cacheable {
            Some(false) if cacheable => {
                self.cacheable = Some(true);
            }
            Some(true) | Some(false) => {
                // No op
            }
            None => {
                self.cacheable = Some(cacheable);
            }
        }
    }
}

/// An ordered list of image pull attempts.
///
/// Entries appear in the order they were attempted. The list stops after the
/// first success, so candidates after a successful pull do not appear.
pub struct PullResults<T>(Vec<(ImageSource, anyhow::Result<T>)>);

impl<T> Default for PullResults<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> PullResults<T> {
    /// Records the outcome of a pull attempt.
    pub fn push(&mut self, source: ImageSource, result: anyhow::Result<T>) {
        self.0.push((source, result));
    }

    /// Returns the successful images and their associated value, if any.
    pub fn successful_images(&self) -> impl Iterator<Item = (&ImageSource, &T)> {
        self.0
            .iter()
            .filter_map(|(source, result)| result.as_ref().ok().map(|value| (source, value)))
    }

    /// Iterates over the failed pull attempts.
    pub fn failures(&self) -> impl Iterator<Item = (&ImageSource, &anyhow::Error)> {
        self.0
            .iter()
            .filter_map(|(source, result)| result.as_ref().err().map(|e| (source, e)))
    }
}

impl<T> fmt::Display for PullResults<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "all container image candidates failed to pull:")?;
        for (source, error) in self.failures() {
            write!(f, "\n  - `{source:#}`: {error:#}")?;
        }
        Ok(())
    }
}

/// Represents constraints applied to a task's execution.
#[derive(Debug)]
pub struct TaskExecutionConstraints {
    /// The container image sources to try, in priority order.
    ///
    /// If the set is empty, the execution backend does not use containers.
    pub sources: Vec<ImageSource>,
    /// The allocated number of CPUs; must be greater than 0.
    pub cpu: f64,
    /// The allocated memory in bytes; must be greater than 0.
    pub memory: u64,
    /// A list with one specification per allocated GPU.
    ///
    /// The specification is execution engine-specific.
    ///
    /// If no GPUs were allocated, then the value must be an empty list.
    pub gpu: Vec<String>,
    /// A list with one specification per allocated FPGA.
    ///
    /// The specification is execution engine-specific.
    ///
    /// If no FPGAs were allocated, then the value must be an empty list.
    pub fpga: Vec<String>,
    /// A map with one entry for each disk mount point.
    ///
    /// The key is the mount point and the value is the initial amount of disk
    /// space allocated, in bytes.
    ///
    /// The execution engine must, at a minimum, provide one entry for each disk
    /// mount point requested, but may provide more.
    ///
    /// The amount of disk space available for a given mount point may increase
    /// during the lifetime of the task (e.g., autoscaling volumes provided by
    /// some cloud services).
    pub disks: IndexMap<String, i64>,
}

/// Represents context of a task's evaluation provided to the backend.
pub trait TaskEvaluationContext: Send + Sync {
    /// Gets the [`EvaluationHttpClient`] used for the task's evaluation.
    fn http_client(&self) -> &EvaluationHttpClient;

    /// Gets the [`Events`] used for the task's evaluation.
    fn events(&self) -> &Events;

    /// Gets the [`CancellationContext`] used for the task's evaluation.
    fn cancellation(&self) -> &CancellationContext;

    /// Gets the [`DigestCalculator`] used for the task's evaluation.
    fn digests(&self) -> &DigestCalculator;

    /// Compiles the given regular expression.
    fn compile_regex(&self, pattern: &str) -> Result<regex::Regex, regex::Error>;
}

/// Represents a request to execute a task.
pub struct ExecuteTaskRequest<'a> {
    /// Gets the task evaluation context associated with the request.
    pub context: &'a dyn TaskEvaluationContext,
    /// The unique name of the task for this execution attempt.
    ///
    /// The name is generated by the evaluator before the task's inputs are
    /// localized so that progress can be attributed to the task before it
    /// reaches the backend. Backends must report this name verbatim in the
    /// events they emit.
    pub name: &'a str,
    /// The command of the task.
    pub command: &'a str,
    /// The original input values to the task.
    pub inputs: &'a TaskInputs,
    /// The backend inputs for task.
    pub backend_inputs: &'a [Input],
    /// The requirements of the task.
    pub requirements: &'a Object,
    /// The hints of the task.
    pub hints: &'a Object,
    /// The environment variables of the task.
    pub env: &'a IndexMap<String, String>,
    /// The constraints for the task's execution.
    pub constraints: &'a TaskExecutionConstraints,
    /// The evaluation base directory (i.e. the document's directory).
    pub base_dir: &'a EvaluationPath,
    /// The attempt directory for the task's execution.
    pub attempt_dir: &'a Path,
    /// The temp directory for the evaluation.
    pub temp_dir: &'a Path,
    /// The total number of preemptions already incurred across prior attempts
    /// of this task.
    pub preemptions: u64,
}

impl<'a> ExecuteTaskRequest<'a> {
    /// The host path for the command to store the task's evaluated command.
    pub fn command_path(&self) -> PathBuf {
        self.attempt_dir.join(COMMAND_FILE_NAME)
    }

    /// The default work directory host path.
    ///
    /// This is used by backends that support local or shared file systems.
    pub fn work_dir(&self) -> PathBuf {
        self.attempt_dir.join(WORK_DIR_NAME)
    }

    /// The default stdout file host path.
    ///
    /// This is used by backends that support local or shared file systems.
    pub fn stdout_path(&self) -> PathBuf {
        self.attempt_dir.join(STDOUT_FILE_NAME)
    }

    /// The default stderr file host path.
    ///
    /// This is used by backends that support local or shared file systems.
    pub fn stderr_path(&self) -> PathBuf {
        self.attempt_dir.join(STDERR_FILE_NAME)
    }
}

/// Represents the result of a task's execution.
#[derive(Debug)]
pub struct TaskExecutionResult {
    /// The final execution-name override when the backend ran the process
    /// under a name other than [`ExecuteTaskRequest::name`].
    ///
    /// A value of `None` means the backend used the requested name unchanged.
    pub execution_name_override: Option<String>,
    /// The container image source that was actually used for execution.
    ///
    /// If `None`, the task was not executed in a container.
    pub image: Option<ImageSource>,
    /// Stores the task process exit code.
    pub exit_code: i32,
    /// The task's working directory.
    ///
    /// A backend that stores the working directory outside of the execution
    /// environment must store it as a whole, preserving its layout. This keeps
    /// task `File` outputs that share a parent directory in the same storage
    /// directory ([openwdl/wdl#796](https://github.com/openwdl/wdl/pull/796)).
    pub work_dir: EvaluationPath,
    /// The value of the task's stdout file.
    pub stdout: Value,
    /// The value of the task's stderr file.
    pub stderr: Value,
    /// The number of preemptions that occurred while executing this attempt.
    pub preemptions: u64,
}

/// Represents a task execution backend.
pub(crate) trait TaskExecutionBackend: Send + Sync {
    /// The unique name of the backend.
    fn name(&self) -> &'static str;

    /// Gets the execution constraints given a task's inputs, requirements, and
    /// hints.
    ///
    /// The returned constraints are used to populate the `task` variable in WDL
    /// 1.2+.
    ///
    /// Returns an error if the task cannot be constrained for the execution
    /// environment or if the task specifies invalid requirements.
    fn constraints(
        &self,
        inputs: &TaskInputs,
        requirements: &Object,
        image_overrides: &ContainerImageOverrides,
        hints: &Object,
    ) -> Result<TaskExecutionConstraints>;

    /// Gets the guest (container) inputs directory of the backend.
    ///
    /// Returns `None` if the backend does not execute tasks in a container.
    ///
    /// The returned path is expected to be Unix style and end with a backslash.
    fn guest_inputs_dir(&self) -> Option<&'static str> {
        Some(GUEST_INPUTS_DIR)
    }

    /// Determines if the backend needs local inputs.
    ///
    /// Backends that run tasks remotely should return `false`.
    fn needs_local_inputs(&self) -> bool {
        true
    }

    /// Execute a task with the execution backend.
    ///
    /// Returns the result of the task's execution or `None` if the task was
    /// canceled.
    fn execute<'a>(
        &'a self,
        request: &'a ExecuteTaskRequest<'a>,
    ) -> BoxFuture<'a, Result<Option<TaskExecutionResult>>>;
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Config;
    use crate::Engine;
    use crate::http::tests::NotImplementedHttpClient;

    /// Helper task evaluation context for backend tests.
    pub struct EvalContext {
        client: EvaluationHttpClient,
        events: Events,
        cancellation: CancellationContext,
        digests: DigestCalculator,
    }

    impl EvalContext {
        pub async fn new(events: Events, cancellation: CancellationContext) -> Self {
            Self::new_with_http_client(events, cancellation, NotImplementedHttpClient).await
        }

        pub async fn new_with_http_client(
            events: Events,
            cancellation: CancellationContext,
            http: impl crate::http::HttpClient + 'static,
        ) -> Self {
            let engine = Engine::new_with_http_client(Config::local(), http)
                .await
                .unwrap();

            let client = EvaluationHttpClient::new(&engine, &events);
            let digests = DigestCalculator::new(client.clone(), 1000);

            Self {
                client,
                events,
                cancellation,
                digests,
            }
        }
    }

    impl TaskEvaluationContext for EvalContext {
        fn http_client(&self) -> &EvaluationHttpClient {
            &self.client
        }

        fn events(&self) -> &Events {
            &self.events
        }

        fn cancellation(&self) -> &CancellationContext {
            &self.cancellation
        }

        fn digests(&self) -> &DigestCalculator {
            &self.digests
        }

        fn compile_regex(&self, pattern: &str) -> Result<regex::Regex, regex::Error> {
            regex::Regex::new(pattern)
        }
    }

    /// Creates a configuration with the given resource limit behavior.
    fn limit_config(behavior: TaskResourceLimitBehavior, suppress: bool) -> Config {
        let mut config = Config::default();
        config.task.cpu_limit_behavior = behavior;
        config.task.memory_limit_behavior = behavior;
        config.suppress_env_specific_output = suppress;
        config
    }

    #[test]
    fn cpu_limits_at_or_below_the_maximum_are_unchanged() {
        let config = limit_config(TaskResourceLimitBehavior::Deny, false);
        for cpu in [1.0, 4.0] {
            assert_eq!(
                enforce_cpu_limit(cpu, 4.0, 4.0, &config, ResourceLimitSource::Host).unwrap(),
                cpu
            );
        }
    }

    #[test]
    fn cpu_limits_deny_with_the_limit_source() {
        let config = limit_config(TaskResourceLimitBehavior::Deny, false);
        let error = |cpu, source| {
            enforce_cpu_limit(cpu, 0.5, 0.5, &config, source)
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            error(1.0, ResourceLimitSource::Host),
            "task requires at least 1 CPU, but the host only has 0.5 available"
        );
        assert_eq!(
            error(2.5, ResourceLimitSource::Backend),
            "task requires at least 2.5 CPUs, but the execution backend has a maximum of 0.5"
        );

        let config = limit_config(TaskResourceLimitBehavior::Deny, true);
        assert_eq!(
            enforce_cpu_limit(2.0, 1.0, 1.0, &config, ResourceLimitSource::Host)
                .unwrap_err()
                .to_string(),
            "task requires at least 2 CPUs"
        );
    }

    #[test]
    fn cpu_limits_display_integer_maximums_exactly() {
        let config = limit_config(TaskResourceLimitBehavior::Deny, false);
        let max_cpu = (1u64 << 53) + 1;
        assert_eq!(
            enforce_cpu_limit(
                2.0f64.powi(54),
                max_cpu as f64,
                max_cpu,
                &config,
                ResourceLimitSource::Backend
            )
            .unwrap_err()
            .to_string(),
            "task requires at least 18014398509481984 CPUs, but the execution backend has a \
             maximum of 9007199254740993"
        );
    }

    #[test]
    #[tracing_test::traced_test]
    fn cpu_limits_clamp_to_the_maximum() {
        let config = limit_config(TaskResourceLimitBehavior::TryWithMax, false);
        assert_eq!(
            enforce_cpu_limit(8.0, 2.0, 2u64, &config, ResourceLimitSource::Backend).unwrap(),
            2.0
        );
        assert!(logs_contain(
            "task requires at least 8 CPUs, but the execution backend has a maximum of 2"
        ));
    }

    #[test]
    fn memory_limits_at_or_below_the_maximum_are_unchanged() {
        let config = limit_config(TaskResourceLimitBehavior::Deny, false);
        for memory in [1, 1024] {
            assert_eq!(
                enforce_memory_limit(memory, 1024, &config, ResourceLimitSource::Host).unwrap(),
                memory
            );
        }
    }

    #[test]
    fn memory_limits_deny_with_the_limit_source() {
        let gib = ONE_GIBIBYTE as u64;
        let config = limit_config(TaskResourceLimitBehavior::Deny, false);
        let error = |source| {
            enforce_memory_limit(3 * gib, gib / 2, &config, source)
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            error(ResourceLimitSource::Host),
            "task requires at least 3 GiB of memory, but the host only has 0.5 GiB available"
        );
        assert_eq!(
            error(ResourceLimitSource::Backend),
            "task requires at least 3 GiB of memory, but the execution backend has a maximum of \
             0.5 GiB"
        );

        let config = limit_config(TaskResourceLimitBehavior::Deny, true);
        assert_eq!(
            enforce_memory_limit(gib + 1, gib, &config, ResourceLimitSource::Host)
                .unwrap_err()
                .to_string(),
            format!(
                "task requires at least {} GiB of memory",
                (gib + 1) as f64 / ONE_GIBIBYTE
            )
        );
    }

    #[test]
    #[tracing_test::traced_test]
    fn memory_limits_clamp_to_the_maximum() {
        let gib = ONE_GIBIBYTE as u64;
        let config = limit_config(TaskResourceLimitBehavior::TryWithMax, false);
        assert_eq!(
            enforce_memory_limit(4 * gib, 2 * gib, &config, ResourceLimitSource::Host).unwrap(),
            2 * gib
        );
        assert!(logs_contain(
            "task requires at least 4 GiB of memory, but the host only has 2 GiB available"
        ));
    }

    #[tokio::test]
    async fn local_constraints_deny_cpu_before_evaluating_memory() {
        let mut config = limit_config(TaskResourceLimitBehavior::Deny, false);
        config.backends = [(
            "default".to_string(),
            crate::config::LocalBackendConfig {
                cpu: Some(1),
                memory: Some("1 GiB".to_string()),
            }
            .into(),
        )]
        .into();
        let backend = LocalBackend::new(std::sync::Arc::new(config)).unwrap();
        let constraints = |cpu: f64, memory: &str| {
            backend
                .constraints(
                    &TaskInputs::default(),
                    &Object::new(
                        [
                            ("cpu".into(), cpu.into()),
                            ("memory".into(), memory.to_string().into()),
                        ]
                        .into(),
                    ),
                    &Default::default(),
                    &Object::empty(),
                )
                .unwrap_err()
                .to_string()
        };

        assert_eq!(
            constraints(2.0, "invalid"),
            "task requires at least 2 CPUs, but the host only has 1 available"
        );
        assert!(constraints(1.0, "invalid").contains("invalid"));
    }

    #[test]
    fn empty_pull_results_has_no_successful_images() {
        let results: PullResults<String> = PullResults::default();
        assert!(results.successful_images().next().is_none());
    }

    #[test]
    fn pull_results_with_success() {
        let mut results = PullResults::default();
        let source = ImageSource::Docker("foo:latest".to_string());
        results.push(source.clone(), Ok("resolved".to_string()));
        assert_eq!(
            results
                .successful_images()
                .map(|(s, v)| (s.clone(), v.clone()))
                .next(),
            Some((source, "resolved".to_string()))
        );
    }

    #[test]
    fn pull_results_with_all_failures() {
        let mut results: PullResults<String> = PullResults::default();
        results.push(
            ImageSource::Docker("a:1".to_string()),
            Err(anyhow::anyhow!("not found")),
        );
        results.push(
            ImageSource::Docker("b:2".to_string()),
            Err(anyhow::anyhow!("timeout")),
        );
        assert!(results.successful_images().next().is_none());
        assert_eq!(results.failures().count(), 2);
    }

    #[test]
    fn pull_results_display_lists_failures() {
        let mut results: PullResults<String> = PullResults::default();
        results.push(
            ImageSource::Docker("a:1".to_string()),
            Err(anyhow::anyhow!("not found")),
        );
        results.push(
            ImageSource::Docker("b:2".to_string()),
            Err(anyhow::anyhow!("timeout")),
        );
        let display = results.to_string();
        assert!(display.contains("a:1"));
        assert!(display.contains("not found"));
        assert!(display.contains("b:2"));
        assert!(display.contains("timeout"));
    }

    #[test]
    fn pull_results_failures_skips_successes() {
        let mut results = PullResults::default();
        results.push(
            ImageSource::Docker("a:1".to_string()),
            Err(anyhow::anyhow!("not found")),
        );
        results.push(
            ImageSource::Docker("b:2".to_string()),
            Ok("resolved".to_string()),
        );
        assert_eq!(results.failures().count(), 1);
    }
}
