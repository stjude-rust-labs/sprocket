//! Verify the execution contract with the CLI that users run.
//! See `tests/execution/README.md` for the live qualification procedure.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Value;
use sprocket::Config;

/// The probe and profiles are shared by CI and live qualification.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/execution")
}

/// Locate a profile by its configuration type.
fn profile(kind: &str) -> PathBuf {
    fixtures().join("profiles").join(format!("{kind}.toml"))
}

/// Check the selected type before dispatch and return its configured name.
fn check_profile(path: &Path, kind: &str) -> String {
    let built = Config::builder()
        .with_file_source(path)
        .try_build()
        .unwrap();
    assert!(
        built.warnings.is_empty(),
        "unknown keys in {}",
        path.display()
    );
    let engine = built.config.run.engine;
    assert!(!engine.backends.is_empty(), "expected an explicit backend");
    assert_eq!(engine.backend().unwrap().name(), kind);
    engine.backend
}

#[test]
fn profile_inventory() {
    let schema: Value =
        serde_json::from_str(include_str!("../jsonschemas/sprocket.toml.json")).unwrap();
    let kinds: BTreeSet<_> = schema["$defs"]["BackendConfig"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|variant| variant["properties"]["type"]["const"].as_str().unwrap())
        .collect();
    let profiles: BTreeSet<_> = fs::read_dir(fixtures().join("profiles"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    assert_eq!(profiles, kinds.iter().map(|kind| profile(kind)).collect());
    for kind in kinds {
        check_profile(&profile(kind), kind);
        assert!(
            include_str!("../EXECUTION.md")
                .contains(&format!("(tests/execution/profiles/{kind}.toml)"))
        );
    }
}

#[test]
fn every_guarantee_has_a_scenario() {
    // The manifest maps contract headings to the procedures in the
    // qualification guide.
    let manifest: BTreeMap<String, Vec<String>> =
        toml::from_str(include_str!("execution/scenarios.toml")).unwrap();
    let guarantees: BTreeSet<_> = include_str!("../EXECUTION.md")
        .lines()
        .filter_map(|line| line.strip_prefix("### "))
        .collect();
    assert!(!guarantees.is_empty());
    assert_eq!(guarantees, manifest.keys().map(String::as_str).collect());
    let scenarios: BTreeSet<_> = include_str!("execution/README.md")
        .lines()
        .filter_map(|line| line.strip_prefix("### "))
        .collect();
    for (name, checks) in &manifest {
        assert!(!checks.is_empty(), "no qualification scenario for {name}");
    }
    assert_eq!(
        scenarios,
        manifest.values().flatten().map(String::as_str).collect()
    );
}

/// The CLI provides the `_latest` run link on Unix.
#[cfg(unix)]
mod cli {
    use std::env;
    use std::process::Command;

    use serde_json::json;
    use tempfile::tempdir;

    use super::*;

    /// Isolate each suite from workspace and user configuration.
    fn command(config: &Path, out: &Path, target: &str) -> Command {
        let mut cmd = Command::new(
            env::var_os("SPROCKET_QUALIFICATION_BIN")
                .unwrap_or_else(|| env!("CARGO_BIN_EXE_sprocket").into()),
        );
        cmd.arg("--skip-config-search")
            .arg("--config")
            .arg(config)
            .arg("--config")
            .arg(fixtures().join("cache.toml"))
            .args(["run", "--unlocked", "--output-dir"])
            .arg(out)
            .arg(fixtures().join("probe.wdl"))
            .args(["--target", target])
            .arg(format!("data={}", fixtures().join("data.txt").display()));
        cmd
    }

    /// Read a required run artifact.
    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(
            &fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
        )
        .unwrap()
    }

    #[test]
    fn missing_backend_never_runs_the_configured_default() {
        let dir = tempdir().unwrap();
        let config = dir.path().join("missing.toml");
        fs::write(
            &config,
            "run.backend = 'missing'\n[run.backends.default]\ntype = 'local'\n",
        )
        .unwrap();
        let result = command(&config, dir.path(), "probe").output().unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("a backend named `missing`"));
    }

    /// Select the backend under test alongside a usable Local default.
    fn with_local_default(out: &Path, kind: &str) -> Command {
        let config = out.join("selected.toml");
        fs::write(
            &config,
            format!(
                "run.backend = '{kind}'\nrun.backends.{kind}.type = \
                 '{kind}'\nrun.backends.default.type = 'local'\n"
            ),
        )
        .unwrap();
        command(&config, out, "probe")
    }

    #[test]
    fn unavailable_docker_never_falls_back_to_local() {
        let dir = tempdir().unwrap();
        let result = with_local_default(dir.path(), "docker")
            .env(
                "DOCKER_HOST",
                format!("unix://{}/missing.sock", dir.path().display()),
            )
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("failed to initialize Docker backend")
        );
    }

    #[test]
    fn rejected_jobs_never_fall_back_to_local() {
        use std::os::unix::fs::PermissionsExt;

        for (kind, submit) in [("slurm_apptainer", "sbatch"), ("lsf_apptainer", "bsub")] {
            let dir = tempdir().unwrap();
            let stub = dir.path().join(submit);
            fs::write(
                &stub,
                "#!/bin/sh\necho 'probe submission rejected' >&2\nexit 1\n",
            )
            .unwrap();
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();

            // Keep the shell and utilities for Local available behind the stub.
            // A local SIF URI avoids a registry pull.
            let result = with_local_default(dir.path(), kind)
                .env(
                    "PATH",
                    env::join_paths([dir.path(), Path::new("/bin"), Path::new("/usr/bin")])
                        .unwrap(),
                )
                .arg("requirements.container=file:///probe.sif")
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert!(!result.status.success());
            assert!(
                stderr.contains("probe submission rejected"),
                "{kind}: {stderr}"
            );
            let report = read_json(&dir.path().join("runs/probe/_latest/metrics.json"));
            assert_eq!(report["run"]["backend"]["type"], kind);
            assert_eq!(report["run"]["status"], "failed");
        }
    }

    #[test]
    fn tes_rejects_local_images_before_upload() {
        let dir = tempdir().unwrap();
        let result = command(&profile("tes"), dir.path(), "probe")
            .arg("requirements.container=file:///probe.sif")
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr)
                .contains("TES backend does not support local SIF")
        );
    }

    #[test]
    fn local_limits_deny_or_clamp_before_execution() {
        let dir = tempdir().unwrap();
        let config = dir.path().join("limits.toml");
        for (policy, succeeds) in [("deny", false), ("try_with_max", true)] {
            fs::write(
                &config,
                format!(
                    "run.task.cpu_limit_behavior = '{policy}'\n[run.backends.default]\ntype = \
                     'local'\ncpu = 1\n"
                ),
            )
            .unwrap();
            let result = command(&config, dir.path(), "probe")
                .arg("requirements.cpu=2")
                .output()
                .unwrap();
            assert_eq!(result.status.success(), succeeds);
            assert!(
                String::from_utf8_lossy(&result.stderr).contains("task requires at least 2 CPUs")
            );
        }
        let report = read_json(&dir.path().join("runs/probe/_latest/metrics.json"));
        assert_eq!(
            report["calls"][0]["attempts"][0]["constraints"]["cpu"],
            json!(1.0)
        );
    }

    /// Run the shared success, cache, retry and failure scenarios against one
    /// profile.
    fn qualify(kind: &str, config: &Path) {
        let name = check_profile(config, kind);
        let out = tempdir().unwrap();
        let run = |target: &str, args: &[&str], success: bool| {
            let result = command(config, out.path(), target)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                success,
                "{kind} {target} {args:?}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            let dir = out.path().join("runs").join(target).join("_latest");
            let metrics = read_json(&dir.join("metrics.json"));
            let summary = &metrics["run"];
            assert_eq!(summary["backend"]["type"], kind);
            assert_eq!(summary["backend"]["name"], name);
            assert_eq!(
                summary["status"],
                if success { "completed" } else { "failed" }
            );
            if success {
                let outputs: Value = serde_json::from_slice(&result.stdout).unwrap();
                assert_eq!(outputs, read_json(&dir.join("outputs.json")));
                assert_eq!(outputs["probe.message"], "sprocket probe");
                assert_eq!(outputs["probe.diagnostic"], "probe stderr");
                assert_eq!(outputs["probe.attempt"], metrics["totals"]["retries"]);
            } else {
                assert!(result.stdout.is_empty());
                assert!(!dir.join("outputs.json").exists());
            }
            metrics
        };

        let first = run("probe", &[], true);
        let attempt = &first["calls"][0]["attempts"][0];
        assert_eq!(attempt["status"], "completed");
        assert_eq!(attempt["constraints"]["cpu"], json!(1.0));
        assert_eq!(attempt["constraints"]["memory"], 256 * 1024 * 1024);
        assert_eq!(
            attempt["constraints"]["container"].is_null(),
            kind == "local"
        );

        let cached = run("probe", &[], true);
        assert_eq!(cached["calls"][0]["attempts"][0]["status"], "cached");
        assert_eq!(cached["totals"]["cached"], 1);

        let retry = run("probe", &["failures=1"], true);
        assert_eq!(retry["totals"]["retries"], 1);
        assert_eq!(retry["calls"][0]["attempts"][0]["exit_status"], 17);
        assert_eq!(retry["calls"][0]["attempts"][1]["exit_status"], 0);

        let failed = run("failure", &[], false);
        assert_eq!(failed["calls"].as_array().unwrap().len(), 1);
        assert!(
            failed["calls"][0]["name"]
                .as_str()
                .unwrap()
                .ends_with("upstream")
        );
        assert_eq!(failed["totals"]["attempts"], 2);
        assert_eq!(failed["calls"][0]["attempts"][1]["exit_status"], 17);
        let disabled = run("failure", &["--disable-retries"], false);
        assert_eq!(disabled["totals"]["attempts"], 1);
        assert_eq!(disabled["totals"]["cached"], 0);
        assert_eq!(disabled["calls"][0]["attempts"][0]["exit_status"], 17);
    }

    #[test]
    fn local() {
        qualify("local", &profile("local"));
    }

    #[cfg(not(docker_tests_disabled))]
    #[test]
    fn docker() {
        qualify("docker", &profile("docker"));
    }

    #[test]
    #[ignore = "requires a reference backend and a site configuration"]
    fn reference_environment() {
        let kind = env::var("SPROCKET_QUALIFICATION_BACKEND").unwrap();
        let config = env::var_os("SPROCKET_QUALIFICATION_CONFIG").unwrap();
        qualify(&kind, Path::new(&config));
    }
}
