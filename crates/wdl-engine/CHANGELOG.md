# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## Unreleased

### Added

* Added `EngineEvent::TaskHosts`, sent by the LSF and Slurm backends with the host(s) running an
  attempt ([#1496](https://github.com/stjude-rust-labs/sprocket/pull/1496)).
* Added the `EngineEvent::TaskTerminationReason` event, sent by the LSF and Slurm Apptainer backends
  with the scheduler's reason for ending a task attempt
  ([#1492](https://github.com/stjude-rust-labs/sprocket/pull/1492)).

### Fixed

* Evaluating a task no longer panics when an optional `env` declaration (e.g. `env String? x`) has
  no value; the environment variable is now left unset
  ([#1547](https://github.com/stjude-rust-labs/sprocket/pull/1547)).
* Numeric operations on `Float` now check for resulting `NaN` and `+/-  infinity` values and treats
  it as an overflow; such values cannot be represented in WDL. Additionally, division by zero is now
  explicitly checked for `Float` ([#1542](https://github.com/stjude-rust-labs/sprocket/pull/1542)).
* Strong file digests now use a 4 MiB buffer per file to prevent memory spikes when hashing large
  files ([#541](https://github.com/stjude-rust-labs/sprocket/issues/541)).
* The LSF Apptainer backend's `TaskCompleted` event now reports exit codes 128 and 255 as those exit
  codes; before, it reported 128 as exit code 0 and 255 as a stopped process. The task's own exit
  code was not affected ([#1492](https://github.com/stjude-rust-labs/sprocket/pull/1492)).
* The LSF Apptainer backend reports exit code 1 for a job in the `EXIT` state whose exit code is
  missing or zero, instead of a successful exit
  ([#1492](https://github.com/stjude-rust-labs/sprocket/pull/1492)).
* The Slurm Apptainer backend no longer reports a job that Slurm ended with exit code `0:0` (such as
  on `TIMEOUT` or `NODE_FAIL`) as a successful exit; it uses the batch step's exit code, or exit
  code 1. It reports Slurm's out-of-memory marker (signal 125) as `SIGKILL`, and signal 127 or more
  as a normal exit, not a stopped process
  ([#1492](https://github.com/stjude-rust-labs/sprocket/pull/1492)).
* Fixed placeholders swallowing runtime errors that are unrelated to a `None` value. Inside a
  placeholder an operation that would error on a `None` operand, such as `opt!` or
  `select_first([opt])` when `opt` is unset, evaluates to `None` instead, and every other runtime
  error is reported rather than rendered as the empty string
  ([#1534](https://github.com/stjude-rust-labs/sprocket/pull/1534)).
* Fixed the call cache reusing a task's result when the container image resolved for the task, such
  as through a container image override, has changed; the container image sources resolved by the
  backend are now compared when a cache entry is checked.

## 0.22.0 - 2026-12-09

### Added

* Added WDL 1.4 support for the `preemptible` task hint and `task.preemptible` from
  [`openwdl/wdl#728`](https://github.com/openwdl/wdl/pull/728) and
  [`openwdl/wdl#811`](https://github.com/openwdl/wdl/pull/811)
  ([#1432](https://github.com/stjude-rust-labs/sprocket/pull/1432)).
* Added the WDL 1.4 `exists` function from
  [`openwdl/wdl#780`](https://github.com/openwdl/wdl/pull/780), which checks whether a local or
  remote file or directory exists ([#1386](https://github.com/stjude-rust-labs/sprocket/pull/1386)).
* Added evaluation of the WDL 1.4 postfix unwrap operator (`x!`) from
  [`openwdl/wdl#777`](https://github.com/openwdl/wdl/pull/777). Unwrapping `None` is an evaluation
  error ([#1379](https://github.com/stjude-rust-labs/sprocket/pull/1379)).
* Added runtime `String` to `Int`, `Float`, and `Boolean` coercions, per
  [`openwdl/wdl#797`](https://github.com/openwdl/wdl/pull/797). Leading and trailing whitespace is
  ignored and invalid values produce evaluation errors. Input validation reports invalid values
  eagerly ([#1243](https://github.com/stjude-rust-labs/sprocket/pull/1243)).
* Added evaluation of WDL 1.4 input and output `validation` blocks from
  [`openwdl/wdl#778`](https://github.com/openwdl/wdl/pull/778). Every clause is evaluated in source
  order; a clause's message is only evaluated when its condition is `false`, and evaluation errors
  are recorded as failures for that clause. All failures are reported in a single error. Input
  validation runs after inputs are evaluated and before any other task or workflow work. A task that
  fails input validation makes no execution attempt and is not retried. Task output validation runs
  after each successful execution and is retried, up to `max_retries`, with the new
  `RetryCause::OutputValidationFailed` cause; a result that fails output validation is never written
  to the call cache, and a cached result that fails it is re-executed. Setting the new
  `retry_on_validation_failure` requirement (default `true`) to `false` fails a task on its first
  output validation failure without affecting retries for unacceptable exit codes; its value is
  available as `task.retry_on_validation_failure` and `task.previous.retry_on_validation_failure`.
  Workflow output validation runs before the workflow's outputs are written
  ([#1429](https://github.com/stjude-rust-labs/sprocket/pull/1429)).

### Changed

* The TES backend now tracks preemptions cumulatively across all attempts of a task (including
  `max_retries` retries) when applying the `preemptible` hint across all WDL versions, including
  pre-1.4 documents ([#1432](https://github.com/stjude-rust-labs/sprocket/pull/1432)).
* Implemented the workflow `File` evaluation context from
  [`openwdl/wdl#788`](https://github.com/openwdl/wdl/pull/788) for all WDL versions. A relative
  `File` or `Directory` path in a workflow is now resolved, at the point of coercion, against the
  directory of the document that contains the expression. Call inputs are coerced in the calling
  workflow, so an imported task or workflow receives paths relative to the caller's document and not
  to its own document. A workflow `File` therefore interpolates as its resolved path. A workflow
  output may now be a document-relative path
  ([#1428](https://github.com/stjude-rust-labs/sprocket/pull/1428)).
* Documented and tested that task `File` outputs that share a parent directory remain in the same
  storage directory, as required by [`openwdl/wdl#796`](https://github.com/openwdl/wdl/pull/796).
  Backends that store the task working directory elsewhere, such as TES, must store it as a whole.
  Existing behavior already met this requirement
  ([#1393](https://github.com/stjude-rust-labs/sprocket/pull/1393)).
* `read_int`, `read_float`, and `read_boolean` now read the entire file and coerce its trimmed
  contents, per [`openwdl/wdl#797`](https://github.com/openwdl/wdl/pull/797)
  ([#1243](https://github.com/stjude-rust-labs/sprocket/pull/1243)).
* For tasks with an input `validation` block, `EngineEvent::TaskInitializing` for the first attempt
  (and any `EngineEvent::TaskLocalizing` event for inputs localized during input evaluation) is now
  emitted after the task's inputs are evaluated and validated
  ([#1429](https://github.com/stjude-rust-labs/sprocket/pull/1429)).
* The local backend runs each task in its own process group, so a terminal Ctrl+C reaches only
  Sprocket. On Unix, canceling a task kills its whole process group, including child processes
  ([#1411](https://github.com/stjude-rust-labs/sprocket/pull/1411)).

### Fixed

* Fixed the TES OAuth sign-in prompt scrolling off screen under log output; it now stays pinned to
  the bottom of the terminal until sign-in finishes
  ([#1523](https://github.com/stjude-rust-labs/sprocket/pull/1523)).
* Fixed the LSF backend monitor to query by set of job identifiers rather than using a tag prefix
  ([#1487](https://github.com/stjude-rust-labs/sprocket/pull/1487)).
* Fixed the Slurm and LSF Apptainer backends hanging silently when the image cache or scheduler is
  unresponsive (e.g., on CephFS): cached images are used without taking a file lock, images are
  pulled to a temporary file and atomically moved into the cache, file lock acquisition no longer
  blocks async runtime threads, `sacct`, `scancel`, `bjobs`, and `bkill` time out after five
  minutes, and warnings are emitted for slow lock acquisition and job submission
  ([#1394](https://github.com/stjude-rust-labs/sprocket/pull/1394)).
* Fixed call cache lookups and updates stalling on network file systems (e.g., CephFS) when many
  runs share a call cache: call cache entries are now written to a temporary file and atomically
  renamed into place, and are read without taking a file lock
  ([#1394](https://github.com/stjude-rust-labs/sprocket/pull/1394)).
* The Slurm and LSF Apptainer backends remove partially pulled images older than one day from the
  image cache at startup ([#1394](https://github.com/stjude-rust-labs/sprocket/pull/1394)).
* Fixed the parent of a remote document URL losing its trailing slash. The bug caused relative paths
  to resolve against the wrong directory
  ([#1428](https://github.com/stjude-rust-labs/sprocket/pull/1428)).
* Failed coercions of enum choice values, `if` expression branches, array and map literal elements,
  and object or struct members to `Map` keys now produce errors instead of panics
  ([#1243](https://github.com/stjude-rust-labs/sprocket/pull/1243)).
* Values of declarations promoted out of conditional statements are now coerced to the common type
  of the declarations across all clauses
  ([#1243](https://github.com/stjude-rust-labs/sprocket/pull/1243)).
* TES tasks with the cgroup usage fallback no longer request `/mnt/task/usage` as a volume as well
  as a directory output. Servers that mount both, such as Planetary, created pods with duplicate
  mount paths, and the tasks failed to start
  ([#1424](https://github.com/stjude-rust-labs/sprocket/pull/1424)).
* The cgroup usage fallback now reports the counters that are available. Before, a task container
  without `memory.peak` or `cpu.stat` reported no usage at all
  ([#1462](https://github.com/stjude-rust-labs/sprocket/pull/1462)).
* TES tasks with the cgroup usage fallback now find the usage recording on servers that upload
  directory outputs by appending entry names to the output URL. The output URL no longer ends in
  `/`, which made those servers write the recording to a path with an empty segment
  ([#1462](https://github.com/stjude-rust-labs/sprocket/pull/1462)).

## 0.21.1 - 2026-11-18

### Security Fix

* Fixed host-side shell injection through task environment values, input mount paths, and local
  container image paths in the Slurm and LSF Apptainer/Singularity backends. Mount paths containing
  commas or quotes are now CSV-encoded before shell quoting. NUL-containing arguments and
  environment values are rejected
  ([GHSA-rhmr-gc89-f7vj](https://github.com/stjude-rust-labs/sprocket/security/advisories/GHSA-rhmr-gc89-f7vj)).

### Changed

* Each `ApptainerConfig::extra_args` entry is now passed as one literal argument, without shell
  expansion or splitting. Configurations that relied on shell splitting must use separate entries
  for each argument.

## 0.21.0 - 2026-11-18

### Added

* Added the `backends.<name>.resource_usage_interval` Docker configuration option for sampling task
  memory and CPU usage. Local containers are sampled every second by default; set the interval to
  `0` to disable sampling. Docker Swarm sampling is unsupported
  ([#1259](https://github.com/stjude-rust-labs/sprocket/pull/1259)).
* The LSF and Slurm backends report task resource utilization through Crankshaft's cumulative
  `TaskResourceUsage` event. LSF sources measurements from `bjobs`; Slurm uses `sacct`
  ([#1259](https://github.com/stjude-rust-labs/sprocket/pull/1259)).
* `TaskConstraintsSnapshot` now records the resolved retry policy and curated hints (`max_retries`,
  `preemptible`, `max_cpu`, and `max_memory`) alongside the constraints
  ([#1261](https://github.com/stjude-rust-labs/sprocket/pull/1261)).
* `EngineEvent` gained a `TaskDiskUsage` event reporting the disk space used by an execution
  attempt's work directory, measured by the engine at the attempt's termination when the work
  directory is on a local file system. This complements the scheduler-observed measurements a
  backend may report through Crankshaft's `TaskResourceUsage` event
  ([#1261](https://github.com/stjude-rust-labs/sprocket/pull/1261)).
* `EngineEvent` gained a `TaskSubmitted` event. The LSF and Slurm backends send it with the job ID
  once the scheduler accepts a job
  ([#1407](https://github.com/stjude-rust-labs/sprocket/pull/1407)).
* LSF and Slurm job scripts now write the Apptainer exit code to an `apptainer_exit_code` file in
  the attempt folder ([#1407](https://github.com/stjude-rust-labs/sprocket/pull/1407)).
* The TES backend now writes the task's outputs location to a `tes_outputs` file in the attempt
  folder ([#1407](https://github.com/stjude-rust-labs/sprocket/pull/1407)).
* Docker Swarm services and TES tasks collect backend-owned cgroup-v2 fallback recordings. Native
  usage takes priority; fallback requires task-scoped, readable `cpu.stat` and `memory.peak`
  counters. Cgroup memory includes page cache and differs from native RSS and Docker sampled
  working-set memory. Recordings are outside the work directory and do not affect call-cache keys.
  Set the backend-specific `cgroup_usage = false` to disable the `/bin/sh` wrapper and usage
  storage; Docker's `resource_usage_interval` only controls local container sampling
  ([#1262](https://github.com/stjude-rust-labs/sprocket/pull/1262)).
* Added the `backends.<name>.resource_usage_metadata` TES configuration option. When enabled, tasks
  are polled with the `BASIC` view and supported top-level `TaskLog.metadata` resource usage values
  are reported through Crankshaft's `TaskResourceUsage` event. The TES server defines each value's
  semantics. Planetary reports sampled Kubernetes working-set memory and cumulative CPU time
  ([#1263](https://github.com/stjude-rust-labs/sprocket/pull/1263)).

### Changed

* The configuration settings `http.cache_dir`, `task.cache_dir` and the `image_cache_dir` of
  LSF/Slurm backends are now relative to the output directory instead of being user-wide cache
  locations; the previous `system` value is deprecated
  ([#1372](https://github.com/stjude-rust-labs/sprocket/pull/1372)).
* In WDL 1.1 and later, `read_int` and `read_float` accept an optional `+` or `-` sign followed by
  any form accepted for an `Int` (or, for `read_float`, `Int` or `Float`) literal, including
  hexadecimal, octal, and binary forms, and reject legacy octal forms (e.g. `0755`) and non-finite
  values, per [`openwdl/wdl#791`](https://github.com/openwdl/wdl/pull/791). WDL 1.0 behavior is
  unchanged ([#1380](https://github.com/stjude-rust-labs/sprocket/pull/1380)).

### Fixed

* `read_json` now rejects files with trailing content after the JSON value
  ([#1380](https://github.com/stjude-rust-labs/sprocket/pull/1380)).
* The `%` operator now follows the truncating remainder semantics from
  [`openwdl/wdl#789`](https://github.com/openwdl/wdl/pull/789): a `Float` remainder with a
  right-hand operand equal to zero, including negative zero, is an error instead of `NaN`, and `Int`
  remainders evaluate to their exact result, so the remainder of the minimum `Int` value by `-1` is
  `0` instead of an overflow error
  ([#1384](https://github.com/stjude-rust-labs/sprocket/pull/1384)).

### Dependencies

* Updated `cloud-copy` to `0.13.0`
  ([#1409](https://github.com/stjude-rust-labs/sprocket/pull/1409)).

## 0.20.0 - 2026-10-29

### Added

* Added `storage.s3.endpoint` configuration setting for allowing custom S3 endpoints other than AWS
  ([#1335](https://github.com/stjude-rust-labs/sprocket/pull/1335)).
* Added the WDL 1.4 `list` function from
  [`openwdl/wdl#800`](https://github.com/openwdl/wdl/pull/800), returning a pair of file and
  directory arrays with optional recursion, symlink inclusion, and basename glob filtering. WDL 1.4
  documents accept a broken symbolic link as a `File` value when it is evaluated, because `list`
  returns broken links as files ([#1198](https://github.com/stjude-rust-labs/sprocket/pull/1198)).

### Changed

* Call cache lookup now occurs on each retry of a task's execution
  ([#1326](https://github.com/stjude-rust-labs/sprocket/pull/1326)).
* Replaced `Events::new` method with builders for each specific events channel
  ([#1303](https://github.com/stjude-rust-labs/sprocket/pull/1303)).
* The non-exhaustive `EngineEvent` enum now reports execution metrics: `TaskInitializing` carries
  the 0-based attempt number; `TaskExecuting` carries a non-exhaustive, serializable
  `TaskConstraintsSnapshot` of the resolved resource constraints, including the full container URI;
  and `TaskRetrying` links a failed execution to its successor with a `RetryCause`. The TES backend
  reports internal preemption resubmissions through `TaskRetrying` and executes each under a derived
  `{name}~{n}` task name. Consumers should treat that suffix as a resubmission of the same logical
  attempt. Backends that rename an execution return an optional final execution-name override. The
  evaluator uses that override so any later retry links from the execution that actually failed; for
  example, a failed TES resubmission links `base~1` to the next evaluator attempt rather than
  linking `base` twice ([#1255](https://github.com/stjude-rust-labs/sprocket/pull/1255)).
* `Evaluator::evaluate_workflow` now requires the defining workflow name and evaluates that workflow
  explicitly. This breaking API change also enables WDL 1.4 workflows to call other workflows in the
  same document ([openwdl/wdl#798](https://github.com/openwdl/wdl/pull/798)).

### Fixed

* Call identifiers — and the task names minted from them — are now qualified by their call path
  relative to the root workflow, so a call inside a subworkflow no longer shares an identifier with
  a same-named call elsewhere (e.g. a `call t` made through `call other.sub` is now identified as
  `other-sub--t` rather than `t`). Path levels are joined by `--`, which cannot occur within a
  single call's identifier. Top-level call identifiers are unchanged. The run directory layout,
  which nests by call alias, and call caching, which is keyed by task definition rather than call
  site, are both unaffected ([#1255](https://github.com/stjude-rust-labs/sprocket/pull/1255)).

## 0.19.0 - 2026-10-07

### Added

* Implemented OAuth authorization for the TES backend, using the `oauth` auth type
  ([#1275](https://github.com/stjude-rust-labs/sprocket/pull/1275)).
* `BuilderError::severity()` ([#1234](https://github.com/stjude-rust-labs/sprocket/pull/1234)).
* `BuilderError::UnknownKey` ([#1234](https://github.com/stjude-rust-labs/sprocket/pull/1234)).

#### Changed

* The `url` configuration setting for the TES backend has been renamed to `service`, which is now
  required ([#1275](https://github.com/stjude-rust-labs/sprocket/pull/1275)).
* The `inputs` and `outputs` configuration settings for the TES backend are now required
  ([#1275](https://github.com/stjude-rust-labs/sprocket/pull/1275)).
* The default TES polling interval has changed from 1 second to 30 seconds
  ([#1275](https://github.com/stjude-rust-labs/sprocket/pull/1275)).
* `ConfigBuilder::try_build()` now returns the parsed config and any warnings produced during the
  parse ([#1234](https://github.com/stjude-rust-labs/sprocket/pull/1234)).

#### Fixed

* Non-optional enum choices now coerce at runtime to the matching optional enum type, allowing
  optional task inputs with defaults to be overridden at call sites
  ([#1241](https://github.com/stjude-rust-labs/sprocket/issues/1241)).

## 0.18.0 - 2026-09-16

### Changed

* Various internal caches are now have configurable LRU capacities and are evaluation specific
  rather than scoped to the process or engine
  ([#1178](https://github.com/stjude-rust-labs/sprocket/pull/1178)).
* `WorkflowInputs::join_paths()` now requires the defining `Document` and `path` must now be
  `Send + Sync` ([#1231](https://github.com/stjude-rust-labs/sprocket/pull/1231)).
* `TaskInputs::join_paths()` now takes a `TaskRef`
  ([#1231](https://github.com/stjude-rust-labs/sprocket/pull/1231)).

#### Fixed

* The Docker backend now hands a task's work directory back to the user performing evaluation after
  a canceled or failed task, not only a completed one
  ([#1145](https://github.com/stjude-rust-labs/sprocket/pull/1145)).
* Fixed "permission denied" errors when evaluating tasks under rootless Docker
  ([#1179](https://github.com/stjude-rust-labs/sprocket/pull/1179)).

## 0.17.3 - 2026-08-27

## 0.17.2 - 2026-08-26

### Added

* Introduced the `Engine` type which stores a shared reference to the task execution backend and
  file transferer. Configuration for backend and file transfers are now shared between all
  evaluations in the same process, specifically for the server and test commands
  ([#1148](https://github.com/stjude-rust-labs/sprocket/pull/1148)).
* Added a shared user-specific image cache for the apptainer-based backends. SIF files are now
  reused between runs. NOTE: a cache entry for a mutable tag (e.g. `latest`) is not updated if
  already present in the cache; avoid using mutated tag references in your WDL tasks.
  ([#1148](https://github.com/stjude-rust-labs/sprocket/pull/1148)).
* Added support for the `ImagePull{Started, Failed, Finished}` `crankshaft` events
  ([#1117](https://github.com/stjude-rust-labs/sprocket/pull/1117)).

#### Changed

* `EngineEvent` now emits `TaskInitializing` before an execution attempt and `TaskLocalizing` before
  it transfers inputs; both events identify the attempt by its unique name.
  `ReusedCachedExecutionResult` now includes that name, and `ExecuteTaskRequest::id` has been
  renamed to `name` so backends report the same identifier
  ([#1093](https://github.com/stjude-rust-labs/sprocket/pull/1093)).

#### Fixed

* Fixed the enum choice value cache to be keyed by document URI; this prevents an enum with the same
  index and choice index from overwriting a cache entry from another document
  ([#1148](https://github.com/stjude-rust-labs/sprocket/pull/1148)).
* Call cache entries for commands that reference temporary files created by a call to a `write_*`
  stdlib function will no longer be ignored due to a mismatch between the evaluated command and the
  cached evaluated command.
  NOTE: this fix will invalidate all existing call cache entries ([#1103](https://github.com/stjude-rust-labs/sprocket/pull/1103)).
* `WorkflowInputs` serialization no longer drops call-nested inputs. Previously, the `Serialize`
  impl silently discarded per-call inputs (including task input overrides, requirements, and hints
  for calls inside a workflow) due to a variable-shadowing bug in the calls-iteration loop
  ([#1070](https://github.com/stjude-rust-labs/sprocket/pull/1070)).
* The Docker backend now explains bind mount failures that name a path which is present on the host.
  Docker resolves bind mounts through the daemon's view of the filesystem, so a work directory the
  engine had just created was reported as not existing whenever it fell outside the shared folders,
  or its directory tree had been deleted and recreated while the daemon held a cached view of it
  ([#1094](https://github.com/stjude-rust-labs/sprocket/pull/1094)).
* `Directory` -> `String` coercions will no longer preserve trailing slashes
  ([#1107](https://github.com/stjude-rust-labs/sprocket/pull/1107)).
* LSF workflows now survive `bjobs` query failures and retry at the next monitor interval instead of
  failing every monitored task ([#1120](https://github.com/stjude-rust-labs/sprocket/pull/1120)).

## 0.17.1 - 2026-08-05

### Added

* The LSF and Slurm backends now write files to the attempt directory recording the command used to
  queue the task and the resulting job identifiers
  ([#1057](https://github.com/stjude-rust-labs/sprocket/pull/1057)).

#### Fixed

* The execution backend is now considered for the call cache key derivation, which prevents
  unexpected behavior when switching executing backends. NOTE: this fix will cause existing call
  cache entries to be ignored ([#1039](https://github.com/stjude-rust-labs/sprocket/pull/1039)).
* WDL 1.0 `runtime` resource requirements such as `cpu` are again enforced and passed to execution
  backends ([#1027](https://github.com/stjude-rust-labs/sprocket/pull/1027)).

## 0.17.0 - 2026-07-15

### Added

* Added a `strongish` content digest mode (`run.task.digests = "strongish"`) that hashes file size,
  last modified time, and the first 10 MiB of a file's contents; this is an intermediate strategy
  between `weak` and `strong`, similar to Cromwell's `fingerprint` call caching strategy
  ([#978](https://github.com/stjude-rust-labs/sprocket/pull/978)).

#### Changed

* Input type-mismatch errors now include a hint when a scalar input (e.g., `File`) was given an
  array value, explaining that this commonly happens when a key is repeated on the command line or
  when an unquoted shell glob expands to more than one value
  ([#998](https://github.com/stjude-rust-labs/sprocket/pull/998)).

## 0.16.0 - 2026-06-26

### Added

* Added dynamic `bsub` arguments to the LSF backend
  ([#940](https://github.com/stjude-rust-labs/sprocket/pull/940)).
* Added dynamic `sbatch` arguments to the Slurm backend
  ([#940](https://github.com/stjude-rust-labs/sprocket/pull/940)).
* Added `run.http.hash_algorithm` to configure input upload content digest algorithm to use (use
  `none` to disable, defaults to `sha256`)
  ([#954](https://github.com/stjude-rust-labs/sprocket/pull/954)).
* Added `ConfigBuilder` type for merging engine configurations together
  ([#918](https://github.com/stjude-rust-labs/sprocket/pull/918)).

#### Changed

* Apptainer settings for the LSF and Slurm backends have moved into an `apptainer` sub-collection,
  and `extra_apptainer_exec_args` has been renamed to `apptainer.extra_args`
  ([#940](https://github.com/stjude-rust-labs/sprocket/pull/940)).
* LSF backend setting `extra_bsub_args` has been renamed to `bsub.args`
  ([#940](https://github.com/stjude-rust-labs/sprocket/pull/940)).
* Slurm backend setting `extra_sbatch_args` has been renamed to `sbatch.args`
  ([#940](https://github.com/stjude-rust-labs/sprocket/pull/940)).
* Renamed enum terminology from `variant` to `choice`
  ([#638](https://github.com/stjude-rust-labs/sprocket/pull/638)).
* Moved from `toml` to `toml-spanner` for TOML serialization
  ([#918](https://github.com/stjude-rust-labs/sprocket/pull/918)).

#### Fixed

* Fixed an issue where a task could not output a `Directory` value that was a subpath of a
  `Directory` input ([#933](https://github.com/stjude-rust-labs/sprocket/pull/933)).

#### Dependencies

* Updated to `cloud-copy` 0.9.0 for a number of fixes
  ([#954](https://github.com/stjude-rust-labs/sprocket/pull/954)).

## 0.15.0 - 2026-06-03

### Added

* Added `CancellationContext::child()` to create dependent cancellation contexts
  ([#891](https://github.com/stjude-rust-labs/sprocket/pull/891)).

#### Fixed

* Fixed shared lock acquisition to reopen new lock files read-only before locking
  ([#869](https://github.com/stjude-rust-labs/sprocket/pull/869)).

#### Dependencies

* Bumped `cloud-copy` to `0.8.0`, which adds support for downloading files using multiple parallel
  streams ([#909](https://github.com/stjude-rust-labs/sprocket/pull/909)).

## 0.14.0 - 2026-05-14

## 0.13.2 - 2026-04-22

### Changed

* `TaskInputs::join_paths` and `WorkflowInputs::join_paths` now accept a per-key slice of origins
  (`&[EvaluationPath]`) instead of a single reference, enabling per-element path resolution for
  array inputs ([#820](https://github.com/stjude-rust-labs/sprocket/pull/820)).
* `TaskInputs::set_path_value` and `WorkflowInputs::set_path_value` now auto-wrap scalar values into
  single-element arrays when the expected WDL type is `Array[T]`
  ([#820](https://github.com/stjude-rust-labs/sprocket/pull/820)).

#### Fixed

* When a task's `container` requirement is an array, each candidate is now tried in order until one
  pulls successfully instead of silently using only the first entry
  ([#698](https://github.com/stjude-rust-labs/sprocket/pull/698)).
* Optional-to-default input coercion in `check_input_type` is no longer gated behind WDL 1.2+
  ([#814](https://github.com/stjude-rust-labs/sprocket/pull/814)).

## 0.13.1 - 2026-04-02

### Fixed

* Lazy cancellation (first ctrl+c in Slow mode) now preserves evaluation results for in-flight tasks
  instead of discarding them as `Canceled`
  ([#744](https://github.com/stjude-rust-labs/sprocket/pull/744)).

#### Changed

* If only one backend is configured in `backends` and it's name is not `"default"`, it must be
  explicitly selected by setting `backend` to the appropriate name
  ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).
* Type mismatch diagnostics now distinguish between custom types and references to custom types
  ([#757](https://github.com/stjude-rust-labs/sprocket/pull/757)).

## 0.13.0 - 2026-03-12

### Changed

* Changed how defaults for many `Config` entries are serialized and deserialized; non-default config
  value serialization is unchanged ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).
* The Slurm (with Apptainer) backend now uses `sbatch` to queue new jobs without waiting; instead a
  monitor now periodically checks job status with `sacct`
  ([#654](https://github.com/stjude-rust-labs/sprocket/pull/654)).
* Removed support for constructing `Map` values with optional key types
  ([#645](https://github.com/stjude-rust-labs/sprocket/pull/645)).

#### Fixed

* Fixed erroneous trimming of container extensions
  ([#690](https://github.com/stjude-rust-labs/sprocket/pull/690)).
* Fixed a regression caused by PR 621 where remapping symlinks in a work directory would invalidate
  the task's call cache entry ([#685](https://github.com/stjude-rust-labs/sprocket/pull/685)).
* Removed duplicate DEBUG log message from the LSF backend
  ([#629](https://github.com/stjude-rust-labs/sprocket/pull/629)).

## 0.12.1 - 2026-02-12

### Fixed

* Corrected the location for `output.log` to be in the related run directory instead of the
  top-level output directory ([#626](https://github.com/stjude-rust-labs/sprocket/pull/626)).

## 0.12.0 - 02-11-2026

### Added

* Added a configurable prefix for LSF job names and ensured the byte-length limit matches LSF's
  behavior ([#362](https://github.com/stjude-rust-labs/sprocket/issues/362)).

#### Fixed

* Fix an incorrect remapping of guest symlinks when the input was a remote URL
  ([#621](https://github.com/stjude-rust-labs/sprocket/pull/621)).
* Fix an issue where remote directory digesting included double slashes in entry URLs
  ([#603](https://github.com/stjude-rust-labs/sprocket/pull/603)).
* Automatically remap symbolic links created by tasks that use guest paths to their corresponding
  host paths ([#585](https://github.com/stjude-rust-labs/sprocket/pull/585)).
* Fixed the `size` function not performing guest-to-host path translation for `String` arguments
  ([#576](https://github.com/stjude-rust-labs/sprocket/pull/576)).
* Fixed an issue where task requirements and hints sources from an inputs file were not being
  respected ([#543](https://github.com/stjude-rust-labs/sprocket/pull/543)).
* Fixed a spec issue where nested task requirements and hints could not be set from inputs unless
  the the calling workflow allowed nested inputs
  ([#543](https://github.com/stjude-rust-labs/sprocket/pull/543)).
* Fixed an issue with call caching not working when a directory being cached contained a broken
  symlink ([#549](https://github.com/stjude-rust-labs/sprocket/pull/549)).
* Fixed the `glob` function not properly resolving symlinks to files
  ([#549](https://github.com/stjude-rust-labs/sprocket/pull/549)).

#### Changed

* Refactored LSF backend to more efficiently track LSF jobs
  ([#562](https://github.com/stjude-rust-labs/sprocket/pull/562)).
* Refactored how task execution backends are passed data relating to the tasks to execute
  ([#552](https://github.com/stjude-rust-labs/sprocket/pull/552)).

## 0.11.1 - 01-12-2026

### Fixed

* Fixed an issue with Docker memory and cpu clamping being erroneously excluded
  ([#536](https://github.com/stjude-rust-labs/sprocket/pull/536)).

## 0.11.0 - 01-12-2026

### Added

* Added support for multiple container protocols: `docker://`, `library://`, `oras://`, and
  `file://` for local `.sif` files ([#529](https://github.com/stjude-rust-labs/sprocket/pull/529)).
  Protocol support varies by backend (see documentation for details).
* Added support for `disks` requirement mount points in the Docker backend
  ([#527](https://github.com/stjude-rust-labs/sprocket/pull/528)). The mount points are created as
  volumes but size constraints cannot be enforced.
* Added setting for controlling content digests; supported values are `strong` for full
  cryptographic hashing of file content and `weak` to digest based solely off file metadata
  ([#503](https://github.com/stjude-rust-labs/sprocket/pull/503)).
* Added runtime support for WDL enumerations in preparation for WDL v1.3
  ([#445](https://github.com/stjude-rust-labs/sprocket/pull/445)).
* Added `value()` standard library function to extract underlying values from enums
  ([#445](https://github.com/stjude-rust-labs/sprocket/pull/445)).

#### Changed

* Reduced public surface of the wdl-engine crate and cleaned up some code internals
  ([#510](https://github.com/stjude-rust-labs/sprocket/pull/510)).
* Changed the `sub()` function to use POSIX ERE/`sed`-style backreferences (`\1`-`\9`) instead of
  Rust regex syntax (`$1`-`$9`) per the WDL spec
  ([#518](https://github.com/stjude-rust-labs/sprocket/issues/518),
  [#522](https://github.com/stjude-rust-labs/sprocket/pull/522)).
* Added shared validation for task runtime and hint numeric settings (memory, max_memory,
  max_retries, preemptible), rejecting invalid or negative values earlier
  ([#485](https://github.com/stjude-rust-labs/sprocket/pull/485)).
* Changed `join_paths` to take a `Directory` instead of `File` as the first argument and return
  `String` instead of `File` per WDL v1.2.1
  ([#519](https://github.com/stjude-rust-labs/sprocket/issues/519),
  [#523](https://github.com/stjude-rust-labs/sprocket/pull/523)).

#### Fixed

* Cached enum variant values at the Evaluator level to avoid redundant AST lookups and parsing,
  improving performance for workflows with heavy enum usage
  ([#511](https://github.com/stjude-rust-labs/sprocket/pull/511)).
* Fixed enum variant serialization in command placeholders
  ([#534](https://github.com/stjude-rust-labs/sprocket/pull/534)).
* Fixed `write_json` not translating host paths to guest paths
  ([#530](https://github.com/stjude-rust-labs/sprocket/pull/530)).
* Fixed `select_first` to return the default value when the array is empty
  ([#520](https://github.com/stjude-rust-labs/sprocket/issues/520),
  [#525](https://github.com/stjude-rust-labs/sprocket/pull/525)).
* Fixed evaluation of literal `input`, `output`, and `hints` expressions to return the correct
  hidden value types; also fixed clamping of `max_cpu` and `max_memory` hints in the Docker backend
  ([#521](https://github.com/stjude-rust-labs/sprocket/pull/521)).
* Fixed a missing check for empty arrays in the evaluation of scatter statements
  ([#504](https://github.com/stjude-rust-labs/sprocket/pull/504)).
* Fixed authentication issue for cloud storage URLs by moving implementations into the `cloud-copy`
  crate ([#490](https://github.com/stjude-rust-labs/sprocket/pull/490)).
* Cache file digests that are calculated during local directory digest calculation. Note: this
  change will bust existing local cache entries
  ([#488](https://github.com/stjude-rust-labs/sprocket/pull/488)).

## 0.10.0 - 11-21-2025

### Added

* Added call caching configuration to `TaskConfig`
  ([#461](https://github.com/stjude-rust-labs/sprocket/pull/461)).
* Implemented support for [call caching](https://github.com/stjude-rust-labs/rfcs/pull/2) in
  `TaskEvaluator` ([#461](https://github.com/stjude-rust-labs/sprocket/pull/461)).
* Added a new `fail` configuration option for controlling the default failure mode of the engine
  ([#444](https://github.com/stjude-rust-labs/sprocket/pull/444)).
* Added the `split` standard library function in preparation for WDL v1.3
  ([#424](https://github.com/stjude-rust-labs/sprocket/pull/424)).
* Added support for `else if` and `else` clauses in conditional statements (in support of WDL v1.3)
  ([#411](https://github.com/stjude-rust-labs/sprocket/pull/411)).
* Added shell expansion to the `apptainer_images_dir` config option, though this is an interim
  workaround for HPC path awkwardness pending the removal of this option entirely in the future
  ([#435](https://github.com/stjude-rust-labs/sprocket/pull/435)).
* Added experimental Slurm + Apptainer backend
  ([#436](https://github.com/stjude-rust-labs/sprocket/pull/436)).
* Introduced pre-evaluation task type for all pre-evaluation contexts (task requirements, task
  hints, and task runtime sections) and expanded support of `task.previous` for post-evaluation
  sections in WDL v1.3 ([#432](https://github.com/stjude-rust-labs/sprocket/pull/432)).
* Added GPU support to the Docker backend
  ([#439](https://github.com/stjude-rust-labs/sprocket/pull/439)).

#### Changed

* Azure Storage authentication configuration has been changed to use shared key authentication
  rather than explicit SAS token authentication; SAS token authentication can still be used by
  directly adding the query parameters to any input URLs
  ([#454](https://github.com/stjude-rust-labs/sprocket/pull/454)).
* Changed how cancellation is supported by the engine; the engine can now wait for executing tasks
  to complete before canceling them (slow failure mode) or immediately cancel the executing tasks
  (fast failure mode) ([#444](https://github.com/stjude-rust-labs/sprocket/pull/444)).
* Added optional CPU and memory limits to the queue definitions in the LSF + Apptainer backend
  configuration. This is a breaking change for previous LSF configurations, as the queues are now a
  struct with a required `name` string field, rather than just a bare string
  ([#429](https://github.com/stjude-rust-labs/sprocket/pull/429)).
* Changed a number of types in the public interface in preparation for a larger refactoring
  ([#460](https://github.com/stjude-rust-labs/sprocket/pull/460)).
* Introduced a unified `TopLevelEvaluator` type as a common context for task and workflow
  evaluations ([#463](https://github.com/stjude-rust-labs/sprocket/pull/463)).
* Apptainer-based backends now store converted container images within each run directory, rather
  than in a user-specified directory
  ([#463](https://github.com/stjude-rust-labs/sprocket/pull/463)).

#### Fixed

* Improved the portability of generated Apptainer scripts
  ([#442](https://github.com/stjude-rust-labs/sprocket/pull/442)).
* Fixed the handling of unusual filenames in generated Apptainer scripts
  ([#459](https://github.com/stjude-rust-labs/sprocket/pull/459)).

#### Removed

* Removed the `codespan` cargo feature in favor of enabling codespan reporting always
  ([#462](https://github.com/stjude-rust-labs/sprocket/pull/462)).

## 0.9.0 - 10-14-2025

### Added

* Added support for calling `glob` with a remote working directory
  ([#416](https://github.com/stjude-rust-labs/sprocket/pull/416)).
* Added `retries` configuration setting for the TES backend
  ([#408](https://github.com/stjude-rust-labs/sprocket/pull/408)).
* Added support for passing `None` for non-optional inputs with default expressions in WDL 1.2 call
  statements ([#356](https://github.com/stjude-rust-labs/sprocket/pull/356)).
* Added experimental LSF + Apptainer backend
  ([#182](https://github.com/stjude-rust-labs/sprocket/pull/182),
  [#372](https://github.com/stjude-rust-labs/sprocket/pull/372),
  [#378](https://github.com/stjude-rust-labs/sprocket/pull/378),
  [#379](https://github.com/stjude-rust-labs/sprocket/pull/379),
  [#404](https://github.com/stjude-rust-labs/sprocket/pull/404))

#### Fixed

* Fixed checking for existence of `File` and `Directory` values that are remote URLs
  ([#416](https://github.com/stjude-rust-labs/sprocket/pull/416)).
* Fixed a panic that can occur when showing debug output with the TES backend
  ([#397](https://github.com/stjude-rust-labs/sprocket/pull/397)).
* Make linking to download cache files more likely by using a tmp directory in the cache
  ([#393](https://github.com/stjude-rust-labs/sprocket/pull/393)).

## 0.8.1 - 09-17-2025

### Fixed

* Fixed incorrect assertion for the TES backend
  ([#606](https://github.com/stjude-rust-labs/wdl/pull/606)).
* Fixed permissions issue in the Docker backend when a container runs with a different user
  ([#605](https://github.com/stjude-rust-labs/wdl/pull/605)).

## 0.8.0 - 09-15-2025

### Added

* Added support for uploading inputs to the TES backend
  ([#599](https://github.com/stjude-rust-labs/wdl/pull/599)).
* Implemented coercion between `Map` <-> `Object`/`Struct` where the map key type <-> `String`
  ([#586](https://github.com/stjude-rust-labs/wdl/pull/586)).

#### Changed

* Replaced remote file downloading with using `cloud-copy`
  ([#599](https://github.com/stjude-rust-labs/wdl/pull/599)).
* Changed how inputs are evaluated to prevent host paths from being observed in evaluated command
  sections ([#589](https://github.com/stjude-rust-labs/wdl/pull/589)).
* Removed evaluation progress callbacks in favor of Crankshaft events channel
  ([#583](https://github.com/stjude-rust-labs/wdl/pull/583)).

#### Fixed

* Use `IndexMap` for stable serialization of `Config`
  ([#602](https://github.com/stjude-rust-labs/wdl/pull/602)).
* Fixed deserialization of `Object` to no longer require keys be WDL identifiers
  ([#586](https://github.com/stjude-rust-labs/wdl/pull/586)).
* Fixed a panic caused by an incorrect type calculation of non-empty array literals
  ([#585](https://github.com/stjude-rust-labs/wdl/pull/585)).
* Fixed incorrect common type calculations from `None` values
  ([#584](https://github.com/stjude-rust-labs/wdl/pull/584)).

## 0.7.0 - 08-13-2025

### Added

* Added an experimental config flag to support golden testing that reduces environment-specific
  output ([#553](https://github.com/stjude-rust-labs/wdl/pull/553)).

#### Fixed

* Removed mistaken `-C` argument to `bash` invocations
  ([#558](https://github.com/stjude-rust-labs/wdl/pull/558)).

## 0.6.0 - 07-31-2025

### Added

* Added `cpu_limit_behavior` and `memory_limit_behavior` options to task execution configuration
  ([#543](https://github.com/stjude-rust-labs/wdl/pull/543))
* Serialize `Pair` as `Object` for execution-level `inputs.json` and `outputs.json`
  ([#538](https://github.com/stjude-rust-labs/wdl/pull/538)).

#### Changed

* `wdl-engine::Inputs` supplied via dotted path notation (i.e. user inputs from input files and
  command line arguments) can be implicitly converted to WDL strings if that is what the task or
  workflow input expects ([#544](https://github.com/stjude-rust-labs/wdl/pull/544)).

#### Fixed

* Fixed a failure to clean input file and directory paths
  ([#537](https://github.com/stjude-rust-labs/wdl/pull/537)).
* Fixed a panic that may occur in array and map literal evaluation
  ([#529](https://github.com/stjude-rust-labs/wdl/pull/529)).

## 0.5.0 - 07-09-2025

### Added

* TES input and outputs now include authentication query parameters
  ([#466](https://github.com/stjude-rust-labs/wdl/pull/466)).

#### Fixed

* Fixed guest paths for redirected stdio for both the Docker and TES backends
  ([#470](https://github.com/stjude-rust-labs/wdl/pull/470)).

#### Changed

* Backend configuration has changed to allow multiple backends to be defined
  ([#469](https://github.com/stjude-rust-labs/wdl/pull/469)).

## 0.4.0 - 05-27-2025

### Added

* Implemented a TES task execution backend
  ([#454](https://github.com/stjude-rust-labs/wdl/pull/454)).
* Adds the `insecure` option to the TES backend configuration
  ([#459](https://github.com/stjude-rust-labs/wdl/pull/459)).

#### Dependencies

* Bumps dependencies.

## 0.3.2 - 05-05-2025

### Fixed

* JSON and YAML files are now correctly parsed
  ([#440](https://github.com/stjude-rust-labs/wdl/pull/440)).
* The `From<IndexMap<String, Value>>` method was moved to the private constructor
  `wdl_engine::Object::new()`, as there are some guarantees the caller has to uphold that weren't
  obvious in the `From` implementation ([#440](https://github.com/stjude-rust-labs/wdl/pull/440)).

#### Dependencies

* Bumps dependencies.

## 0.3.1 - 05-02-2025

_A patch bump was required because an error was made during the release of `wdl` v0.13.0 regarding
dependencies._

## 0.3.0 - 05-01-2025

### Added

* Added writing `inputs.json` and `outputs.json` for each task and workflow that was evaluated
  ([#437](https://github.com/stjude-rust-labs/wdl/pull/437)).
* Implemented remote file localization for task execution
  ([#386](https://github.com/stjude-rust-labs/wdl/pull/386)).
* Implemented concurrent file downloads for localization for task execution
  ([#424](https://github.com/stjude-rust-labs/wdl/pull/424)).

#### Fixed

* Fix overly verbose call stacks in task failure messages
  ([#435](https://github.com/stjude-rust-labs/wdl/pull/435))
* Fix `sub` replacement of multiple instances
  ([#426](https://github.com/stjude-rust-labs/wdl/pull/426)).
* Fix path translation in more expressions
  ([#422](https://github.com/stjude-rust-labs/wdl/pull/422)).
* The `sep` placeholder option was not performing guest path translation
  ([#417](https://github.com/stjude-rust-labs/wdl/pull/417)).
* Placeholder options are now type checked at runtime
  ([#345](https://github.com/stjude-rust-labs/wdl/pull/345)).
* Whether or not a task manager state represents unlimited resources is now correctly calculated
  ([#397](https://github.com/stjude-rust-labs/wdl/pull/397)).
* Fixed environment variable values are not using guest paths for Docker backend
  ([#398](https://github.com/stjude-rust-labs/wdl/pull/398)).
* Ensure output files created by Docker tasks running as root have correct host user permissions
  ([#379](https://github.com/stjude-rust-labs/wdl/pull/379)).
* Fixes `chown` functionality by making the path absolute
  ([#428](https://github.com/stjude-rust-labs/wdl/pull/379)).

#### Changed

* Refactored `crankshaft` backend to the `docker` backend
  ([#436](https://github.com/stjude-rust-labs/wdl/pull/436)).
* Evaluation errors now contain a "backtrace" containing call locations
  ([#432](https://github.com/stjude-rust-labs/wdl/pull/432)).
* Changed origin path resolution in inputs to accommodate incremental command line parsing
  ([#430](https://github.com/stjude-rust-labs/wdl/pull/430)).

## 0.2.0 - 04-01-2025

### Added

* Added support for cloud storage URIs ([#367](https://github.com/stjude-rust-labs/wdl/pull/367)).
* Added support reading of remote files from the stdlib file functions
  ([#364](https://github.com/stjude-rust-labs/wdl/pull/364))
* Added support for YAML input files (.yml and .yaml) alongside JSON
  ([#352](https://github.com/stjude-rust-labs/wdl/pull/352)).
* Added support for graceful cancellation of evaluation
  ([#327](https://github.com/stjude-rust-labs/wdl/pull/327)).
* Added support for `max_cpu` and `max_memory` hints in task evaluation
  ([#327](https://github.com/stjude-rust-labs/wdl/pull/327)).
* Added a Crankshaft backend with initial support for Docker
  ([#327](https://github.com/stjude-rust-labs/wdl/pull/327)).
* Added calculation for mounting input files for future backends that use containers
  ([#323](https://github.com/stjude-rust-labs/wdl/pull/323)).
* Added retry logic for task execution ([#320](https://github.com/stjude-rust-labs/wdl/pull/320)).
* Added a `Config` type for specifying evaluation configuration
  ([#320](https://github.com/stjude-rust-labs/wdl/pull/320)).
* Added progress callback to `WorkflowEvaluator`
  ([#310](https://github.com/stjude-rust-labs/wdl/pull/310)).

#### Fixed

* Fixed support for URLs in file stdlib functions
  ([#369](https://github.com/stjude-rust-labs/wdl/pull/369)).
* Fixed panic when an input path in a complex type did not exist
  ([#327](https://github.com/stjude-rust-labs/wdl/pull/327)).
* Fixed path translation in nested placeholder evaluation
  ([#327](https://github.com/stjude-rust-labs/wdl/pull/327)).
* Fixed path translation to mount inputs individually
  ([#327](https://github.com/stjude-rust-labs/wdl/pull/327)).
* Fixed not including task temp directories in mounts
  ([#327](https://github.com/stjude-rust-labs/wdl/pull/327)).
* Fixed an incorrect type being used for scatter statement outputs
  ([#316](https://github.com/stjude-rust-labs/wdl/pull/316)).
* Fixed handling of input dependencies in workflow graph evaluation
  ([#360](https://github.com/stjude-rust-labs/wdl/pull/360)).

#### Changed

* Make stdlib file functions asynchronous
  ([#359](https://github.com/stjude-rust-labs/wdl/pull/359)).
* Refactored expression evaluation to make it async
  ([#357](https://github.com/stjude-rust-labs/wdl/pull/357)).
* Updated for refactored `wdl-ast` API so that evaluation can now operate directly on AST nodes in
  `async` context ([#355](https://github.com/stjude-rust-labs/wdl/pull/355)).
* Updated to Rust 2024 edition ([#353](https://github.com/stjude-rust-labs/wdl/pull/353)).
* Docker backend is now the default backend
  ([#327](https://github.com/stjude-rust-labs/wdl/pull/327)).
* Refactored a common task management implementation to use in task execution backends
  ([#327](https://github.com/stjude-rust-labs/wdl/pull/327)).
* Workflow evaluation now uses `tokio::spawn` internally for running graph evaluation concurrently
  ([#320](https://github.com/stjude-rust-labs/wdl/pull/320)).
* Improved evaluation reporting to include how many tasks are ready for execution
  ([#320](https://github.com/stjude-rust-labs/wdl/pull/320)).
* Updates the `crankshaft` and `http-cache-stream-reqwest` dependencies to official, upstreamed
  crates ([#383](https://github.com/stjude-rust-labs/wdl/pull/383)).

## 0.1.0 - 01-17-2025

### Fixed

* Limited the local task executor to a maximum level of concurrency
  ([#292](https://github.com/stjude-rust-labs/wdl/pull/292))
* Fixed regression in workflow input validation when an input is missing
  ([#286](https://github.com/stjude-rust-labs/wdl/pull/286)).
* Fixed input validation to not treat directly specified call inputs as missing
  ([#282](https://github.com/stjude-rust-labs/wdl/pull/282)).

#### Added

* Added evaluation support for the WDL 1.2 `env` declaration modifier
  ([#296](https://github.com/stjude-rust-labs/wdl/pull/296)).
* Implemented workflow evaluation ([#292](https://github.com/stjude-rust-labs/wdl/pull/292))
* Reduced size of the `Value` type ([#277](https://github.com/stjude-rust-labs/wdl/pull/277)).
* Implement task evaluation with local execution and remaining WDL 1.2 functionality
  ([#265](https://github.com/stjude-rust-labs/wdl/pull/265)).
* Implement the `defined` and `length` functions from the WDL standard library
  ([#258](https://github.com/stjude-rust-labs/wdl/pull/258)).
* Fixed `Map` values not accepting `None` for keys
  ([#257](https://github.com/stjude-rust-labs/wdl/pull/257)).
* Implement the generic map functions from the WDL standard library
  ([#257](https://github.com/stjude-rust-labs/wdl/pull/257)).
* Implement the generic array functions from the WDL standard library
  ([#256](https://github.com/stjude-rust-labs/wdl/pull/256)).
* Implement the string array functions from the WDL standard library
  ([#255](https://github.com/stjude-rust-labs/wdl/pull/255)).
* Replaced the `Value::from_json` method with `Value::deserialize` which allows for deserialization
  from any self-describing data format; a method for serializing a value was also added
  ([#254](https://github.com/stjude-rust-labs/wdl/pull/254)).
* Implemented the file functions from the WDL standard library
  ([#254](https://github.com/stjude-rust-labs/wdl/pull/254)).
* Implemented the string functions from the WDL standard library
  ([#252](https://github.com/stjude-rust-labs/wdl/pull/252)).
* Implemented call evaluation and the numeric functions from the WDL standard library
  ([#251](https://github.com/stjude-rust-labs/wdl/pull/251)).
* Implemented WDL expression evaluation ([#249](https://github.com/stjude-rust-labs/wdl/pull/249)).
* Refactored API to remove reliance on the engine for creating values
  ([#249](https://github.com/stjude-rust-labs/wdl/pull/249)).
* Split value representation into primitive and compound values
  ([#249](https://github.com/stjude-rust-labs/wdl/pull/249)).
* Added `InputFiles` type for parsing WDL input JSON files
  ([#241](https://github.com/stjude-rust-labs/wdl/pull/241)).
* Added the `wdl-engine` crate that will eventually implement a WDL execution engine
  ([#225](https://github.com/stjude-rust-labs/wdl/pull/225)).

#### Changed

* Removed the `Engine` type in favor of direct use of a `WorkflowEvaluator` or `TaskEvaluator`
  ([#292](https://github.com/stjude-rust-labs/wdl/pull/292))
* Require file existence for a successful validation parse of inputs
  ([#281](https://github.com/stjude-rust-labs/wdl/pull/281)).
