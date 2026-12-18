//! Shared implementation of the HPC + Apptainer task execution backends.
//!
//! The Slurm and LSF backends submit each task as a batch job which invokes
//! Apptainer to provide the container environment for the task's command. This
//! module implements the parts common to both: preparing the attempt
//! directory, submitting jobs, monitoring job state, and canceling jobs. Each
//! scheduler implements [`BatchScheduler`] to provide the scheduler-specific
//! commands and the parsing of their output.

use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::Path;
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Context as _;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use bytesize::ByteSize;
use crankshaft::events::Event as CrankshaftEvent;
use crankshaft::events::TaskId;
use crankshaft::events::TaskResourceUsage;
use crankshaft::events::send_event;
use futures::FutureExt;
use futures::future::BoxFuture;
use nonempty::NonEmpty;
use tokio::fs;
use tokio::fs::File;
use tokio::process::Command;
use tokio::select;
use tokio::sync::Semaphore;
use tokio::sync::oneshot;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use tracing::error;
use tracing::trace;
use tracing::warn;

use super::ApptainerRuntime;
use super::ExecuteTaskRequest;
use super::ResourceLimitSource;
use super::SCHEDULER_COMMAND_TIMEOUT;
use super::TaskExecutionBackend;
use super::TaskExecutionConstraints;
use super::TaskExecutionResult;
use super::apptainer::merge_hosts;
use super::apptainer::record_hosts;
use super::apptainer::record_job_id;
use super::apptainer::report_termination_reason;
use super::enforce_cpu_limit;
use super::enforce_memory_limit;
use super::output_with_timeout;
use crate::ContainerImageOverrides;
use crate::EvaluationPath;
use crate::Events;
use crate::Object;
use crate::PrimitiveValue;
use crate::TaskInputs;
use crate::config::AdditionalArgs;
use crate::config::ApptainerConfig;
use crate::config::BackendConfig;
use crate::config::Config;
use crate::slow::warn_if_slow;
use crate::v1::requirements;

/// The name of the file where the Apptainer command invocation will be written.
pub(super) const APPTAINER_COMMAND_FILE_NAME: &str = "apptainer_command";

/// The default monitor interval, in seconds.
pub(super) const DEFAULT_MONITOR_INTERVAL: u64 = 30;

/// The default maximum concurrency for job submission and cancellation
/// operations.
pub(super) const DEFAULT_MAX_CONCURRENCY: u32 = 10;

/// Formats the name of a scheduler job for the given task.
///
/// If a prefix is given, it is separated from the task name with `-`.
pub(super) fn format_job_name(prefix: Option<&str>, task_name: &str) -> String {
    match prefix {
        Some(prefix) => format!("{prefix}-{task_name}"),
        None => task_name.to_string(),
    }
}

/// Appends user-configured additional arguments to a submission command.
///
/// The unconditional arguments are appended first, followed by the arguments
/// of the first conditional whose condition evaluates to `true`.
pub(super) async fn append_additional_args(
    command: &mut Command,
    extra: &AdditionalArgs,
    request: &ExecuteTaskRequest<'_>,
) -> Result<()> {
    command.args(&extra.args);

    for conditional in &extra.conditional {
        if conditional.condition.evaluate(request).await? {
            command.args(&conditional.args);
            break;
        }
    }

    Ok(())
}

/// Writes the given submission command to a file in the given directory.
async fn write_submission_command_file(
    dir: &Path,
    file_name: &str,
    command: &Command,
) -> Result<()> {
    let path = dir.join(file_name);
    fs::write(&path, format!("{command:?}\n", command = command.as_std()))
        .await
        .with_context(|| format!("failed to write file `{path}`", path = path.display()))?;
    Ok(())
}

/// The outcome of a completed scheduler job.
#[derive(Debug)]
pub(super) struct JobCompletion {
    /// The unified exit code of the job.
    pub(super) code: u8,
    /// The exit status of the job.
    pub(super) status: ExitStatus,
}

