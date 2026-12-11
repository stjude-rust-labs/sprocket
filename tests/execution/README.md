# Qualifying an execution backend

Run the same [probe](probe.wdl) on each
[reference profile](../../EXECUTION.md#backend-support-matrix). A profile passes when the CLI checks
and the site observations below pass on the same build and the environment maintainer approves the
result. The [manifest](scenarios.toml) maps each contract guarantee to these scenarios.

## Run the checks

From the repository root on Linux with Docker running, use the following command.

```sh
cargo test --locked -p sprocket --test execution
```

The engine CI job runs this target on each pull request. It checks the profile inventory against the
public configuration schema, parses each example and checks scenario coverage. Unix runs the Local
probe. CI also runs Docker on Linux. Run the ignored test at each site periodically and for every
release candidate. To run just Local, append `cli::local` to the command.

For a live run, copy the appropriate [profile](profiles) outside the repository. Set the queue or
partition and its actual limits, or supply the TES service, storage and credentials. Use a dedicated
storage prefix for test objects. Keep the default cache directory so runs use a fresh cache. Use a
checkout and `TMPDIR` on shared storage for either scheduler. Allow access to the Ubuntu digest
pinned in `probe.wdl`. The probe runs unlocked to avoid changing a lockfile. It submits real tasks
and may incur service charges.

Set the three variables below for the build and profile being tested. Omit
`SPROCKET_QUALIFICATION_BIN` to use the binary Cargo builds from this checkout. The following
example exercises the checked-in Local profile with a previously built CLI.

```sh
export SPROCKET_QUALIFICATION_BIN="$PWD/target/debug/sprocket"
export SPROCKET_QUALIFICATION_BACKEND=local
export SPROCKET_QUALIFICATION_CONFIG="$PWD/tests/execution/profiles/local.toml"
cargo test --locked -p sprocket --test execution -- --ignored --exact cli::reference_environment
```

Check that one test ran. The harness rejects a configuration that selects another type and checks
the backend reported by the binary. Use `local`, `docker`, `lsf_apptainer`, `slurm_apptainer` or
`tes` for `SPROCKET_QUALIFICATION_BACKEND`. It discards temporary run artifacts when it exits. For
the site observations, run the same probe directly in a fresh output directory. Use this shell
function with the variables above. The extra arguments override task inputs or requirements.

```sh
out=$(mktemp -d)
run_sprocket_probe() {
    "$SPROCKET_QUALIFICATION_BIN" --skip-config-search --config "$SPROCKET_QUALIFICATION_CONFIG" \
        run --unlocked --no-call-cache --output-dir "$out" tests/execution/probe.wdl \
        --target probe data="$PWD/tests/execution/data.txt" "$@"
}
run_sprocket_probe
```

On Unix, inspect `"$out/runs/probe/_latest/metrics.json"` after each run. Save the observations
before starting the next one. The paths here describe the current test setup.

## Scenarios

### Selection

The CLI tests request a missing name, point Docker at an unavailable socket and simulate rejected
`sbatch` and `bsub` submissions. Each must fail without dispatching to the configured Local default.
A separate test verifies that TES rejects a local SIF image before upload.

On site, use a private copy with an unavailable selected backend and a working alternative. For
example, point Docker at an unavailable daemon or set the scheduler's Apptainer executable to a
nonexistent path. Expect a nonzero result and no alternative dispatch. For Local, use an invalid CPU
limit of zero. For TES, use an unreachable test endpoint without credentials. Never interrupt a
production service for this check.

### Round trip

The harness stages `data.txt` and checks that the command returns `sprocket probe` on stdout and
`probe stderr` on stderr. The result on CLI stdout must match `outputs.json`. Expect a completed run
and attempt, one CPU, 256 MiB and the selected backend name and type. Check the recorded backend
details for credentials. For each scheduler confirm the job ran through Apptainer on a compute node.
For TES verify upload of the input and retrieval of both streams from remote storage.

### Resource limits

Run `run_sprocket_probe requirements.cpu=2` against the one-CPU Local profile. Expect rejection
before execution. Set `cpu_limit_behavior = "try_with_max"` under `[run.task]` in a private copy.
Repeat and check for a warning and one allocated CPU. Repeat for memory with a low configured limit
and `run.task.memory_limit_behavior`. For Docker use a small test daemon. For Slurm and LSF use the
configured partition or queue limit. Check both the recorded constraints and the submitted request.
For TES verify that the service receives the requested resources and a service rejection fails the
run. TES has no client-side queue limit to clamp.

### Cache

The harness enables caching with [cache.toml](cache.toml) and repeats the successful probe. Expect
identical outputs and one cached attempt on the second run. Verify that no second job was
dispatched. The direct probe uses `--no-call-cache` to force execution for site checks.

### Retry

The harness sets `failures=1`. Attempt zero exits with code 17 and the next attempt returns success.
Expect one retry, attempt one in the output and both exit statuses in the report.

### Failure

The harness runs the `failure` workflow. Its upstream call exhausts one retry. Expect two attempts,
no downstream dispatch, a failed run, nonzero CLI status and no published output. Repeating with
`--disable-retries` must execute once and produce no cache hit.

### Cancellation

Run `run_sprocket_probe delay=60`. After execution starts, press Ctrl-C once in the default `slow`
mode. Expect the command to drain and the run to end canceled with a nonzero exit status. Repeat
with `fail = "fast"` under `[run]` in the private profile and confirm one interrupt requests
termination. Repeat while a job is queued when the site supports queuing. Verify the final process,
container, scheduler or TES status independently. Record any work still running. Avoid an additional
interrupt that forces the CLI to exit before cleanup.

### Cleanup

After success, failure and handled cancellation, check for surviving probe processes, containers or
active jobs. With Docker's default cleanup, expect no remaining probe container or service. If
testing `cleanup = false`, expect retained resources and remove only those from this test. Check
that the successful run's outputs remain readable. For Slurm and LSF distinguish retained accounting
records and image caches from active jobs. For TES confirm the service's storage retention policy
and remove test objects according to site policy.

## Approval and evidence

Record the build SHA or candidate checksum, platform, runtime and scheduler or service versions,
image digest, redacted profile, scenario results, observed limits and evidence links. Record a
maintainer and their approval link for each environment on
[#1074](https://github.com/stjude-rust-labs/sprocket/issues/1074). Missing evidence or a skipped
site check leaves that profile pending. Record each exception in the public support matrix. Repeat
on the candidate for [#1078](https://github.com/stjude-rust-labs/sprocket/issues/1078) and link
current evidence from [#1081](https://github.com/stjude-rust-labs/sprocket/issues/1081).
