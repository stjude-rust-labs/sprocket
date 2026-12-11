# Sprocket execution contract

Sprocket evaluates the workflow in its own process and sends task commands to one backend per run.
Changing the backend changes where commands run, how files reach them and which resources are
available. The guarantees below apply across all five backend types beginning with Sprocket 1.0,
under the [compatibility policy](COMPATIBILITY.md).

Before 1.0 these are qualification targets. Each reference environment still needs maintainer
approval. A passing test on one cluster does not establish support for another cluster's policies.

## Backend support matrix

The links in the first column open example `sprocket.toml` profiles. The platforms listed here
define the reference environments for qualification. Use Bash and the standard Unix utilities in the
host or container that runs the probe.

| Profile | Platform and prerequisites | Limits and differences |
| --- | --- | --- |
| [Local](tests/execution/profiles/local.toml) | Linux or macOS host with Bash | Runs as the invoking user without container isolation. Use trusted tasks only. CPU and memory govern scheduling, without hard process limits. |
| [Docker](tests/execution/profiles/docker.toml) | Linux with access to a Docker daemon, Linux images and host bind mounts | Default backend. Daemon capacity and mount visibility apply. A Swarm manager creates services. The reference profile uses a standalone daemon. |
| [Slurm + Apptainer](tests/execution/profiles/slurm_apptainer.toml) | Linux, Slurm 25.05.0+, `sbatch`, `sacct`, `scancel`, `scontrol`, shared storage and Apptainer 1.3.6+ | Partition limits come from configuration. The scheduler controls placement, accounting and queue time. |
| [LSF + Apptainer](tests/execution/profiles/lsf_apptainer.toml) | Linux, LSF 10.1.0+, `bsub`, `bjobs`, `bkill`, `bqueues`, shared storage and Apptainer 1.3.6+ | Queue limits come from configuration. The scheduler controls placement, accounting and queue time. |
| [TES](tests/execution/profiles/tes.toml) | Linux client, reachable HTTPS TES service, credentials and input/output storage accessible to both sides | The service controls admission, resource enforcement, polling results and retention. Local SIF images are unsupported. |

Slurm and LSF use Apptainer on compute nodes. Both profiles require access to the same input, image
cache and working paths from the submission and compute nodes. Test image acquisition and command
execution on each scheduler. Apptainer has no standalone backend type.

## Guarantees

The [scenario manifest](tests/execution/scenarios.toml) maps each guarantee to its
[qualification procedure](tests/execution/README.md). These guarantees cover observable behavior of
`sprocket run`. The server uses the same engine. The compatibility policy determines which server
interfaces are stable. Internal event ordering, database tables, attempt directory names, scheduler
latency and throughput are outside this contract.

### Backend selection

`run.backend` selects a name in `run.backends`. The name defaults to `default`. Only an empty
backend table with that default name selects Docker implicitly. A missing name, invalid
configuration or unavailable selected backend cannot redirect work to another backend. The run fails
if it cannot proceed. Trying another image in a WDL container list keeps the same backend.

### Lifecycle

A run can pass through queuing, analysis and execution. Its final outcome is `completed`, `failed`
or `canceled`. A managed run whose owner disappears can instead become `orphaned`. Remote work may
still be running in that case. Cancellation can report `canceling` while work drains.

A task attempt can initialize, localize inputs, wait for dispatch and run. A cache hit reports
`cached` without executing the command. An executed attempt may complete, fail, be canceled or be
preempted. A completed command can still have an unacceptable exit code or invalid outputs. Use the
run outcome to determine workflow success. A poll can miss intermediate states.

### Resource requirements

Sprocket evaluates CPU and memory requirements before dispatch. For known host, daemon, partition or
queue limits, `run.task.cpu_limit_behavior` and `run.task.memory_limit_behavior` default to `deny`.
An excessive request fails before dispatch. With `try_with_max`, Sprocket warns and uses the known
maximum. Without a configured scheduler limit the scheduler decides. TES forwards the request to the
service. A request does not guarantee a particular measured usage. GPU, FPGA and disk provisioning
depend on the backend and site.

### Cancellation

With `run.fail = "slow"` (the default), cancellation stops new work and lets executing tasks finish.
A second interrupt requests cancellation of executing tasks. With `"fast"` the first interrupt
requests that cancellation. Sprocket waits for cancellation to finish. Another interrupt during that
wait exits immediately and can leave processes, jobs or containers behind. A canceled run returns a
nonzero status. Remote termination can depend on scheduler or service availability.

### Retries

Attempt numbers start at zero. A task's retry requirement overrides `run.task.retries`. One
permitted retry allows at most two WDL attempts. `--disable-retries` overrides both settings.
Transport retries and backend resubmissions after preemption are separate from WDL retries.

### Call caching

Caching defaults to off. With `run.task.cache = "on"`, a matching eligible call can reuse a
successful result. The backend type participates in the key. A failed attempt cannot populate the
cache. `--no-call-cache` bypasses lookup and insertion for that run.

### Localization

A task can read supported input files and directories at the paths substituted into its command.
Sprocket stages remote inputs locally for Local, Docker and the schedulers. For TES it uploads local
inputs to configured storage and supplies remote URLs to the service. Input transfer failures
prevent a successful result. Host, container and storage paths can differ.

### Cleanup

On ordinary completion or handled cancellation, Sprocket releases its scheduling reservations and
waits for backend cleanup. Docker removes its containers or services by default. `cleanup = false`
retains them for diagnosis. Run artifacts and reusable caches persist. Scheduler records and TES
objects follow site retention policies. Forced termination can bypass cleanup.

### Logs

Executed commands expose separate standard output and standard error through WDL `stdout()` and
`stderr()`. TES stores them remotely. Live streaming and scheduler diagnostics vary by backend. The
CLI writes its own diagnostics to standard error.

### Outputs

A successful run returns zero and reports declared output values as JSON on standard output and in
`outputs.json`. Required outputs must exist and pass validation. Paths can be local or remote. A
failed run cannot publish its partial results as a successful result.

### Provenance

Sprocket records the selected backend name and type with the run. Backend details omit credentials.
When available, `metrics.json` associates calls with attempts, exit statuses, retries and cache
hits. Metrics collection is best effort. Missing usage data does not change the run outcome. See the
[run artifact policy](COMPATIBILITY.md#stable-interfaces).

### Failure propagation

An unacceptable exit code or evaluation failure that exhausts applicable retries fails the run and
prevents dependent calls from starting. Independent work already running follows the same `slow` or
`fast` policy as cancellation. The CLI returns a nonzero status and reports the error on standard
error.