/// Information about a terminated job, reported by the scheduler when a job
/// transitions to a terminated state.
pub(super) struct TerminatedJob {
    /// The outcome of the job.
    pub(super) completion: JobCompletion,
    /// The resources used by the job.
    pub(super) usage: TaskResourceUsage,
    /// The reason the scheduler ended the job, if any.
    pub(super) termination_reason: Option<String>,
}

/// Represents the state of a scheduler job.
pub(super) trait JobStateKind: Copy + Eq + fmt::Display + Send + 'static {
    /// The display name of the scheduler (e.g. `Slurm`).
    const SCHEDULER_NAME: &'static str;

    /// Gets the state of a newly submitted job.
    fn pending() -> Self;

    /// Determines if the state is a running state.
    fn is_running(self) -> bool;

    /// Determines if the state is a terminated state.
    fn is_terminated(self) -> bool;
}

/// Represents information about a job for the monitor.
#[derive(Debug)]
struct Job<State> {
    /// The Crankshaft identifier for the job.
    crankshaft_id: TaskId,
    /// The unique name of the task attempt the job runs.
    name: String,
    /// The last known state of the job.
    state: State,
    /// The events associated with the job.
    events: Events,
    /// The execution hosts the scheduler last reported for the job, so an
    /// unchanged value is not parsed (or warned about) again.
    last_raw_hosts: String,
    /// Every execution host reported for the job, in first-seen order; empty
    /// until reported.
    ///
    /// A requeued job keeps its job ID, so the hosts it ran on before a
    /// requeue are kept, as one of them may be at fault.
    hosts: Vec<String>,
    /// The channel to notify of the completion of the job.
    completed: oneshot::Sender<Result<JobCompletion>>,
}

/// State used by a scheduler task monitor.
#[derive(Debug)]
pub(super) struct MonitorState<State> {
    /// The map of jobs being monitored.
    ///
    /// The key is the scheduler job identifier.
    jobs: HashMap<u64, Job<State>>,
}

impl<State> Default for MonitorState<State> {
    fn default() -> Self {
        Self {
            jobs: HashMap::new(),
        }
    }
}

impl<State: JobStateKind> MonitorState<State> {
    /// Constructs a new monitor state.
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Determines if no jobs are being monitored.
    pub(super) fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Determines if the given job is being monitored.
    pub(super) fn contains_job(&self, job_id: u64) -> bool {
        self.jobs.contains_key(&job_id)
    }

    /// Adds a new job to the monitor state.
    pub(super) fn add_job(
        &mut self,
        job_id: u64,
        crankshaft_id: TaskId,
        name: &str,
        events: &Events,
        completed: oneshot::Sender<Result<JobCompletion>>,
    ) {
        let prev = self.jobs.insert(
            job_id,
            Job {
                crankshaft_id,
                name: name.to_string(),
                state: State::pending(),
                events: events.clone(),
                last_raw_hosts: String::new(),
                hosts: Vec::new(),
                completed,
            },
        );

        if prev.is_some() {
            warn!(
                "encountered duplicate {scheduler} job id `{job_id}`: tasks may not be monitored \
                 correctly",
                scheduler = State::SCHEDULER_NAME
            );
        }
    }

    /// Stops monitoring the given job, failing it with the given error.
    ///
    /// Does nothing if the job is not being monitored.
    pub(super) fn fail_job(&mut self, job_id: u64, error: anyhow::Error) {
        if let Some(job) = self.jobs.remove(&job_id) {
            let _ = job.completed.send(Err(error));
        }
    }

    /// Observes the execution hosts the scheduler reported for a job.
    ///
    /// The hosts are reported when the scheduler first reports them, and again
    /// when a requeue adds a host. Only a changed value is parsed, so an
    /// unrecognized value is warned about once by `parse`.
    ///
    /// This must be called before a terminated job is transitioned so that
    /// its hosts are reported.
    pub(super) fn observe_hosts(
        &mut self,
        job_id: u64,
        raw_hosts: &str,
        parse: impl FnOnce(&str) -> Option<Vec<String>>,
    ) {
        let Some(job) = self.jobs.get_mut(&job_id) else {
            return;
        };

        if raw_hosts == job.last_raw_hosts {
            return;
        }

        job.last_raw_hosts = raw_hosts.to_string();
        if let Some(hosts) = parse(raw_hosts)
            && merge_hosts(&mut job.hosts, hosts)
        {
            record_hosts(&job.events, &job.name, job.hosts.clone());
        }
    }

