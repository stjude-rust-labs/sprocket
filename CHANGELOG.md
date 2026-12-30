# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). The `wdl` and
`wdl-*` Rust crates and any separately released Python bindings follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The `sprocket` executable and its root
Rust library do not; executable compatibility is defined by the
[Sprocket compatibility policy](COMPATIBILITY.md).

## Unreleased

### Added

* Added `doc` as a top level Sprocket command (was under `dev doc` in prior release)
  ([#1581](https://github.com/stjude-rust-labs/sprocket/pull/1581)).
* Record the execution host(s) of LSF and Slurm task attempts; reported as `hosts` in the tasks and
  run-metrics APIs, local `metrics.json`, and `sprocket server metrics`
  ([#1496](https://github.com/stjude-rust-labs/sprocket/pull/1496)).
* Added the `exit_signal` and `termination_reason` fields to metrics and the task API. They report
  the signal that ended a task attempt and the scheduler's reason for ending it, such as LSF's
  `TERM_MEMLIMIT` or Slurm's `OUT_OF_MEMORY`
  ([#1492](https://github.com/stjude-rust-labs/sprocket/pull/1492)).

### Removed

* Removed `doc` from the `dev` subcommand
  ([#1581](https://github.com/stjude-rust-labs/sprocket/pull/1581)).
* Removed `--theme`, `--install`, and `--overwrite` options from the `doc` command
  ([#1581](https://github.com/stjude-rust-labs/sprocket/pull/1581)).

### Changed

* The `UnusedImport` rule now flags empty member lists (e.g., `import {} from "foo.wdl"`)
  ([#1504](https://github.com/stjude-rust-labs/sprocket/pull/1504)).

### Fixed

* Fixed `exit_status` being `null` in metrics and the task API when an LSF Apptainer job exited with
  code 129 or higher or a Slurm Apptainer job was ended by a signal, and `0` when an LSF Apptainer
  job exited with code 128; it now holds the exit code the engine saw
  ([#1492](https://github.com/stjude-rust-labs/sprocket/pull/1492)).
* LSF and Slurm Apptainer tasks that the scheduler ended are no longer treated as successful when it
  reports exit code 0 or no exit code, such as an LSF job killed before it started or a Slurm job
  that reached its time limit ([#1492](https://github.com/stjude-rust-labs/sprocket/pull/1492)).
* When a brace style command mixes tabs and spaces, the formatter keeps both braces.
  ([#1503](https://github.com/stjude-rust-labs/sprocket/pull/1503)).
* `[check.rules.ShellSplitting] severity` now takes effect. The `ShellSplitting` lint rule had been
  using the `ShellCheck` rule's severity instead of its own
  ([#1525](https://github.com/stjude-rust-labs/sprocket/pull/1525)).
* Fixed excessive memory use when calculating strong digests of large files for call caching and TES
  input uploads ([#541](https://github.com/stjude-rust-labs/sprocket/issues/541)).
* Placeholders no longer swallow runtime errors that are unrelated to a `None` value. Inside a
  placeholder an operation that would error on a `None` operand, such as `opt!` or
  `select_first([opt])` when `opt` is unset, evaluates to `None` instead, and every other error,
  such as an out-of-range array index, is reported rather than rendered as the empty string
  ([#1534](https://github.com/stjude-rust-labs/sprocket/pull/1534)).

## 0.35.0 - 2026-12-09

### Added

* Added `sprocket dev flowchart` to render WDL workflows as diagrams; Mermaid is the default and
  only `--type` ([#1069](https://github.com/stjude-rust-labs/sprocket/pull/1069)).
* Added WDL 1.4 support for the `preemptible` task hint and `task.preemptible` from
  [`openwdl/wdl#728`](https://github.com/openwdl/wdl/pull/728) and
  [`openwdl/wdl#811`](https://github.com/openwdl/wdl/pull/811)
  ([#1432](https://github.com/stjude-rust-labs/sprocket/pull/1432)).
* Added the Sprocket 1.x compatibility and deprecation policy
  ([#1165](https://github.com/stjude-rust-labs/sprocket/pull/1165)).
* Added contextual input help to `sprocket run`: passing `--help` (or `-h`) with a WDL source now
  appends the selected task's or workflow's required inputs and their types to the help output
  ([#1441](https://github.com/stjude-rust-labs/sprocket/pull/1441)).
* Added the WDL 1.4 `exists` function from
  [`openwdl/wdl#780`](https://github.com/openwdl/wdl/pull/780)
  ([#1386](https://github.com/stjude-rust-labs/sprocket/pull/1386)).
* Added the WDL 1.4 postfix unwrap operator (`x!`), which converts an optional value to its
  non-optional type and fails if the value is `None`. This implements
  [`openwdl/wdl#777`](https://github.com/openwdl/wdl/pull/777)
  ([#1379](https://github.com/stjude-rust-labs/sprocket/pull/1379)).
* WDL `String` values now coerce to `Int`, `Float`, and `Boolean`, per
  [`openwdl/wdl#797`](https://github.com/openwdl/wdl/pull/797)
  ([#1243](https://github.com/stjude-rust-labs/sprocket/pull/1243)).
* Added support for WDL 1.4 input and output `validation` blocks from
  [`openwdl/wdl#778`](https://github.com/openwdl/wdl/pull/778). `sprocket dev server` metrics report
  the new `output_validation_failed` retry cause as "retried: output validation failed"
  ([#1429](https://github.com/stjude-rust-labs/sprocket/pull/1429)).
* `sprocket server` shuts down gracefully on SIGINT or SIGTERM. It stops taking runs and cancels the
  ones in progress in two stages, following `failure_mode`, so they end `canceled`. Set
  `server.shutdown_timeout_minutes` to cancel running tasks after a deadline. `GET /api/v1/info`
  reports the shutdown `state` ([#1411](https://github.com/stjude-rust-labs/sprocket/pull/1411)).

### Changed

* Test names must contain only ASCII letters, digits, hyphens, and underscores, and cannot be empty
  ([#1445](https://github.com/stjude-rust-labs/sprocket/pull/1445)).
* Bumped the default severity of `StructOverMap` from `off` to `note`
  ([#1472](https://github.com/stjude-rust-labs/sprocket/pull/1472)).
* `sprocket format` allows blank lines in more contexts (unsorted `input` sections, unsorted
  `import`s, `output` sections, `hints` sections, and `requirement`/`runtime` sections)
  ([#1463](https://github.com/stjude-rust-labs/sprocket/pull/1463)).
* WDL v1.4 is now enabled by default; the `wdl_1_4` feature flag is deprecated and will emit a
  warning if explicitly set to `false`
  ([#1431](https://github.com/stjude-rust-labs/sprocket/pull/1431)).
* The TES backend now tracks preemptions cumulatively across all attempts of a task (including
  `max_retries` retries) when applying the `preemptible` hint across all WDL versions, including
  pre-1.4 documents ([#1432](https://github.com/stjude-rust-labs/sprocket/pull/1432)).
* SQLite connections now apply the 30-second lock-wait timeout before running initialization
  statements, rather than using the five-second default during initialization
  ([#1426](https://github.com/stjude-rust-labs/sprocket/pull/1426)).
* Module `exclude` patterns now remove files from content validation, hashing, signing, and imports.
  Excluded test harnesses can remain beside module files and still run directly from a local
  checkout ([#1188](https://github.com/stjude-rust-labs/sprocket/pull/1188)).
* Relative `File` and `Directory` paths in workflows now resolve against the directory of the
  document that contains the expression, as described in
  [`openwdl/wdl#788`](https://github.com/openwdl/wdl/pull/788). Paths passed to an imported task or
  workflow are no longer resolved against the imported document
  ([#1428](https://github.com/stjude-rust-labs/sprocket/pull/1428)).
* The module cache directory will now default to `<CACHE DIR>/sprocket/modules` or
  `./.sprocket/cache/modules`, rather than `<CONFIG DIR>/sprocket/cache/modules`
  ([#1464](https://github.com/stjude-rust-labs/sprocket/pull/1464)).

### Fixed

* Fixed symbolic module path parsing in WDL 1.4 imports to lex paths as a single contiguous token
  with a dedicated sub-lexer, rejecting internal whitespace, comments, empty/trailing slashes,
  reserved keywords, and invalid identifier characters per the WDL 1.4 specification
  ([#1493](https://github.com/stjude-rust-labs/sprocket/pull/1493)).
* Isolated `sprocket test` execution directories and results for each document and test, fixing
  collisions between WDL files with the same basename
  ([#1445](https://github.com/stjude-rust-labs/sprocket/pull/1445)).
* `sprocket format` ignores blank lines within if-then-else constructs, array literals, and import
  member lists ([#1463](https://github.com/stjude-rust-labs/sprocket/pull/1463)).
* Server list endpoints now use cursor-based (keyset) pagination instead of `OFFSET`. Pages stay
  fast on large databases and no longer skip or repeat rows when new rows arrive between requests.
  `next_token` is now an opaque string; numeric offset tokens from earlier versions are rejected
  ([#1486](https://github.com/stjude-rust-labs/sprocket/pull/1486)).
* `sprocket test` warns about unknown fields in test YAML and runs the affected test with its
  recognized fields instead of silently skipping it and exiting successfully
  ([#1461](https://github.com/stjude-rust-labs/sprocket/pull/1461)).
* Fixed WDL 1.4 workflows ignoring `hints { allow_nested_inputs: true }` (and
  `meta { allowNestedInputs: true }`) during analysis and execution
  ([#1430](https://github.com/stjude-rust-labs/sprocket/pull/1430)).
* Fixed an inverted WDL 1.3 version check in `wdl-analysis` so enum-only WDL 1.4 documents validate
  cleanly, and empty WDL 1.0–1.2 documents no longer mention `enum`
  ([#1430](https://github.com/stjude-rust-labs/sprocket/pull/1430)).
* `sprocket inputs --nested-inputs` no longer panics on calls to tasks imported with `import * from`
  or `import { ... } from`, including renamed and re-exported tasks, and lists nested call inputs in
  a stable order ([#1433](https://github.com/stjude-rust-labs/sprocket/pull/1433)).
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
* Concurrent runs that share an output directory no longer fail with `database is locked` while
  creating session, run, and index records; these writes now retry
  ([#1449](https://github.com/stjude-rust-labs/sprocket/pull/1449)).
* Concurrent runs that index to the same name no longer fail while replacing index symlinks or leave
  a symlink that disagrees with the database; runs now take turns updating the index, and each
  symlink is created under a temporary name and renamed into place
  ([#1449](https://github.com/stjude-rust-labs/sprocket/pull/1449)).
* `check` will no longer report stale entries for baselines generated with `lint` or excepted rules
  ([#1458](https://github.com/stjude-rust-labs/sprocket/pull/1458)).
* The server opens its database at paths that contain `?` or `#`, such as canonical Windows paths
  that start with `\\?\` ([#1411](https://github.com/stjude-rust-labs/sprocket/pull/1411)).

## 0.34.1 - 2026-11-18

### Security Fix

* Fixed host-side shell injection through task environment values, input mount paths, and local
  container image paths in the Slurm and LSF Apptainer/Singularity backends
  ([GHSA-rhmr-gc89-f7vj](https://github.com/stjude-rust-labs/sprocket/security/advisories/GHSA-rhmr-gc89-f7vj)).

### Changed

* Each `apptainer.extra_args` entry is now passed as one literal argument, without shell expansion
  or splitting. Configurations that relied on shell splitting must use separate entries for each
  argument.

## 0.34.0 - 2026-11-18

### Added

* The `backend` reported for runs and run metrics is an object with the configured `name` of the
  execution backend, its `type`, and allowlisted, secret-free configuration `info`
  ([#1395](https://github.com/stjude-rust-labs/sprocket/pull/1395)).
* Execution metrics include backend-reported peak and average memory and cumulative CPU time when
  available. Local Docker containers sample these measurements every second by default; set
  `backends.<name>.resource_usage_interval = 0` to disable sampling. Docker Swarm sampling is
  unsupported ([#1259](https://github.com/stjude-rust-labs/sprocket/pull/1259)).
* Execution metrics include scheduler-pending and allocated CPU time, time lost to preemption,
  resolved retry policy and curated hints, local work directory disk usage, execution backend and
  Sprocket version, and localization transfer volume as a data-movement proxy
  ([#1261](https://github.com/stjude-rust-labs/sprocket/pull/1261))
* Added support for `0o`/`0O` octal and `0b`/`0B` binary integer literals in WDL 1.1 and later
  documents from [`openwdl/wdl#791`](https://github.com/openwdl/wdl/pull/791)
  ([#1380](https://github.com/stjude-rust-labs/sprocket/pull/1380)).
* Task records now store the backend's ID for each attempt (`external_id`): the job ID for LSF and
  Slurm, or the task ID for TES. The API returns it with each task
  ([#1407](https://github.com/stjude-rust-labs/sprocket/pull/1407)).
* Docker Swarm services and TES tasks collect a small cgroup-v2 fallback recording, used only when
  no native usage was reported. Set `backends.<name>.cgroup_usage = false` to opt out of the
  `/bin/sh` fallback wrapper. Unsupported environments leave usage unavailable
  ([#1262](https://github.com/stjude-rust-labs/sprocket/pull/1262)).
* Added opt-in TES resource usage reporting through
  `backends.<name>.resource_usage_metadata = true`. It reads supported `TaskLog.metadata` keys,
  including Planetary's sampled Kubernetes working-set memory and cumulative CPU time
  ([#1263](https://github.com/stjude-rust-labs/sprocket/pull/1263)).

### Changed

* The `server.output_dir` configuration setting has moved to `server.engine.output_dir`
  ([#1372](https://github.com/stjude-rust-labs/sprocket/pull/1372)).
* The configuration settings `run.http.cache_dir`, `run.task.cache_dir`,
  `server.engine.http.cache_dir`, `server.engine.task.cache_dir`, and the `image_cache_dir` of
  LSF/Slurm backends are now relative to the output directory instead of being user-wide cache
  locations; the previous `system` value is deprecated
  ([#1372](https://github.com/stjude-rust-labs/sprocket/pull/1372)).
* Execution database writes batch task updates and combine related run updates to reduce commits.
  SQLite uses `PERSIST` journaling, disables memory-mapped I/O, and limits the pool to five
  connections. Task updates normally flush every 250 milliseconds or after 256 buffered writes;
  database delays can extend the wait
  ([#1260](https://github.com/stjude-rust-labs/sprocket/pull/1260)).
* Task resource utilization updates merge reported fields into the stored JSON snapshot instead of
  replacing it ([#1260](https://github.com/stjude-rust-labs/sprocket/pull/1260)).
* Legacy octal integer literals with a leading zero (e.g. `0755`) are now an error in WDL 1.1 and
  later documents, per [`openwdl/wdl#791`](https://github.com/openwdl/wdl/pull/791).
* In WDL 1.1 and later, `read_int` and `read_float` accept the numeric forms defined by
  [`openwdl/wdl#791`](https://github.com/openwdl/wdl/pull/791), including an optional sign and
  hexadecimal, octal, and binary forms, and reject legacy octal forms and non-finite values
  ([#1380](https://github.com/stjude-rust-labs/sprocket/pull/1380)).

### Fixed

* `test.enable_custom_assertions` is assigned a proper `false` default instead of being a required
  config entry ([#1343](https://github.com/stjude-rust-labs/sprocket/pull/1343)).
* `read_json` now rejects files with trailing content after the JSON value
  ([#1380](https://github.com/stjude-rust-labs/sprocket/pull/1380)).
* The `enum` keyword can now be used, like other reserved keywords, as an arbitrary key in
  `runtime`, `requirements`, `hints`, and `meta` sections, metadata objects, and `Object` literals,
  and as a member name (e.g., `task.meta.enum`), per
  [openwdl/wdl#793](https://github.com/openwdl/wdl/pull/793).

## 0.33.0 - 2026-10-29

### Security Fix

* Fixed a security issue where `sprocket dev server` was failing to properly handle submitted
  `file://` URLs, allowing attackers to access files outside of the allowed file system paths
  ([GHSA-gvw2-6ff9-8364](https://github.com/stjude-rust-labs/sprocket/security/advisories/GHSA-gvw2-6ff9-8364)).

### Added

* Added `--aws-endpoint-url` CLI option to `sprocket run` for specifying custom S3 endpoints for a
  specific run ([#1335](https://github.com/stjude-rust-labs/sprocket/pull/1335)).
* Added `run.storage.s3.endpoint` and `server.storage.s3.endpoint` configuration settings to
  `sprocket.toml` for allowing custom S3 endpoints other than AWS
  ([#1335](https://github.com/stjude-rust-labs/sprocket/pull/1335)).
* Added `sprocket test` command for unit testing WDL (was `sprocket dev test`)
  ([#1293](https://github.com/stjude-rust-labs/sprocket/pull/1293)).
* Added "custom assertions" ability to the `test` framework for running arbitrary user code on WDL
  outputs. This added `--enable-custom-assertions` and `--trusted` flags to the `test` command and
  an `enable_custom_assertions` field to the `[test]` configuration table in `sprocket.toml`
  ([#1293](https://github.com/stjude-rust-labs/sprocket/pull/1293)).
* Added `--bin-dir` flag and `bin_dir` field to `test` command and configuration table for setting a
  custom path for test executable discovery
  ([#1293](https://github.com/stjude-rust-labs/sprocket/pull/1293)).
* Added `--show-assertion-stdio` flag to `test` command for displaying the STDOUT and STDERR streams
  of running custom executables ([#1293](https://github.com/stjude-rust-labs/sprocket/pull/1293)).
* Added `All` and `Any` assertions to the test framework for checking whether all or at least one
  element of an output WDL array satisfies an assertion
  ([#1318](https://github.com/stjude-rust-labs/sprocket/pull/1318)).
* Implemented `sprocket dev lock` to pin `task` container images
  ([#1267](https://github.com/stjude-rust-labs/sprocket/pull/1267)).
* Added `[lock.library]` configuration section to configure
  [Library API](https://singularityhub.github.io/library-api)-compatible image registries
  ([#1267](https://github.com/stjude-rust-labs/sprocket/pull/1267)).
* Added `sprocket dev module schema` subcommand to generate a [JSON schema](https://json-schema.org)
  for WDL `module.json` definitions
  ([#1295](https://github.com/stjude-rust-labs/sprocket/pull/1295)).
* Added the experimental WDL 1.4 `list` function for listing a directory's files and subdirectories,
  with recursion, symlink inclusion, and file filtering. This implements
  [`openwdl/wdl#800`](https://github.com/openwdl/wdl/pull/800) and requires
  `feature_flags.wdl_1_4 = true` ([#1198](https://github.com/stjude-rust-labs/sprocket/pull/1198)).
* `dev server` now records each task execution attempt's WDL call ID, 0-based attempt number,
  resolved execution constraints, and retry cause. Task API responses expose the same fields
  ([#1256](https://github.com/stjude-rust-labs/sprocket/pull/1256)).
* Added `GET /api/v1/runs/{id}/metrics`, which reports task attempts grouped by fully qualified WDL
  call path with a short display name
  ([#1257](https://github.com/stjude-rust-labs/sprocket/pull/1257)).
* `sprocket dev server metrics <RUN>` renders execution metrics, with `--json` for the raw response
  and `--call` for filtering. Local `sprocket run` executions write the same structure to
  `metrics.json` beside `outputs.json`
  ([#1258](https://github.com/stjude-rust-labs/sprocket/pull/1258)).

### Changed

* `sprocket inputs`, `sprocket validate`, `sprocket run`, and server execution now select local
  workflows by name. WDL 1.4 documents with multiple workflows require an explicit target when one
  cannot be inferred ([openwdl/wdl#798](https://github.com/openwdl/wdl/pull/798)).
* The `--locked` flag in `run` now handles both module (`module-lock.json`) and container image
  (`sprocket.lock`) lockfiles. To mimic the old module-only behavior, use `--locked=modules`
  ([#1267](https://github.com/stjude-rust-labs/sprocket/pull/1267)).
* `run --locked` now enforces that all `task` container images have an entry in `sprocket.lock`
  ([#1267](https://github.com/stjude-rust-labs/sprocket/pull/1267)).

### Fixed

* Task stderr streams without a terminating newline are now logged in full
  ([#1293](https://github.com/stjude-rust-labs/sprocket/pull/1293)).
* Relative paths for `doc` configured index pages are now resolved relative to the root workspace
  being documented ([#1304](https://github.com/stjude-rust-labs/sprocket/pull/1304)).

## 0.32.0 - 2026-10-07

### Security Fix

* Fixed a security issue where fetching a Git module dependency from a hostile remote could create
  or delete files outside the module cache. Sprocket now rejects a module whose Git tree contains a
  symbolic link, a submodule, an unsafe entry name, or two entries with colliding names before
  writing anything, and evicts cached modules written by earlier versions from such a tree
  ([GHSA-6p8x-mjmr-464v](https://github.com/stjude-rust-labs/sprocket/security/advisories/GHSA-6p8x-mjmr-464v)).

### Added

* Added the `NamingConvention` lint rule, which enforces a configurable case style (`snake_case`,
  `screaming_snake_case`, `camel_case`, or `pascal_case`) for task, workflow, variable, type, and
  struct member names ([#1254](https://github.com/stjude-rust-labs/sprocket/pull/1254)).
* Added per-rule configuration under `[check.rules.<RULE>]`, where every analysis and lint rule has
  a `severity` of `off`, `note`, or `warning`
  ([#963](https://github.com/stjude-rust-labs/sprocket/pull/963)).
* Added `--warn <RULE>` and `--note <RULE>` to `check` and `lint` to set a rule's severity
  ([#963](https://github.com/stjude-rust-labs/sprocket/pull/963)).
* Added `min_length` and `check_prefixes` parameters to the `InputName` and `OutputName` lint rules
  ([#1253](https://github.com/stjude-rust-labs/sprocket/pull/1253)).

### Changed

* The `check.except` configuration list in the is now named `check.disable`
  ([#1265](https://github.com/stjude-rust-labs/sprocket/pull/1265)).
* The `-e, --except` argument to `check`/`lint` is now `--off`
  ([#1265](https://github.com/stjude-rust-labs/sprocket/pull/1265)).
* Renamed the `TodoComment` lint rule to `FlaggedComment`
  ([#1252](https://github.com/stjude-rust-labs/sprocket/pull/1252)).
* Moved the lint rule parameters from `[check.lint]` to their rule's table (for example,
  `[check.rules.SnakeCase]`); `SnakeCase` and `DeclarationName` now have separate `allowed_names`
  lists ([#963](https://github.com/stjude-rust-labs/sprocket/pull/963)).
* Moved the note-severity checks in `ContainerUri`, `ExpectedRuntimeKeys`, `MatchingOutputMeta`, and
  `ParameterMetaMatched` into new lint rules: `MutableContainerTag`, `RedundantContainerArray`,
  `DeprecatedRuntimeKey`, `RecommendedRuntimeKeys`, `OutputMetaOrder`, `ExtraneousParameterMeta`,
  and `ParameterMetaOrder` ([#963](https://github.com/stjude-rust-labs/sprocket/pull/963)).
* `BashSetSyntax` now reports unknown `set` options as warnings, and `ShellCheck` reports a failure
  to run `shellcheck` as a note ([#963](https://github.com/stjude-rust-labs/sprocket/pull/963)).
* Renamed lint rules `ExpectedRuntimeKeys` to `UnknownRuntimeKeys` and `ParameterMetaMatched` to
  `MissingParameterMeta` ([#963](https://github.com/stjude-rust-labs/sprocket/pull/963)).
* Renamed the `sprocket config init` command to `sprocket config default`
  ([#1225](https://github.com/stjude-rust-labs/sprocket/pull/1225)).
* `-m --report-mode` is now a global option, applying consistently to every Sprocket subcommand
  ([#1223](https://github.com/stjude-rust-labs/sprocket/pull/1223)).
* Unknown keys in `sprocket.toml` will now produce warnings, rather than error
  ([#1234](https://github.com/stjude-rust-labs/sprocket/pull/1234)).
* `Config::new()` now returns a `BuiltConfig` containing parse warnings
  ([#1234](https://github.com/stjude-rust-labs/sprocket/pull/1234)).

### Fixed

* `check`, `lint`, and `analyzer` now apply the lint rule parameters from `sprocket.toml`
  ([#963](https://github.com/stjude-rust-labs/sprocket/pull/963)).
* Fixed a stack overflow occurring when parsing CLI options that occurred on debug Windows builds of
  `sprocket` ([#1124](https://github.com/stjude-rust-labs/sprocket/pull/1224)).
* Nested inputs are now shell-expanded in `run`
  ([#1231](https://github.com/stjude-rust-labs/sprocket/pull/1231)). debug Windows builds of
  `sprocket` ([#1124](https://github.com/stjude-rust-labs/sprocket/pull/1224)).
* Fixed intermittent `check` and `run` failures when a document imports several files from one
  module dependency; resolving an import no longer deletes and rewrites module files that other
  imports are reading. Cached module content that fails lockfile verification is now restored from
  Git ([#1236](https://github.com/stjude-rust-labs/sprocket/issues/1236)).

### Removed

* Removed `--with-doc-comments` from the `doc` command and `with_doc_comments` from the `doc` config
  table, as doc comments are now considered a stable feature
  ([#1226](https://github.com/stjude-rust-labs/sprocket/pull/1226),
  [#1266](https://github.com/stjude-rust-labs/sprocket/pull/1266)).
* Removed the `-e, --except` argument from the `analyzer` subcommand. Use the `check.disable` list
  instead ([#1265](https://github.com/stjude-rust-labs/sprocket/pull/1265)).
* Removed the `tags` list from the `[check]` configuration table
  ([#1265](https://github.com/stjude-rust-labs/sprocket/pull/1265)).
* Removed `--tag` argument from `check`/`lint`
  ([#1265](https://github.com/stjude-rust-labs/sprocket/pull/1265)).
* Removed the `SnakeCase` and `PascalCase` lint rules in favor of `NamingConvention`; `#@ except`
  directives that name them must be updated
  ([#1254](https://github.com/stjude-rust-labs/sprocket/pull/1254)).
* Removed `--with-doc-comments` from the `doc` command, as they are now considered a stable feature
  ([#1226](https://github.com/stjude-rust-labs/sprocket/pull/1226)).
* Removed many CL args from the `doc` command: `--homepage-url`, `--github-url`, `--slack-url`,
  `--light-mode`. All these can instead be specified via keys in a TOML config instead
  ([#1226](https://github.com/stjude-rust-labs/sprocket/pull/1226)).
* Removed many CL args from the `format` command: `--with-tabs`, `--indentation-size`,
  `--max-line-length`, `--newline-style`. All these can instead be specified via keys in a TOML
  config instead ([#1226](https://github.com/stjude-rust-labs/sprocket/pull/1226)).
* `Config::{read,write}_config` ([#1234](https://github.com/stjude-rust-labs/sprocket/pull/1234))

## 0.31.0 - 2026-09-16

### Added

* Added `--type-signatures` flag to `inputs`
  ([#1205](https://github.com/stjude-rust-labs/sprocket/pull/1205),
  [#1212](https://github.com/stjude-rust-labs/sprocket/pull/1212)).
* `format check` notifies when the only diff is in newline style
  ([#1204](https://github.com/stjude-rust-labs/sprocket/pull/1204)).
* Added configuration setting `run.digest_cache_capacity` and `server.engine.digest_cache_capacity`
  for specifying the evaluation digest cache capacity
  ([#1178](https://github.com/stjude-rust-labs/sprocket/pull/1178)).
* Added configuration setting `run.choice_cache_capacity` and `server.engine.choice_cache_capacity`
  for specifying the enum choice cache capacity
  ([#1178](https://github.com/stjude-rust-labs/sprocket/pull/1178)).
* Added configuration setting `run.regex_cache_capacity` and `server.engine.regex_cache_capacity`
  for specifying the compiled regular expression cache capacity
  ([#1178](https://github.com/stjude-rust-labs/sprocket/pull/1178)).
* Added configuration setting `run.http.response_cache_capacity` and
  `server.engine.http.response_cache_capacity` for specifying the HTTP response cache capacity
  ([#1178](https://github.com/stjude-rust-labs/sprocket/pull/1178)).
* Added a `--disable-retries` flag to `sprocket run`, which disables retries for all task
  evaluations, including those with a `runtime.maxRetries`/ `requirements.maxRetries` value set
  ([#1190](https://github.com/stjude-rust-labs/sprocket/pull/1190)).

### Changed

* API v1 read endpoints now query the database connection pool directly instead of waiting on the
  run manager command queue ([#1195](https://github.com/stjude-rust-labs/sprocket/pull/1195)).
* `sprocket run` and `sprocket dev test` now warn on a second Ctrl-C that terminating Sprocket
  leaves Docker containers running
  ([#1145](https://github.com/stjude-rust-labs/sprocket/pull/1145)).
* Human-facing output from `sprocket check`, `lint`, `format`, `validate`, `dev doc`, `dev lock`,
  `dev test`, and `dev server` commands now uses the same action-style lines as
  `sprocket dev module` (for example, `Passed`, `Failed`, `Generated`, and `Validated`)
  ([#1164](https://github.com/stjude-rust-labs/sprocket/pull/1164)).

### Fixed

* Input validation now identifies JSON and YAML input files that need an `@` prefix instead of
  reporting a misleading array type mismatch
  ([#1162](https://github.com/stjude-rust-labs/sprocket/pull/1162)).
* Print an informative error when `dev test` `parallelism` argument or config value is `0` instead
  of panicking ([#1196](https://github.com/stjude-rust-labs/sprocket/pull/1196)).

## 0.30.1 - 2026-08-27

### Fixed

* Updated `cloud-copy` dependency to 0.10.1 to pick up an important fix for downloading files from
  Azure Blob Storage ([#1155](https://github.com/stjude-rust-labs/sprocket/pull/1155)).

## 0.30.0 - 2026-08-26

### Added

* Runs whose owning process stops reporting are marked `orphaned` after
  `server.orphan_timeout_minutes` (default `5`), rather than remaining `running` indefinitely
  ([#1109](https://github.com/stjude-rust-labs/sprocket/pull/1109)).
* Added the experimental `sprocket dev module` command group for creating and managing WDL modules
  ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)):
  * `init` bootstraps module manifests and scaffolding.
  * `add` adds dependencies to `module.json`, accepts `owner/repo` Git shorthand, infers dependency
    names, and supports `--name` and `--git-platform`; it tracks the remote's default branch when no
    matching version tags are discoverable.
  * `remove` removes dependencies from `module.json` and refreshes `module-lock.json`.
  * `lock` refreshes the lockfile and provides `--locked` and `--dry-run` flows for CI.
  * `update` refreshes locked versions within existing manifest constraints, with optional targeted
    updates.
  * `upgrade` raises Git version constraints and relocks to the newest matching versions.
  * `tree` and `list` display locked dependencies as a tree or flat table.
  * `verify` validates the current module's manifest and referenced files, then validates locked
    dependencies and cryptographic signatures when their artifacts are present;
    `--require-signatures` requires signatures for the current module and every locked dependency.
  * `fetch` pre-populates the module cache from `module-lock.json`.
  * `cache clean` removes the current module's locked cache tree, or every cached module with
    `--all`.
  * `sign` creates a verifiable `module.sig` for module contents.
  * `trust` manages trusted signing keys through `list`, `add`, `all`, `remove`, and `destroy`;
    `add` can trust a global OpenSSH public key for every module signed by that key.
* Added the `[modules] default_git_platform` setting for selecting the hosted Git platform used by
  `owner/repo` shorthand ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* Added the `[modules] max_transfer_bytes` setting, which aborts a Git fetch once it exceeds the
  configured size; it defaults to 2 GiB and accepts `unlimited`
  ([#1115](https://github.com/stjude-rust-labs/sprocket/pull/1115)).
* Resolver errors now explain when a dependency path is missing `module.json`, meaning that the
  target is not a Sprocket module or the `path` is wrong
  ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* Analysis now warns when a discovered `module-lock.json` is out of date with its `module.json`,
  pointing to `sprocket dev module lock`
  ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* `dev server` now reports finer-grained progress. A run is `analyzing` while its document is
  resolved and type checked, and a task reports `initializing`, `localizing` while its inputs are
  transferred, or `cached` when the call cache serves the task result
  ([#1093](https://github.com/stjude-rust-labs/sprocket/pull/1093)).
* `sprocket --no-ignore` disables `.sprocketignore` processing while WDL documents are discovered
  ([#1110](https://github.com/stjude-rust-labs/sprocket/pull/1110)).
* `sprocket dev test` now produces spanned diagnostics for YAML files
  ([#982](https://github.com/stjude-rust-labs/sprocket/pull/982)).
* `sprocket check --tag` to append a lint tag to the default set.
* `run` and `dev test` now show status bars for container image pulls
  ([#1117](https://github.com/stjude-rust-labs/sprocket/pull/1117)).

### Changed

* The `analyzer.except` config field has been merged into `check.except`, shared by both
  `sprocket check` and `sprocket analyzer`
  ([#1139](https://github.com/stjude-rust-labs/sprocket/pull/1139)).
* `module.json` no longer declares a module `version`; Git version tags are the source of truth for
  module versions ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* `module.json` `tools` entries now use `url` and `ids` (an array of CURIEs such as
  `doi:10.21105/joss.04704`) in place of `homepage`, `doi`, and `biotools`
  ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* `module-lock.json` no longer records dependency versions; it records the requested selector and
  resolved Git commit, renames the Git source field `commit` to `sha`, and records a `checksum` only
  for Git sources. Local path sources carry no checksum or signer and are read as-is without
  verification ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* The `commit` dependency selector now accepts any unique commit-SHA prefix (4 to 40 hex
  characters), expanded to the full SHA at lock time
  ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* Cycle detection now identifies modules by source coordinates (repository URL and sub-path, or
  local directory), so a module that transitively depends on itself is detected even at a different
  version or selector ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* Symbolic sub-path components now match files and directories with hyphen-to-underscore
  normalization (`my_task` resolves `my_task.wdl` or `my-task.wdl`), reporting an error when more
  than one entry matches ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* The manifest `exclude` field now uses gitignore-style glob semantics: `*` stays within a path
  segment, `**` crosses separators, and a plain directory name excludes everything beneath it
  ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* A module is now invalid if it contains a symbolic link anywhere in its tree, or a quoted `import`
  that resolves outside the module root
  ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* Adding, changing, or removing a dependency signer now requires confirmation by default;
  `[modules] trust_mode = "tofu"` accepts a first-seen signer for a new dependency but prompts for
  later signer changes, while `"auto-accept"` accepts and reports every signer transition without
  prompting ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* `sprocket run` and `sprocket submit` now regenerate a missing or out-of-date `module-lock.json`
  before executing, rather than only warning
  ([#999](https://github.com/stjude-rust-labs/sprocket/pull/999)).
* `sprocket dev server inspect` now shows the run's `Directory:` and `Outputs:` paths as absolute,
  copy-pasteable paths (joining the server's output-directory root with the run-relative path) when
  the server's `/info` endpoint is available, instead of requiring the user to manually combine a
  separate `Output Dir:` line with a relative path
  ([#1067](https://github.com/stjude-rust-labs/sprocket/pull/1067)).
* The `--index-on` flag (and the `index_on` field of the run submission API) is now documented as,
  and validated as, a path within the output directory's `index` directory rather than the name of
  an output ([#704](https://github.com/stjude-rust-labs/sprocket/issues/704)).
* `sprocket check --except` now accepts lint tag names (e.g., `--except documentation`).

### Fixed

* `sep=` placeholders now evaluate typed empty primitive arrays as empty strings instead of
  reporting a type-coercion error ([#1147](https://github.com/stjude-rust-labs/sprocket/pull/1147)).
* `sprocket run` now creates the default `sprocket.db` in its effective output directory, whether
  selected with `-o` or `run.output_dir`, instead of the server's configured output directory
  ([#1151](https://github.com/stjude-rust-labs/sprocket/pull/1151)).
* `dev server cancel` no longer reports success for a run this server instance is not tracking.
  Cancelling a run left behind by a previous server process silently did nothing while the run
  stayed `running`; it now returns `409 Conflict` explaining that the run was orphaned
  ([#1109](https://github.com/stjude-rust-labs/sprocket/pull/1109)).
* Work a backend runs on its own behalf, such as the Docker backend's container that restores
  ownership of a work directory, is no longer reported among a run's tasks
  ([#1093](https://github.com/stjude-rust-labs/sprocket/pull/1093)).
* Canceling a `dev server` run mid-transfer now records the run as `canceled` rather than `failed`,
  and no longer overwrites an outcome the run reached first
  ([#1093](https://github.com/stjude-rust-labs/sprocket/pull/1093)).
* `--index-on` no longer panics when a run's output files live outside of the output directory; such
  outputs (e.g. a `File` input that a task passes straight through to an output) are reported and
  left out of the index, and the rest of the run's outputs are indexed as before
  ([#704](https://github.com/stjude-rust-labs/sprocket/issues/704)).
* `--index-on` now indexes output files when the output directory is given as a relative path (e.g.
  `-o out`); previously the run panicked after producing an absolute, non-portable index symlink
  ([#704](https://github.com/stjude-rust-labs/sprocket/issues/704)).
* `--index-on` (and the `index_on` field of the run submission API) now rejects empty, absolute, and
  `..`-containing index paths up front, instead of writing index entries outside of the `index`
  directory ([#704](https://github.com/stjude-rust-labs/sprocket/issues/704)).
* Rebuilding the index now skips recorded entries that do not resolve within the output directory,
  so entries written by an earlier version from an escaping index path are no longer recreated
  outside of it ([#704](https://github.com/stjude-rust-labs/sprocket/issues/704)).
* The server's reported `output_dir` (used by `dev server inspect`) is now resolved to an absolute
  path, even when configured with a relative path (e.g. `./out`), so it can be reliably combined
  with a run's relative directory ([#1067](https://github.com/stjude-rust-labs/sprocket/pull/1067)).
* `sprocket run` now stores each run's directory relative to the output directory (matching the
  format already used by dev-server-initiated runs), fixing a bug where `dev server inspect` would
  display the output-directory prefix twice for runs started via `sprocket run`
  ([#1067](https://github.com/stjude-rust-labs/sprocket/pull/1067)).
* `dev server` task endpoints now return `404 Not Found` for missing task lookups, including missing
  task logs, instead of returning empty log results or generic internal errors
  ([#956](https://github.com/stjude-rust-labs/sprocket/pull/956)).
* Git dependencies fetched over SSH now authenticate through `ssh-agent`; the credential callback no
  longer returns a credential type that `libgit2` did not request
  ([#1115](https://github.com/stjude-rust-labs/sprocket/pull/1115)).
* A failing Git credential helper is now reported as an authentication failure, which names the
  credential settings to check, instead of a generic Git error
  ([#1115](https://github.com/stjude-rust-labs/sprocket/pull/1115)).
* A cached Git dependency whose sparse-checkout metadata cannot be parsed is now evicted and
  re-cloned instead of reused ([#1115](https://github.com/stjude-rust-labs/sprocket/pull/1115)).

### Removed

* `sprocket check --all-lint-rules`, use `sprocket check --tag all` instead.
* `sprocket check --filter-lint-tag`, tag names can now be used in the `--except` option instead.
* `sprocket check --only-lint-tag`

## 0.29.0 - 2026-08-05

### Changed

* `sprocket dev doc` now renders module-aware navigation, richer declaration pages, linked local
  types, improved code blocks, and a responsive layout with article-aligned GitHub, website, and
  optional Slack links ([#1049](https://github.com/stjude-rust-labs/sprocket/pull/1049)).
* `sprocket dev doc` now accepts SEO metadata under `[doc.seo]` (title, description, author,
  keywords, base URL, social image, locale, Twitter handle, robots, and theme color); each page's
  `<title>` becomes `"<page> | <title>"` and the configured values populate the `<head>` with
  standard, Open Graph, and Twitter Card tags
  ([#1049](https://github.com/stjude-rust-labs/sprocket/pull/1049)).
* `sprocket dev doc` now discovers WDL modules by recursively scanning the workspace for
  `module.json` manifests, so nested and sibling modules (e.g. a monorepo of modules under a
  manifest-less root) are each documented as modules. A `module.json` that fails to parse is skipped
  with a warning rather than aborting the run
  ([#1049](https://github.com/stjude-rust-labs/sprocket/pull/1049)).

### Fixed

* For `sprocket dev server status`, the `--limit` parameter is now respected: passing `--limit N`
  displays at most N runs by fetching a single page. When `--limit` is omitted, all runs are
  displayed by paginating through the server's results. The footer distinguishes between "total
  run(s) in the system" (no filter) and "total matching run(s)" (with a `--status` filter) so a
  filtered count is not misreported as global. The `--json` output now includes a `total` field
  alongside `runs` ([#1050](https://github.com/stjude-rust-labs/sprocket/pull/1050)).
* For `sprocket run`, the execution backend is now considered for the call cache key derivation,
  which prevents unexpected behavior when switching executing backends. NOTE: this will cause
  existing call cache entries to be ignored
  ([#1039](https://github.com/stjude-rust-labs/sprocket/pull/1039)).
* `sprocket dev test` now isolates each invocation in a unique run directory, preventing Docker
  Desktop bind-mount failures when repeated tests recreate the same paths
  ([#1041](https://github.com/stjude-rust-labs/sprocket/pull/1041)).
* `sprocket dev doc` now honors WDL feature flags configured in `sprocket.toml`
  ([#1043](https://github.com/stjude-rust-labs/sprocket/pull/1043)).
* WDL 1.0 `runtime` resource requirements such as `cpu` are again passed to execution backends
  instead of being treated as hints
  ([#1027](https://github.com/stjude-rust-labs/sprocket/pull/1027)).
* `sprocket check` will no longer trigger `KnownRules` for rules excepted over the command line or
  in `sprocket.toml` ([#1060](https://github.com/stjude-rust-labs/sprocket/pull/1060)).

## 0.28.0 - 2026-07-15

### Added

* Added server-management commands under `sprocket dev server`
  ([#915](https://github.com/stjude-rust-labs/sprocket/pull/915)).
  * `status` shows a compact one-line status for a specific run, or lists all runs with pagination
    and status filtering; supports `--json`.
  * `inspect` shows detailed information about a run, including per-status task counts, the server's
    output directory, and (with `--detailed`) a per-task breakdown.
  * `cancel` cancels a queued or running run.
  * `retry` resubmits a previous run with optional input overrides using the same syntax as `submit`
    (`key=value`, `@file`, repeated keys append to arrays).
* New API endpoints on the `dev server` HTTP API: `GET /api/v1/info` (server metadata),
  `GET /api/v1/runs/{id}/tasks` (list a run's tasks, paginated and filterable by status),
  `GET /api/v1/runs/{id}/tasks/counts` (per-status task counts), `GET /api/v1/tasks` (list all
  tasks), `GET /api/v1/tasks/{name}` (single task), and `GET /api/v1/tasks/{name}/logs` (task logs,
  filterable by `stdout`/`stderr`) ([#915](https://github.com/stjude-rust-labs/sprocket/pull/915)).
* Added a `strongish` content digest mode (`run.task.digests = "strongish"`) that hashes file size,
  last modified time, and the first 10 MiB of a file's contents; this is an intermediate strategy
  between `weak` and `strong`, similar to Cromwell's `fingerprint` call caching strategy
  ([#978](https://github.com/stjude-rust-labs/sprocket/pull/978)).
* Added `-t` (`--target`), `-f` (`--filter`), and `--exact` options to `sprocket dev test`
  ([#952](https://github.com/stjude-rust-labs/sprocket/pull/952)).
* Added `sprocket dev test schema` subcommand to generate a [JSON schema](https://json-schema.org)
  for Sprocket test definitions ([#953](https://github.com/stjude-rust-labs/sprocket/pull/953)).
* Added `sprocket config schema` subcommand to generate a [JSON schema](https://json-schema.org) for
  `sprocket.toml` files ([#958](https://github.com/stjude-rust-labs/sprocket/pull/958)).

### Changed

* Grouped the server commands under `sprocket dev server` (previously flat under `sprocket dev`):
  `server` and `submit` are now `sprocket dev server <subcommand>`. The `server` subcommand was
  renamed `start`. ([#915](https://github.com/stjude-rust-labs/sprocket/pull/915)).
* `sprocket analyzer` now honors `[format]` configuration
  ([#986](https://github.com/stjude-rust-labs/sprocket/pull/986)).
* Replaced the `peak_alloc` global allocator with `mimalloc` and now query peak memory usage from
  the operating system on exit, removing per-allocation tracking overhead
  ([#990](https://github.com/stjude-rust-labs/sprocket/pull/990)).
* Errors reported for a scalar input (e.g., `File`) that received multiple values now include a hint
  pointing to the likely cause—a repeated `key=value` on the command line or an unquoted shell glob
  (e.g., `key=*.txt`) that expanded to more than one value
  ([#998](https://github.com/stjude-rust-labs/sprocket/pull/998)).
* The `-t` (`--include-tag`) and `-f` (`--filter-tag`) options for `sprocket dev test` have been
  renamed to `-i` and `-e` (`--exclude-tag`), respectively
  ([#952](https://github.com/stjude-rust-labs/sprocket/pull/952)).

### Fixed

* `dev server` HTTP endpoints and CLI commands now reject non-positive `--limit` values and negative
  or unparsable `next_token` values (previously `limit=0` could loop pagination and `limit=-1`
  triggered SQLite's unbounded-fetch behavior)
  ([#915](https://github.com/stjude-rust-labs/sprocket/pull/915)).
* The "missing version statement" parse error no longer claims all WDL documents require a version
  statement (untrue for draft-2); it now scopes the claim to WDL v1.0+ and adds migration guidance
  for draft-2 documents ([#993](https://github.com/stjude-rust-labs/sprocket/pull/993)).

## 0.27.0 - 2026-06-26

### Added

* `sprocket` resolves symbolic module imports during analysis when a `module.json` is found at or
  above the source directory, constructing a `GitResolver` from the `[modules]` configuration
  ([#872](https://github.com/stjude-rust-labs/sprocket/pull/872)).
* Nix flake providing `packages.sprocket`, a development shell with the full toolchain,
  `nix flake check` entries (package build, binary smoke test, and `nixfmt`/`statix`/`deadnix`
  lints), and a `nix fmt` formatter
  ([#887](https://github.com/stjude-rust-labs/sprocket/issues/887)).
* Added printing diagnostics with TOML source context when TOML fails to parse or be deserialized
  ([#918](https://github.com/stjude-rust-labs/sprocket/pull/918)).
* New `test.throttle` configuration entry for adding a delay between initial test submissions
  ([#798](https://github.com/stjude-rust-labs/sprocket/pull/798)).
* Added `--show-task-stderr` option to the `run` subcommand to show task stderr during execution
  ([#743](https://github.com/stjude-rust-labs/sprocket/pull/743)).
* `sprocket dev doc --check` to analyze documents without producing an output
  ([#691](https://github.com/stjude-rust-labs/sprocket/pull/691)).
* Added `--fixtures-dir` and `--run-dir` options to the `sprocket dev test` command
  ([#747](https://github.com/stjude-rust-labs/sprocket/pull/747)).
* Added support for the `should_fail` assertion on tasks in `sprocket dev test`
  ([#942](https://github.com/stjude-rust-labs/sprocket/pull/942)).

### Changed

* Moved from `toml` to `toml-spanner` for TOML serialization
  ([#918](https://github.com/stjude-rust-labs/sprocket/pull/918)).
* `sprocket dev server` will now copy paths specified with `--allowed-file-paths` to the list of
  `--allowed-urls` with a `file://` prefix
  ([#914](https://github.com/stjude-rust-labs/sprocket/pull/914))

### Fixed

* `sprocket dev server` will canonicalize paths passed as CLI arguments
  ([#913](https://github.com/stjude-rust-labs/sprocket/pull/913))
* Fixed `#@ except: ContainerUri` not being honored when placed on individual `container:`/`docker:`
  entries within `requirements` and `runtime` sections
  ([#879](https://github.com/stjude-rust-labs/sprocket/issues/879)).

## 0.26.0 - 2026-06-03

### Changed

* `sprocket run` will no longer create `out` directories for runs with invalid CLI inputs
  ([#863](https://github.com/stjude-rust-labs/sprocket/pull/863)).

### Fixed

* Fixed a bug in `sprocket dev test` where a failing test would cause other tests to fail
  ([#891](https://github.com/stjude-rust-labs/sprocket/pull/891)).

### Dependencies

* Bumped `cloud-copy` to `0.8.0`, which adds support for downloading files using multiple parallel
  streams ([#909](https://github.com/stjude-rust-labs/sprocket/pull/909)).

## 0.25.0 - 2026-05-14

### Added

* Adds `wdl-modules` resolver layer behind the `resolver` feature gate, covering the `Resolver`
  trait, `GitResolver`, sparse-checkout caching, version selection, lockfile generation, TOFU trust,
  and module materialization. Wires `[modules]` config section into `sprocket.toml`
  ([#838](https://github.com/stjude-rust-labs/sprocket/pull/838)).
* `sprocket format --newline-style` and `format.newline_style` config option to control the style of
  newlines in `sprocket format` output
  ([#795](https://github.com/stjude-rust-labs/sprocket/pull/795)).
* Initial WDL 1.4 support in `wdl-grammar` and `wdl-ast`, including the reserved `from` keyword and
  the three import forms from [`openwdl/wdl#765`](https://github.com/openwdl/wdl/pull/765). WDL 1.4
  is gated behind the `feature_flags.wdl_1_4` analysis flag (default `false`). See the per-crate
  changelogs for details ([#831](https://github.com/stjude-rust-labs/sprocket/pull/831)).
* `sprocket explain` now includes WDL snippets for lint rules
  ([#807](https://github.com/stjude-rust-labs/sprocket/pull/807)).

### Changed

* The `examples` field of `sprocket explain --format json` has changed from Markdown code blocks to
  the following structure ([#807](https://github.com/stjude-rust-labs/sprocket/pull/807)):

  ```ts
  type LabeledSnippet = { label?: String, snippet: String };
  type Example = { negative: LabeledSnippet, revised?: LabeledSnippet }
  ```

### Fixed

* `dev test` will now cancel execution on `CTRL+C`
  ([#839](https://github.com/stjude-rust-labs/sprocket/pull/839)).

## 0.24.0 - 2026-04-22

### Added

* Repeated keys collect into arrays (e.g., `task.files=a.txt task.files=b.txt`), trailing bare
  arguments append to the preceding key (e.g., `task.files=a.txt b.txt c.txt`), and scalar values
  are auto-wrapped into single-element arrays when the WDL type expects `Array[T]`
  ([#820](https://github.com/stjude-rust-labs/sprocket/pull/820)).

### Changed

* Input files (JSON/YAML) must now be prefixed with `@` (e.g., `@inputs.json`) to disambiguate them
  from bare array values ([#820](https://github.com/stjude-rust-labs/sprocket/pull/820)).

### Fixed

* When a task's `container` requirement is an array, Sprocket now tries each entry in order until
  one succeeds instead of silently using only the first entry
  ([#698](https://github.com/stjude-rust-labs/sprocket/pull/698)).

## 0.23.0 - 2026-04-02

### Added

* New `--hide-warnings` flag to `check`/`lint` with a corresponding `check.hide_warnings` option in
  `sprocket.toml` ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).
* Added support for configuring the `doc` subcommand via `sprocket.toml`
  ([#773](https://github.com/stjude-rust-labs/sprocket/pull/773))

### Changed

* Changed how defaults for many `sprocket.toml` entries are serialized and deserialized; non-default
  config value serialization is unchanged
  ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).
* `format` table in `sprocket.toml` has been refactored and expanded with new options
  ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).
* Removed the `--prioritize-workflows-view` flag to `doc` subcommand
  ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).
* `--homepage` argument and config field for `doc` has been renamed to `--index-page` to
  disambiguate it from `homepage_url`
  ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).
* Changed the `--javascript-*` arguments for `doc` to more adaptable `--html-*` options
  ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).
* The outputs path message is now printed to stderr instead of stdout so that stdout contains only
  the JSON outputs ([#732](https://github.com/stjude-rust-labs/sprocket/pull/732)).
* Renamed `--name` (`-n`) to `--target` (`-t`) on the `inputs` subcommand for consistency with `run`
  and `validate` ([#735](https://github.com/stjude-rust-labs/sprocket/pull/735)).
* Renamed `--output-directory` (`-o`) to `--output-dir` (`-o`) on the `dev server` subcommand and
  `server.output_directory` to `server.output_dir` in `sprocket.toml`
  ([#777](https://github.com/stjude-rust-labs/sprocket/pull/777)).
* The following config paths are now shell-expanded: `run.output_dir`, `run.task.cache_dir`,
  `run.http.cache_dir`, `server.output_dir`, `server.engine.http.cache_dir`,
  `server.engine.task.cache_dir` ([#728](https://github.com/stjude-rust-labs/sprocket/pull/728)).

### Fixed

* `PrimitiveValue::Display` now escapes special characters in `String`, `File`, and `Directory`
  values ([#768](https://github.com/stjude-rust-labs/sprocket/pull/768)).
* Lazy cancellation (first ctrl+c in Slow mode) now preserves evaluation results for in-flight tasks
  instead of discarding them as `Canceled`
  ([#744](https://github.com/stjude-rust-labs/sprocket/pull/744)).
* Fixed a bug where `--target` did not prefix input file keys, causing
  `expected the key to be prefixed` errors when rerunning a task with unprefixed inputs
  ([#745](https://github.com/stjude-rust-labs/sprocket/pull/745)).
* `sprocket run` no longer requires `--target` when the document contains a single workflow or a
  single task and no inputs are provided
  ([#745](https://github.com/stjude-rust-labs/sprocket/pull/745)).
* Added a filesystem lock to serialize setup operations across concurrent `sprocket run` processes
  sharing the same output directory ([#734](https://github.com/stjude-rust-labs/sprocket/pull/734)).
* Switched SQLite from WAL to DELETE journal mode to eliminate `SQLITE_PROTOCOL` errors under
  concurrent access ([#734](https://github.com/stjude-rust-labs/sprocket/pull/734)).
* Increased SQLite `busy_timeout` from 5s to 30s and added retry with exponential backoff when
  opening the database ([#734](https://github.com/stjude-rust-labs/sprocket/pull/734)).
* Fixed a bug where the `format`, `run`, `lock` and `inputs` commands would not utilize the
  configured `fallback_version` ([#784](https://github.com/stjude-rust-labs/sprocket/pull/784)).

## 0.22.0 - 2026-03-12

### Added

* The Apptainer executable path is now configurable via the `executable` field in `ApptainerConfig`,
  enabling support for Singularity and custom install paths
  ([#682](https://github.com/stjude-rust-labs/sprocket/pull/682)).
* Added `--suffix` argument to `run` subcommand to append a user-defined string to run directory
  names ([#695](https://github.com/stjude-rust-labs/sprocket/pull/695))
* Added `image_cache_dir` configuration option to the Apptainer backend for sharing pulled `.sif`
  images across runs ([#693](https://github.com/stjude-rust-labs/sprocket/pull/693)).
* Intermediate `test` results are logged as they complete
  ([#674](https://github.com/stjude-rust-labs/sprocket/pull/674)).
* New lint rule `DocCommentTabs` to ensure doc comments do not contain tab characters
  ([#664](https://github.com/stjude-rust-labs/sprocket/pull/664)).

### Changed

* Hover and completion documentation now prefer doc comments over `meta`/`parameter_meta`
  descriptions, with existing behavior preserved as a fallback
  ([#649](https://github.com/stjude-rust-labs/sprocket/pull/649)).
* Logs are now silenced during `dev test` evaluation
  ([650](https://github.com/stjude-rust-labs/sprocket/pull/650)).

### Fixed

* Fixed a bug that prevented `sprocket format` from working `--with-tabs`
  ([#678](https://github.com/stjude-rust-labs/sprocket/pull/678)).
* More informative errors for invalid WDL while running `test`
  ([#705](https://github.com/stjude-rust-labs/sprocket/pull/705)).
* Fixed a regression where nested inputs and task requirements/hints were not being respected on the
  `sprocket run` CLI ([#642](https://github.com/stjude-rust-labs/sprocket/pull/642)).

## 0.21.1 - 2026-02-12

### Dependencies

* Bumps dependencies.

## 0.21.0 - 02-11-2026

### Added

* Added "output assertions" to `sprocket dev test` for asserting on WDL values
  ([#565](https://github.com/stjude-rust-labs/sprocket/pull/565)).
* Added `common.wdl.fallback_version` setting to `sprocket.toml` for interpreting WDL documents with
  unrecognized version strings (e.g., `version development`) as a specific supported version
  ([#612](https://github.com/stjude-rust-labs/sprocket/pull/612)).
* Added `--index-on` flag to `sprocket run` for output indexing via symlinks
  ([#606](https://github.com/stjude-rust-labs/sprocket/pull/606)).
* Added `--output-dir` flag to `sprocket run`, replacing `--runs-dir` and `--output` with a unified
  output directory structure matching the server
  ([#606](https://github.com/stjude-rust-labs/sprocket/pull/606)).
* Added SQLite database tracking to `sprocket run` with full provenance including session, run
  records, and task execution details
  ([#606](https://github.com/stjude-rust-labs/sprocket/pull/606)).
* Added an `output.log` file to the run directory that captures all logged messages from
  `sprocket run` ([#613](https://github.com/stjude-rust-labs/sprocket/pull/613)).
* Added reading configuration from a `sprocket.toml` next to the sprocket executable
  ([#588](https://github.com/stjude-rust-labs/sprocket/pull/588)).
* Added `sprocket dev server` command for running an HTTP API server for workflow execution
  ([#540](https://github.com/stjude-rust-labs/sprocket/pull/540)).
* Added SQLite-backed database layer for tracking sessions, runs, and tasks
  ([#540](https://github.com/stjude-rust-labs/sprocket/pull/540)).
* Added index system for organizing run outputs via symlinks
  ([#540](https://github.com/stjude-rust-labs/sprocket/pull/540)).
* Added setting `check.rules` to `sprocket.toml` for controlling `wdl-lint` rule configuration
  ([#553](https://github.com/stjude-rust-labs/sprocket/pull/553)).
* Added the `--with-doc-comments` CLI option to `sprocket dev doc` to enable support for the
  experimental
  [documentation comments](https://sprocket.bio/subcommands/doc.html#documentation-comments)
  feature. ([#551](https://github.com/stjude-rust-labs/sprocket/pull/551))

### Changed

* The `sprocket run` command now uses the same execution infrastructure as the server
  ([#606](https://github.com/stjude-rust-labs/sprocket/pull/606)).
* Replaced `--runs-dir` and `--output` flags with `--output-dir` in `sprocket run`
  ([#606](https://github.com/stjude-rust-labs/sprocket/pull/606)).
* Unified `AllowedSource` and `Source` types into a single `Source` type
  ([#606](https://github.com/stjude-rust-labs/sprocket/pull/606)).
* The values for the `common.report_mode` setting in `sprocket.toml` have changed to lower
  kebab-case, e.g. `full` and `one-line`
  ([#607](https://github.com/stjude-rust-labs/sprocket/pull/607)).
* The `common.color` setting in `sprocket.toml` has been changed from being a boolean to an enum
  with values `auto` (default), `always`, and `never`.
  ([#607](https://github.com/stjude-rust-labs/sprocket/pull/607)).
* Replaced the `--no-color` option for a global `--color` option to control output colorization and
  made the uncolorized output consistent
  ([#607](https://github.com/stjude-rust-labs/sprocket/pull/607)).
* Renamed `--entrypoint` to `--target` in `sprocket run` and `sprocket validate`
  ([#540](https://github.com/stjude-rust-labs/sprocket/pull/540)).
* `sprocket dev doc` will now **fail** in the presence of analysis errors that would produce invalid
  documentation (e.g. `enum`s in versions < WDL v1.3)
  ([#559](https://github.com/stjude-rust-labs/sprocket/pull/559)).

### Fixed

* Fixed `sprocket validate` not checking that `File` and `Directory` inputs exist
  ([#615](https://github.com/stjude-rust-labs/sprocket/pull/615)).
* Fixed a race condition where canceled workflows would be marked as `Failed` instead of `Canceled`
  ([#601](https://github.com/stjude-rust-labs/sprocket/pull/601)).

### Dependencies

* Dependencies updated to latest ([#594](https://github.com/stjude-rust-labs/sprocket/pull/594)).

## 0.20.1 - 01-12-2026

### Dependencies

* Bumps dependencies.

## 0.20.0 - 01-12-2026

### Changed

* WDL v1.3 is now enabled by default; the `wdl_1_3` feature flag is deprecated and will emit a
  warning if explicitly disabled ([#534](https://github.com/stjude-rust-labs/sprocket/pull/534)).

### Added

* Added setting `run.tasks.digests` to `sprocket.toml` for controlling content digests; supported
  values are `strong` for full cryptographic hashing of file content and `weak` to digest based
  solely off file metadata. The default is now `weak`
  ([#503](https://github.com/stjude-rust-labs/sprocket/pull/503)).
* Added setting `run.events_capacity` to `sprocket.toml` for controlling the size of the events
  channel buffer that Sprocket uses for displaying progress statistics
  ([#491](https://github.com/stjude-rust-labs/sprocket/pull/491)).
* Added an experimental `sprocket dev test` command
  ([#468](https://github.com/stjude-rust-labs/sprocket/pull/468),
  [#489](https://github.com/stjude-rust-labs/sprocket/pull/489)).
* Added peak memory usage reporting at the DEBUG verbosity level
  ([#482](https://github.com/stjude-rust-labs/sprocket/pull/482)).
* Added support for WDL enumerations in preparation for WDL v1.3
  ([#445](https://github.com/stjude-rust-labs/sprocket/pull/445)).

### Fixed

* `doc` now properly initializes pages in dark mode by default
  ([#478](https://github.com/stjude-rust-labs/sprocket/pull/478)).

## 0.19.0 - 11-21-2025

### Added

* Added `run.task.cache` and `run.task.cache_dir` settings to `sprocket.toml` for controlling call
  caching ([#461](https://github.com/stjude-rust-labs/sprocket/pull/461)).
* Added `--no-call-cache` option to `sprocket run` to disable use of the call cache for a specific
  run ([#461](https://github.com/stjude-rust-labs/sprocket/pull/461)).
* Added `--azure-account-name` and `--azure-access-key` CLI options to `sprocket run`
  ([#454](https://github.com/stjude-rust-labs/sprocket/pull/454)).
* New lint rule `DocMetaStrings` to ensure reserved meta and parameter_meta keys have string values
  ([#407](https://github.com/stjude-rust-labs/sprocket/pull/407)).
* A `run.fail` option was added to `sprocket.toml` for controlling the default failure mode
  ([#444](https://github.com/stjude-rust-labs/sprocket/pull/444)).
* Added the `split` standard library function in preparation for WDL v1.3
  ([#424](https://github.com/stjude-rust-labs/sprocket/pull/424)).
* Added support for `else if` and `else` clauses in conditional statements (in support of WDL v1.3)
  ([#411](https://github.com/stjude-rust-labs/sprocket/pull/411)).
* Added feature flags support to enable experimental WDL versions
  ([#411](https://github.com/stjude-rust-labs/sprocket/pull/411)).
* Added shell expansion to the `apptainer_images_dir` config option, though this is an interim
  workaround for HPC path awkwardness pending the removal of this option entirely in the future
  ([#435](https://github.com/stjude-rust-labs/sprocket/pull/435)).
* Added experimental Slurm + Apptainer backend
  ([#436](https://github.com/stjude-rust-labs/sprocket/pull/436)).

### Changed

* Sprocket now supports "slow" and "fast" failure modes for evaluation errors an interruptions
  (Ctrl-C) ([#444](https://github.com/stjude-rust-labs/sprocket/pull/444)).
* The `wdl-analysis` config flag that enables experimental WDL v1.3 features was renamed from
  `experimental_versions` to `wdl_1_3`
  ([#435](https://github.com/stjude-rust-labs/sprocket/pull/435)).
* Removed the `wdl-cli` crate, absorbing its code into the `sprocket` library crate in preparation
  for future refactoring ([#450](https://github.com/stjude-rust-labs/sprocket/pull/450)).
* Apptainer-based backends now store converted container images within each run directory, rather
  than in a user-specified directory
  ([#463](https://github.com/stjude-rust-labs/sprocket/pull/463)).
* `sprocket run` now writes a `.sprocketignore` file directly to the `runs/` directory instead of
  the `runs/<entrypoint>/` directory
  ([#481](https://github.com/stjude-rust-labs/sprocket/pull/481)).

### Fixed

* Fixed a bug in `sprocket config init` where `sprocket.toml` was unnecessarily loaded and would
  fail if malformed ([#473](https://github.com/stjude-rust-labs/sprocket/pull/473)).
* Fixed Sprocket commands not always showing the full context of errors
  ([#472](https://github.com/stjude-rust-labs/sprocket/pull/472)).
* running `sprocket run` now writes a `.sprocketignore` file to the runs directory, which will tell
  subsequent Sprocket commands to ignore its contents
  ([#469](https://github.com/stjude-rust-labs/sprocket/pull/469)).
* Improved the portability of generated Apptainer scripts
  ([#442](https://github.com/stjude-rust-labs/sprocket/pull/442)).
* Fixed the handling of unusual filenames in generated Apptainer scripts
  ([#459](https://github.com/stjude-rust-labs/sprocket/pull/459)).

## 0.18.0 - 10-14-2025

### Fixed

* `doc` and `format` now work if analysis errors **and not parse errors** are encountered
  ([#402](https://github.com/stjude-rust-labs/sprocket/pull/402)).
* `sprocket inputs` now correctly handles complex values (including empty or interpolated Strings)
  ([#388](https://github.com/stjude-rust-labs/sprocket/pull/388),
  [#399](https://github.com/stjude-rust-labs/sprocket/pull/399)).

### Changed

* `format` subcommand has been re-implemented with a new CL API
  ([#365](https://github.com/stjude-rust-labs/sprocket/pull/365)).

### Added

* Added support for accepting input file paths by URL
  ([#386](https://github.com/stjude-rust-labs/sprocket/pull/386)).
* Accept multiple `--config` options on the Sprocket CLI
  ([#383](https://github.com/stjude-rust-labs/sprocket/pull/383)).
* `-c, --config` and `-s, --skip-config-search` are now global arguments (they can now appear after
  any subcommand) ([#365](https://github.com/stjude-rust-labs/sprocket/pull/365)).
* Added experimental LSF + Apptainer backend
  ([#182](https://github.com/stjude-rust-labs/sprocket/pull/182),
  [#372](https://github.com/stjude-rust-labs/sprocket/pull/372),
  [#378](https://github.com/stjude-rust-labs/sprocket/pull/378),
  [#379](https://github.com/stjude-rust-labs/sprocket/pull/379),
  [#404](https://github.com/stjude-rust-labs/sprocket/pull/404))

## 0.17.1 - 09-17-2025

### Fixed

* Allow "bad" `SPROCKET_CONFIG` environment variables to exist, although the user will get a warning
  if the specified path doesn't exist
  ([#178](https://github.com/stjude-rust-labs/sprocket/pull/178)).

### Dependencies

* Bumped `wdl` dependency to latest ([#179](https://github.com/stjude-rust-labs/sprocket/pull/179)).

## 0.17.0 - 09-16-2025

### Added

* Added `--unredact` option to `sprocket config resolve`
  ([#173](https://github.com/stjude-rust-labs/sprocket/pull/173)).
* Added options to `sprocket check/lint` for enabling and disabling sets of lint rules based on the
  rules' tags ([#169](https://github.com/stjude-rust-labs/sprocket/pull/169)).
* Added options to `sprocket dev doc` for embedding a JS file into `<script>` tags on each HTML page
  ([#170](https://github.com/stjude-rust-labs/sprocket/pull/170)).
* Added options to `sprocket run` for configuring AWS S3 and Google Cloud Storage authentication
  ([#164](https://github.com/stjude-rust-labs/sprocket/pull/164)).
* Added progress bars for file transfers
  ([#164](https://github.com/stjude-rust-labs/sprocket/pull/164)).

### Fixed

* `--no-color` argument to `format` is now respected
  ([#167](https://github.com/stjude-rust-labs/sprocket/pull/167)).
* `sprocket explain --tag <tag>` is now case-insensitive
  ([#168](https://github.com/stjude-rust-labs/sprocket/pull/168)).
* The `--deny-notes` argument to `check`/`lint` now correctly implies `--deny-warnings`
  ([#166](https://github.com/stjude-rust-labs/sprocket/pull/166)).

### Changed

* Enabling linting no longer runs every lint rule. Instead, a less opinionated set of rules are
  toggled on by default ([#169](https://github.com/stjude-rust-labs/sprocket/pull/169)).
* `sprocket dev doc` now initializes on the "Full Directory" view for the left sidebar
  ([#170](https://github.com/stjude-rust-labs/sprocket/pull/170)).
  * The old behavior (initializing on the "Workflows" view) can be enabled with an option.
* Replaced `sprocket run` progress bar implementation with one based off of Crankshaft events
  ([#164](https://github.com/stjude-rust-labs/sprocket/pull/164)).

## 0.16.0 - 08-13-2025

### Added

* Added support for `.sprocketignore` files
  ([#158](https://github.com/stjude-rust-labs/sprocket/pull/158)).
  * the semantics of these new "ignorefiles" are similar to `.gitignore` files
  * the commands `analyzer`, `check`/`lint`, and `doc` all respect these files
  * both parent and child directories of the current working directory are searched for
    `.sprocketignore` files
* Added support for custom logos in `sprocket dev doc`
  ([#156](https://github.com/stjude-rust-labs/sprocket/pull/156)).

## 0.15.0 - 07-31-2025

### Added

* Added `cpu_limit_behavior` and `memory_limit_behavior` config options to enable ignoring host
  resource limits ([wdl:#543](https://github.com/stjude-rust-labs/wdl/pull/543)).
* Added code completion to the LSP ([wdl:#519](https://github.com/stjude-rust-labs/wdl/pull/519)).
* Added new default output directory logic
  ([#149](https://github.com/stjude-rust-labs/sprocket/pull/149)).
* Individual analysis and lint rules can now be excepted when running the `analyzer` command
  ([#150](https://github.com/stjude-rust-labs/sprocket/pull/150)).
  * both command line flags and TOML config are supported

### Changed

* The `UnusedCall` analysis rule no longer emits a diagnostic for tasks and workflows if they have
  an empty or missing `output` section
  ([wdl:#532](https://github.com/stjude-rust-labs/wdl/pull/532)).
* `--name` option renamed to `--entrypoint` for `validate` and `run`
  ([#147](https://github.com/stjude-rust-labs/sprocket/pull/147)).
  * `--entrypoint` is now required if no inputs are provided.
  * `--entrypoint` will be prefixed to the key of any key-value pairs supplied on the command line.

### Removed

* Removed the `OutputSection` lint rule
  ([wdl:#532](https://github.com/stjude-rust-labs/wdl/pull/532)).

## 0.14.1 - 07-10-2025

### Fixed

* Fixed the resolution of relative input files
  ([wdl:#523](https://github.com/stjude-rust-labs/wdl/pull/523))

## 0.14.0 - 07-09-2025

### Changed

* Removed the `--config` option of `sprocket run`; the run command's configuration is now merged
  into `sprocket.toml` under the `run` section
  ([#121](https://github.com/stjude-rust-labs/sprocket/pull/121))

### Fixed

* The `ShellCheck` lint rule has been revisited to reduce false positives
  ([wdl:#457](https://github.com/stjude-rust-labs/wdl/pull/457)).
* Fixed unhelpful error message in `sprocket validate`
  ([#133](https://github.com/stjude-rust-labs/sprocket/pull/133)).
* Fixed run configuration to not use a default configuration when there is an error in the flattened
  engine configuration fields ([#124](https://github.com/stjude-rust-labs/sprocket/pull/124)).
* The `sprocket run`, `sprocket validate`, and `sprocket inputs` commands will no longer require the
  `--name` option if passed a WDL document containing a single task and no workflow
  ([#121](https://github.com/stjude-rust-labs/sprocket/pull/121)).
* The `sprocket run` command now correctly includes the workflow/task name prefix in the output
  ([#131](https://github.com/stjude-rust-labs/sprocket/pull/131)).

### Added

* The LSP now supports "falling back" to interpresting WDL documents as v1.2 when the version is
  unrecognized (e.g. `version development`)
  ([wdl:#475](https://github.com/stjude-rust-labs/wdl/pull/475)).
* `check`, `lint`, and `format` will now default to the CWD if no `source` argument is provided
  ([#137](https://github.com/stjude-rust-labs/sprocket/pull/137)).
* Added `dev` subcommand to contain developmental and experimental subcommands
  ([#120](https://github.com/stjude-rust-labs/sprocket/pull/120)).
* Added `dev lock` subcommand to store container manifest checksums
  ([#120](https://github.com/stjude-rust-labs/sprocket/pull/120)).
* Added `dev doc` subcommand for documenting WDL workspaces
  ([#107](https://github.com/stjude-rust-labs/sprocket/pull/107)).

### Removed

* `format` no longer accepts the input `-` for STDIN
  ([#137](https://github.com/stjude-rust-labs/sprocket/pull/137)).

## 0.13.0 - 05-28-2025

### Added

* Added tab completions for `sprocket` commands
  ([#105](https://github.com/stjude-rust-labs/sprocket/pull/105)).
* Introduced the `inputs` subcommand
  ([#113](https://github.com/stjude-rust-labs/sprocket/pull/113)).

### Fixed

* Added `shellcheck` to Dockerfile ([#114](https://github.com/stjude-rust-labs/sprocket/pull/114)).
* Fixed `check --except` and `explain` rule not being case-insensitive
  ([#116](https://github.com/stjude-rust-labs/sprocket/issues/116)).

## Dependencies

* Updates dependencies (including `wdl` to `v0.14.0`).

## 0.12.2 - 05-05-2025

### Fixed

* Fix `sprocket run` not printing analysis diagnostics
  ([#110](https://github.com/stjude-rust-labs/sprocket/pull/110)).

## 0.12.1 - 05-05-2025

### Fixed

* Fixes parsing of input files ([#106](https://github.com/stjude-rust-labs/sprocket/pull/106)).
* Removes unused `--shellcheck` argument
  ([#106](https://github.com/stjude-rust-labs/sprocket/pull/106)).

## 0.12.0 - 05-02-2025

### Added

* Introduced the `run` subcommand ([#102](https://github.com/stjude-rust-labs/sprocket/pull/102)).
* Added configuration file support ([#104](https://github.com/stjude-rust-labs/sprocket/pull/104)).

### Changed

* Unknown `--except` rules will now emit a warning instead of being silently ignored
  ([#94](https://github.com/stjude-rust-labs/sprocket/pull/94))
* Changed the `validate-inputs` subcommand to the more concise `validate` subcommand
  ([#102](https://github.com/stjude-rust-labs/sprocket/pull/102)).
* Changed all existing subcommands to use the facilities provided in `wdl-cli` when possible
  ([#102](https://github.com/stjude-rust-labs/sprocket/pull/102)).
* Updates the underlying `wdl` dependency to v0.13.1
  ([#102](https://github.com/stjude-rust-labs/sprocket/pull/102)).

## 0.11.0 - 04-01-2025

### Added

* Added `--hide_notes` to `check` to filter out note diagnostics from reporting
  ([#84](https://github.com/stjude-rust-labs/sprocket/pull/84))
* YAML support for `validate-inputs` command
  ([#79](https://github.com/stjude-rust-labs/sprocket/pull/79)).
* Extend `explain` to display related rules, list tags using `--t`, show WDL definitions using
  `--definitions` ([#80](https://github.com/stjude-rust-labs/sprocket/pull/80)).

### Changed

* Updated WDL crates to latest ([#79](https://github.com/stjude-rust-labs/sprocket/pull/79)). This
  added many features and fixes. Some highlights:
  * Fixed certain misplaced highlights from the `ShellCheck` lint.
  * Relaxed the `CommentWhitespace` lint rule so it doesn't trigger for as many comments.
  * The `ImportSort` lint rule now supplies the correct order of imports in the `fix` message.
* By default, when checking a local file, suppress diagnostics from remote files. Added a
  `--show-remote-diagnostics` flag to recreate the older behavior
  ([#59](https://github.com/stjude-rust-labs/sprocket/pull/59)).
* Always emit any diagnostics with a `Severity::Error` regardless of other CL options that might
  suppress the diagnostic ([#59](https://github.com/stjude-rust-labs/sprocket/pull/59)).

### Fixed

* Bug introduced in [#59](https://github.com/stjude-rust-labs/sprocket/pull/59) which sometimes
  caused the exit message to have an incorrect count of Notes and Warnings
  ([#61](https://github.com/stjude-rust-labs/sprocket/pull/61)).

## 0.10.1 - 01-23-2025

### Fixed

* URLs can be checked/linted ([#58](https://github.com/stjude-rust-labs/sprocket/pull/58)).

### Added

* Added a `Dockerfile` and automation to release Docker images with each Sprocket version
  ([#56](https://github.com/stjude-rust-labs/sprocket/pull/56)).

## 0.10.0 - 01-17-2025

### Added

* Added `--local-only` and `--single-document` args to `check/lint`
  ([#48](https://github.com/stjude-rust-labs/sprocket/pull/48)).
* Added a `validate-inputs` command. ([#48](https://github.com/stjude-rust-labs/sprocket/pull/48)).

### Changed

* `format` now requires one of the `--check` or `--overwrite` arguments
  ([#51](https://github.com/stjude-rust-labs/sprocket/pull/51)).
* Updated WDL crate to latest. This adds support for checking/linting remote URLs and other features
  and improvements ([#48](https://github.com/stjude-rust-labs/sprocket/pull/48)).
* Only allow one `file` argument to `check/lint` instead of any number of local files and
  directories ([#48](https://github.com/stjude-rust-labs/sprocket/pull/48)).

## 0.9.0 - 10-22-2024

### Changed

* Updated WDL crate to latest; this includes some important fixes to using `sprocket` on Windows and
  Linux ([#35](https://github.com/stjude-rust-labs/sprocket/pull/35)).

## 0.8.0 - 10-16-2024

### Added

* Added the `format` subcommand to sprocket
  ([#24](https://github.com/stjude-rust-labs/sprocket/pull/24)).
* Added the analysis rules to `sprocket explain`
  ([#24](https://github.com/stjude-rust-labs/sprocket/pull/24)).

### Changed

* Update to version 0.9.0 of `wdl` crate; this pulls in new lint rules, formatting support, and
  completes static analysis for the `check` and `lint` subcommands
  ([#24](https://github.com/stjude-rust-labs/sprocket/pull/24)).

## 0.7.0 - 09-16-2024

### Changed

* Implemented the `check` command as a full static analysis
  ([#17](https://github.com/stjude-rust-labs/sprocket/pull/17)).

### Fixed

* Fixed the progress bar from showing up for short analysis jobs; it now is delayed by two seconds
  ([#19](https://github.com/stjude-rust-labs/sprocket/pull/19)).

## 0.6.0 - 08-22-2024

### Added

* Added `analyzer` subcommand to sprocket
  ([#9](https://github.com/stjude-rust-labs/sprocket/pull/9)).
* Updated dependencies to latest ([#9](https://github.com/stjude-rust-labs/sprocket/pull/9)).

### Changed

* Update to version 0.7.0 of `wdl` crate. This pulls in many new lint rules.

## 0.5.0 - 07-17-2024

### Changed

* Update to version 0.6.0 of `wdl` crate.

## 0.4.0 - 07-01-2024

### Added

* `--except` arg to `check --lint` and `lint` subcommands.

### Changed

* Update to version 0.5.0 of `wdl` crate. This enables lint directive comments (AKA `#@` comments)
  among other new features.

## 0.3.0 - 06-18-2024

### Added

* `check` subcommand with `--lint` parameter

### Changed

* Update to version 0.4.0 of `wdl` crate. This features a new parser implementation

## 0.2.1 - 06-05-2024

### Fixed

* exit code `2` if there are no parse errors or validation failures, but there are lint warnings.
  * exit code `1` if there are parse errors or validation failures; exit code `0` means there were
    no concerns found at all.

## 0.2.0 - 06-03-2024

### Added

* `explain` command

### Changed

* Update to version 0.3.0 of `wdl` crate. This pulls in new lint rules.