    /// Transitions a job to a new state.
    ///
    /// This is responsible for sending "task started" events.
    ///
    /// If the new state is a terminated state, `on_terminated` is called to
    /// get the outcome of the job; the job is then removed from the monitor
    /// and its completion is reported.
    ///
    /// Does nothing if the job is not being monitored or if its state is
    /// unchanged.
    pub(super) fn transition(
        &mut self,
        job_id: u64,
        new_state: State,
        on_terminated: impl FnOnce() -> TerminatedJob,
    ) {
        let Some(job) = self.jobs.get_mut(&job_id) else {
            return;
        };

        if new_state == job.state {
            return;
        }

        // If the job state is now running, send the started event
        if new_state.is_running() {
            send_event!(
                job.events.crankshaft(),
                CrankshaftEvent::TaskStarted {
                    id: job.crankshaft_id
                },
            );
        }

        if !new_state.is_terminated() {
            debug!(
                "{scheduler} job `{job_id}` is now in the `{new_state}` state",
                scheduler = State::SCHEDULER_NAME
            );
            job.state = new_state;
            return;
        }

        // If the job was not already in a running state, send the started
        // event now
        if !job.state.is_running() {
            send_event!(
                job.events.crankshaft(),
                CrankshaftEvent::TaskStarted {
                    id: job.crankshaft_id
                },
            );
        }

        let TerminatedJob {
            completion,
            usage,
            termination_reason,
        } = on_terminated();

        let job = self.jobs.remove(&job_id).expect("job should be monitored");

        // Report the utilization measured by the scheduler for the attempt;
        // this occurs for any termination: successful, failed, or canceled
        if !usage.is_empty() {
            send_event!(
                job.events.crankshaft(),
                CrankshaftEvent::TaskResourceUsage {
                    id: job.crankshaft_id,
                    usage,
                },
            );
        }

        if let Some(reason) = termination_reason {
            report_termination_reason(&job.events, &job.name, &reason);
        }

        let _ = job.completed.send(Ok(completion));
    }
}

/// Represents a batch scheduler used by an HPC + Apptainer backend.
pub(super) trait BatchScheduler: Send + Sync + Sized + 'static {
    /// The backend configuration type for the scheduler.
    type Config: Sync;

    /// The job state type for the scheduler.
    type State: JobStateKind;

    /// The unique name of the backend (e.g. `slurm_apptainer`).
    const BACKEND_NAME: &'static str;

    /// The display name of the scheduler (e.g. `Slurm`).
    const DISPLAY_NAME: &'static str;

    /// The program used to submit jobs (e.g. `sbatch`).
    const SUBMIT_PROGRAM: &'static str;

    /// The name of the file which stores the full command used to submit the
    /// task.
    const SUBMIT_COMMAND_FILE: &'static str;

    /// The program used to cancel jobs (e.g. `scancel`).
    const CANCEL_PROGRAM: &'static str;

    /// Extracts the scheduler's configuration from the backend configuration.
    ///
    /// Returns an error if the backend configuration is for a different
    /// backend.
    fn extract_config(backend: &BackendConfig) -> Result<&Self::Config>;

    /// Gets the monitor polling interval, in seconds.
    fn monitor_interval(config: &Self::Config) -> u64;

    /// Gets the maximum number of concurrent submission and cancellation
    /// operations.
    fn max_concurrency(config: &Self::Config) -> u32;

    /// Gets the Apptainer configuration.
    fn apptainer_config(config: &Self::Config) -> &ApptainerConfig;

    /// Gets the per-task CPU and memory limits of the queue a task would be
    /// submitted to.
    ///
    /// Returns `None` if no queue is configured for the task.
    fn task_resource_limits(
        config: &Self::Config,
        requirements: &Object,
        hints: &Object,
    ) -> Option<(Option<u64>, Option<ByteSize>)>;

    /// Builds the command that submits a task as a job.
    ///
    /// The `command_path` is the path to the script for the job to run.
    fn build_submit_command<'a>(
        config: &'a Self::Config,
        request: &'a ExecuteTaskRequest<'a>,
        command_path: &'a Path,
    ) -> BoxFuture<'a, Result<Command>>;

    /// Parses the job identifier from the output of the submission command.
    fn parse_job_id(stdout: &str) -> Result<u64>;

    /// Builds the command that cancels the given job.
    fn build_kill_command(job_id: u64) -> Command;

    /// Queries the scheduler for the state of the given jobs and updates the
    /// monitor state.
    ///
    /// Errors are logged rather than returned, so that monitoring continues.
    fn poll_jobs<'a>(
        state: &'a Mutex<MonitorState<Self::State>>,
        job_ids: Vec<u64>,
    ) -> BoxFuture<'a, ()>;
}

/// Represents a submitted job.
#[derive(Debug)]
struct SubmittedJob {
    /// The identifier for the job.
    id: u64,
    /// The receiver for when the job completes.
    completed: oneshot::Receiver<Result<JobCompletion>>,
}

/// The monitor is responsible for periodically querying the scheduler for job
/// state and sending task events.
pub(super) struct Monitor<S: BatchScheduler> {
    /// The state of the monitor.
    state: Arc<Mutex<MonitorState<S::State>>>,
    /// A sender for notifying that the monitor has been dropped.
    _drop: Arc<oneshot::Sender<()>>,
}

impl<S: BatchScheduler> Monitor<S> {
    /// Constructs a new monitor using the given update interval.
    fn new(interval: Duration) -> Self {
        let (tx, rx) = oneshot::channel();
        let state = Arc::new(Mutex::new(MonitorState::new()));
        tokio::spawn(Self::monitor(state.clone(), interval, rx));

        Self {
            state,
            _drop: Arc::new(tx),
        }
    }

    /// Submits a new job with the monitor.
    ///
    /// Upon success, returns information about the submitted job.
    async fn submit_job(
        &self,
        config: &S::Config,
        request: &ExecuteTaskRequest<'_>,
        crankshaft_id: TaskId,
        command_path: &Path,
    ) -> Result<SubmittedJob> {
        let task_name = request.name;
        let program = S::SUBMIT_PROGRAM;
        let mut command = S::build_submit_command(config, request, command_path).await?;

        // Write the full submission command to the attempt directory
        write_submission_command_file(request.attempt_dir, S::SUBMIT_COMMAND_FILE, &command)
            .await?;

        trace!(
            "spawning `{program}` to queue task: `{command:?}`",
            command = command.as_std()
        );

        // The submission command is not given a timeout as killing it may
        // leave a submitted job running that is not being monitored; instead,
        // warn if it is slow
        let child = command
            .spawn()
            .with_context(|| format!("failed to spawn `{program}`"))?;
        let output = warn_if_slow(child.wait_with_output(), || {
            format!("submitting task `{task_name}` with `{program}`")
        })
        .await
        .with_context(|| format!("failed to wait for `{program}` to exit"))?;
        if !output.status.success() {
            bail!(
                "failed to submit {scheduler} job with `{program}` ({status})\n{stderr}",
                scheduler = S::DISPLAY_NAME,
                status = output.status,
                stderr = str::from_utf8(&output.stderr)
                    .unwrap_or("<output not UTF-8>")
                    .trim()
            );
        }

        let stdout = str::from_utf8(&output.stdout)
            .map_err(|_| anyhow!("`{program}` output was not UTF-8"))?;
        let job_id = S::parse_job_id(stdout)?;

        // Write out the job id to the attempt directory
        debug!(
            "task `{task_name}` was queued as {scheduler} job `{job_id}`",
            scheduler = S::DISPLAY_NAME
        );
        record_job_id(
            request.context.events(),
            request.attempt_dir,
            task_name,
            job_id,
        )
        .await;

        let (tx, rx) = oneshot::channel();
        let mut state = self.state.lock().expect("failed to lock state");
        state.add_job(
            job_id,
            crankshaft_id,
            task_name,
            request.context.events(),
            tx,
        );
        drop(state);

        Ok(SubmittedJob {
            id: job_id,
            completed: rx,
        })
    }

    /// Runs the monitoring loop.
    async fn monitor(
        state: Arc<Mutex<MonitorState<S::State>>>,
        interval: Duration,
        mut drop: oneshot::Receiver<()>,
    ) {
        debug!(
            "{scheduler} task monitor is starting with polling interval of {interval} seconds",
            scheduler = S::DISPLAY_NAME,
            interval = interval.as_secs()
        );

        // The timer for reading job state
        let mut timer = tokio::time::interval(interval);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            select! {
                _ = &mut drop => break,
                _ = timer.tick() => {
                    let job_ids: Vec<u64> = {
                        let state = state.lock().expect("failed to lock state");

                        // If there are no jobs to monitor, do nothing
                        if state.is_empty() {
                            continue;
                        }

                        state.jobs.keys().copied().collect()
                    };

                    S::poll_jobs(&state, job_ids).await;
                }
            }
        }

        debug!(
            "{scheduler} task monitor has shut down",
            scheduler = S::DISPLAY_NAME
        );
    }
}

/// An experimental HPC + Apptainer backend.
///
/// Each task is submitted as a job to the batch scheduler `S`; the job invokes
/// Apptainer to provide the container environment for the task's command.
pub(super) struct HpcApptainerBackend<S: BatchScheduler> {
    /// The shared engine configuration.
    config: Arc<Config>,
    /// The underlying Apptainer runtime to use.
    apptainer: ApptainerRuntime,
    /// The task monitor.
    monitor: Monitor<S>,
    /// The permits for job submission and cancellation operations.
    permits: Semaphore,
    /// The marker for the scheduler type.
    _scheduler: PhantomData<S>,
}

impl<S: BatchScheduler> HpcApptainerBackend<S> {
    /// Creates a new backend.
    pub(super) async fn new(config: Arc<Config>) -> Result<Self> {
        let backend_config = config.backend()?;
        let backend_config = S::extract_config(&backend_config)?;

        let monitor = Monitor::new(Duration::from_secs(S::monitor_interval(backend_config)));
        let permits = Semaphore::new(S::max_concurrency(backend_config) as usize);
        let apptainer = ApptainerRuntime::new(
            S::apptainer_config(backend_config).image_cache_dir(&config.output_dir),
        )
        .await?;

        Ok(Self {
            config,
            apptainer,
            monitor,
            permits,
            _scheduler: PhantomData,
        })
    }

    /// Kills the given job.
    async fn kill_job(&self, job_id: u64) -> Result<()> {
        let program = S::CANCEL_PROGRAM;
        let scheduler = S::DISPLAY_NAME;
        let mut command = S::build_kill_command(job_id);

        let _permit = self
            .permits
            .acquire()
            .await
            .context("failed to acquire permit for canceling job")?;

        trace!(
            "spawning `{program}` to cancel task: `{command:?}`",
            command = command.as_std()
        );

        let output = output_with_timeout(&mut command, SCHEDULER_COMMAND_TIMEOUT)
            .await
            .with_context(|| format!("failed to run `{program}` for {scheduler} job `{job_id}`"))?;
        if !output.status.success() {
            bail!(
                "`{program}` failed for {scheduler} job `{job_id}`: {status}",
                status = output.status
            );
        }

        Ok(())
    }
}

/// Extracts the scheduler's configuration from the backend configuration,
/// panicking if the backend configuration is for a different backend.
fn expect_config<S: BatchScheduler>(backend: &BackendConfig) -> &S::Config {
    S::extract_config(backend).unwrap_or_else(|e| panic!("{e}"))
}

impl<S: BatchScheduler> TaskExecutionBackend for HpcApptainerBackend<S> {
    fn name(&self) -> &'static str {
        S::BACKEND_NAME
    }

    fn constraints(
        &self,
        inputs: &TaskInputs,
        requirements: &Object,
        image_overrides: &ContainerImageOverrides,
        hints: &Object,
    ) -> Result<TaskExecutionConstraints> {
        let mut cpu = requirements::cpu(inputs, requirements);
        let mut memory = requirements::memory(inputs, requirements)? as u64;

        let backend_config = self.config.backend()?;
        let backend_config = expect_config::<S>(&backend_config);

        // Determine whether CPU or memory limits are set for the task's queue,
        // and clamp or deny them as appropriate if the limits are exceeded
        if let Some((max_cpu, max_memory)) =
            S::task_resource_limits(backend_config, requirements, hints)
        {
            if let Some(max_cpu) = max_cpu {
                cpu = enforce_cpu_limit(
                    cpu,
                    max_cpu as f64,
                    max_cpu,
                    &self.config,
                    ResourceLimitSource::Backend,
                )?;
            }

            if let Some(max_memory) = max_memory {
                memory = enforce_memory_limit(
                    memory,
                    max_memory.as_u64(),
                    &self.config,
                    ResourceLimitSource::Backend,
                )?;
            }
        }

        let sources = requirements::container(
            inputs,
            requirements,
            image_overrides,
            &self.config.task.container,
        )?;

        Ok(TaskExecutionConstraints {
            sources,
            // TODO ACF 2025-10-13: populate more meaningful values for these
            // based on the given queue.
            cpu,
            memory,
            // TODO ACF 2025-10-16: these are almost certainly wrong
            gpu: Default::default(),
            fpga: Default::default(),
            disks: Default::default(),
        })
    }

    fn execute<'a>(
        &'a self,
        request: &'a ExecuteTaskRequest<'a>,
    ) -> BoxFuture<'a, Result<Option<TaskExecutionResult>>> {
        async move {
            let backend_config = self.config.backend()?;
            let backend_config = expect_config::<S>(&backend_config);

            let crankshaft_id = crankshaft::events::next_task_id();
            let name = request.name.to_string();

            // Create a task-specific cancellation token that is independent of
            // the overall cancellation context
            let task_token = CancellationToken::new();
            send_event!(
                request.context.events().crankshaft(),
                CrankshaftEvent::TaskCreated {
                    id: crankshaft_id,
                    name: name.clone(),
                    tes_id: None,
                    token: task_token.clone(),
                },
            );

            let run = async {
                // Create the working directory
                let work_dir = request.work_dir();
                fs::create_dir_all(&work_dir).await.with_context(|| {
                    format!(
                        "failed to create working directory `{path}`",
                        path = work_dir.display()
                    )
                })?;

                // Create an empty file for the task's stdout
                let stdout_path = request.stdout_path();
                let _ = File::create(&stdout_path).await.with_context(|| {
                    format!(
                        "failed to create stdout file `{path}`",
                        path = stdout_path.display()
                    )
                })?;

                // Create an empty file for the task's stderr
                let stderr_path = request.stderr_path();
                let _ = File::create(&stderr_path).await.with_context(|| {
                    format!(
                        "failed to create stderr file `{path}`",
                        path = stderr_path.display()
                    )
                })?;

                // Write the evaluated WDL command section to a host file
                let command_path = request.command_path();
                fs::write(&command_path, request.command)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to write command contents to `{path}`",
                            path = command_path.display()
                        )
                    })?;

                let Some((apptainer_script, image)) = self
                    .apptainer
                    .generate_script(
                        S::apptainer_config(backend_config),
                        &self.config.task.shell,
                        request,
                        crankshaft_id,
                    )
                    .await?
                else {
                    send_event!(
                        request.context.events().crankshaft(),
                        CrankshaftEvent::TaskCanceled { id: crankshaft_id },
                    );

                    return Ok(None);
                };

                let apptainer_command_path = request.attempt_dir.join(APPTAINER_COMMAND_FILE_NAME);
                fs::write(&apptainer_command_path, apptainer_script)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to write Apptainer command file `{}`",
                            apptainer_command_path.display()
                        )
                    })?;

                // Ensure the command files are executable
                #[cfg(unix)]
                {
                    use std::fs::Permissions;
                    use std::os::unix::fs::PermissionsExt;

                    fs::set_permissions(&command_path, Permissions::from_mode(0o770)).await?;
                    fs::set_permissions(&apptainer_command_path, Permissions::from_mode(0o770))
                        .await?;
                }

                let permit = self
                    .permits
                    .acquire()
                    .await
                    .context("failed to acquire permit for submitting job")?;

                let job = self
                    .monitor
                    .submit_job(
                        backend_config,
                        request,
                        crankshaft_id,
                        &apptainer_command_path,
                    )
                    .await?;
                drop(permit);

                let job_id = job.id;

                // The job is left in the monitor so that its final state and
                // utilization can still be reported after it is killed
                let cancelled = async {
                    send_event!(
                        request.context.events().crankshaft(),
                        CrankshaftEvent::TaskCanceled { id: crankshaft_id },
                    );

                    self.kill_job(job_id).await
                };

                let token = request.context.cancellation().second();

                // Wait for completion or cancellation
                let completion = tokio::select! {
                    _ = task_token.cancelled() => {
                        if let Err(e) = cancelled.await {
                            error!("failed to cancel task `{name}`: {e:#}");
                        }

                        return Ok(None);
                    }
                    _ = token.cancelled() => {
                        if let Err(e) = cancelled.await {
                            error!("failed to cancel task `{name}`: {e:#}");
                        }

                        return Ok(None);
                    }
                    result = job.completed => {
                        result.context("failed to wait for task to complete")??
                    }
                };

                send_event!(
                    request.context.events().crankshaft(),
                    CrankshaftEvent::TaskCompleted {
                        id: crankshaft_id,
                        exit_statuses: NonEmpty::new(completion.status),
                    }
                );

                Ok(Some(TaskExecutionResult {
                    execution_name_override: None,
                    image: Some(image),
                    exit_code: completion.code as i32,
                    work_dir: EvaluationPath::from_local_path(work_dir),
                    stdout: PrimitiveValue::new_file(
                        stdout_path
                            .into_os_string()
                            .into_string()
                            .expect("path should be UTF-8"),
                    )
                    .into(),
                    stderr: PrimitiveValue::new_file(
                        stderr_path
                            .into_os_string()
                            .into_string()
                            .expect("path should be UTF-8"),
                    )
                    .into(),
                    preemptions: 0,
                }))
            };

            let result: Result<Option<TaskExecutionResult>> = run.await;
            if let Err(e) = &result {
                send_event!(
                    request.context.events().crankshaft(),
                    CrankshaftEvent::TaskFailed {
                        id: crankshaft_id,
                        message: e.to_string(),
                    },
                );
            }

            result
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::EngineEvent;

    /// A job state for testing the monitor state.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum TestState {
        /// The job is pending.
        Pending,
        /// The job is running.
        Running,
        /// The job is done.
        Done,
    }

    impl fmt::Display for TestState {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{self:?}")
        }
    }

    impl JobStateKind for TestState {
        const SCHEDULER_NAME: &'static str = "Test";

        fn pending() -> Self {
            Self::Pending
        }

        fn is_running(self) -> bool {
            self == Self::Running
        }

        fn is_terminated(self) -> bool {
            self == Self::Done
        }
    }

    /// Creates the information for a terminated job.
    fn terminated(code: u8, reason: Option<&str>) -> TerminatedJob {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt as _;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt as _;

        #[cfg(unix)]
        let status = ExitStatus::from_raw((code as i32) << 8);
        #[cfg(windows)]
        let status = ExitStatus::from_raw(code as u32);

        let mut usage = TaskResourceUsage::default();
        usage.max_memory = Some(1024);
        TerminatedJob {
            completion: JobCompletion { code, status },
            usage,
            termination_reason: reason.map(str::to_string),
        }
    }

    /// Counts the `TaskStarted` events received.
    fn started_events(receiver: &mut tokio::sync::broadcast::Receiver<CrankshaftEvent>) -> usize {
        std::iter::from_fn(|| receiver.try_recv().ok())
            .filter(|event| matches!(event, CrankshaftEvent::TaskStarted { id: 7 }))
            .count()
    }

    /// Runs the given state transitions for a single job, returning the
    /// number of `TaskStarted` events sent.
    fn count_started_events(states: &[TestState]) -> usize {
        let events = Events::default().with_crankshaft(10);
        let mut receiver = events.subscribe_crankshaft().unwrap();
        let (completed, _completion) = oneshot::channel();
        let mut state = MonitorState::new();
        state.add_job(42, 7, "task", &events, completed);
        for new_state in states {
            state.transition(42, *new_state, || terminated(0, None));
        }
        started_events(&mut receiver)
    }

    #[test]
    fn job_names_include_the_prefix() {
        assert_eq!(format_job_name(None, "task"), "task");
        assert_eq!(format_job_name(Some("wf"), "task"), "wf-task");
    }

    #[test]
    fn started_events_are_sent_once_for_a_running_job() {
        use TestState::*;
        assert_eq!(count_started_events(&[Pending, Running, Running, Done]), 1);
    }

    #[test]
    fn started_events_are_synthesized_for_jobs_first_seen_terminated() {
        assert_eq!(count_started_events(&[TestState::Done]), 1);
    }

    #[test]
    fn started_events_are_sent_again_for_requeued_jobs() {
        use TestState::*;
        assert_eq!(count_started_events(&[Running, Pending, Running]), 2);
    }

    #[test]
    fn terminated_jobs_report_their_outcome() {
        let events = Events::default().with_engine(10).with_crankshaft(10);
        let mut engine = events.subscribe_engine().unwrap();
        let mut crankshaft = events.subscribe_crankshaft().unwrap();
        let (completed, mut completion) = oneshot::channel();
        let mut state = MonitorState::new();
        state.add_job(42, 7, "task", &events, completed);

        state.transition(42, TestState::Running, || unreachable!());
        state.transition(42, TestState::Done, || terminated(3, Some("TERM_TEST")));
        assert!(!state.contains_job(42));
        assert!(state.is_empty());

        let completion = completion.try_recv().unwrap().unwrap();
        assert_eq!(completion.code, 3);
        assert_eq!(completion.status.code(), Some(3));
        assert!(
            std::iter::from_fn(|| crankshaft.try_recv().ok()).any(|event| matches!(
                event,
                CrankshaftEvent::TaskResourceUsage { id: 7, usage } if usage.max_memory == Some(1024)
            ))
        );
        let EngineEvent::TaskTerminationReason { name, reason } = engine.try_recv().unwrap() else {
            panic!("expected a `TaskTerminationReason` event");
        };
        assert_eq!((name.as_str(), reason.as_str()), ("task", "TERM_TEST"));
    }

    #[test]
    fn hosts_observed_before_a_failure_are_reported() {
        let events = Events::default().with_engine(10);
        let mut receiver = events.subscribe_engine().unwrap();
        let (completed, mut completion) = oneshot::channel();
        let mut state = MonitorState::<TestState>::new();
        state.add_job(42, 7, "task", &events, completed);

        state.observe_hosts(42, "node01", |hosts| Some(vec![hosts.to_string()]));
        state.fail_job(42, anyhow!("bad state"));
        assert!(!state.contains_job(42));

        let EngineEvent::TaskHosts { name, hosts } = receiver.try_recv().unwrap() else {
            panic!("expected a `TaskHosts` event");
        };
        assert_eq!(name, "task");
        assert_eq!(hosts, ["node01"]);
        assert_eq!(
            completion.try_recv().unwrap().unwrap_err().to_string(),
            "bad state"
        );
    }

    #[test]
    fn unchanged_hosts_are_parsed_once() {
        let events = Events::default();
        let (completed, _completion) = oneshot::channel();
        let mut state = MonitorState::<TestState>::new();
        state.add_job(42, 7, "task", &events, completed);

        let mut parsed = 0;
        for hosts in ["bad", "bad", "node01", "bad"] {
            state.observe_hosts(42, hosts, |_| {
                parsed += 1;
                None
            });
        }
        assert_eq!(parsed, 3);
    }

    #[test]
    #[tracing_test::traced_test]
    fn duplicate_job_ids_are_warned_about() {
        let events = Events::default();
        let mut state = MonitorState::<TestState>::new();
        let (completed, _first) = oneshot::channel();
        state.add_job(42, 7, "task", &events, completed);
        assert!(!logs_contain("duplicate"));

        let (completed, _second) = oneshot::channel();
        state.add_job(42, 8, "task", &events, completed);
        assert!(logs_contain(
            "encountered duplicate Test job id `42`: tasks may not be monitored correctly"
        ));
    }
}
