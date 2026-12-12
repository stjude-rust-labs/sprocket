#![cfg(unix)]
#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

mod common;

fn complete(dir: &Path, args: &str) -> Vec<String> {
    let binary = env!("CARGO_BIN_EXE_sprocket");
    let line = format!("{} {args}", shlex::try_quote(binary).unwrap());
    let mut words = shlex::split(&line).unwrap();
    if line.ends_with(' ') {
        words.push(String::new());
    }
    let mut command = Command::new("bash");
    common::configure_child_llvm_profile(&mut command);
    let output = command
        .current_dir(dir)
        .args([
            "--noprofile",
            "--norc",
            "-c",
            r#"
source ./completion.bash
COMP_LINE=$1
COMP_POINT=${#COMP_LINE}
shift
COMP_WORDS=("$@")
COMP_CWORD=$((${#COMP_WORDS[@]} - 1))
[[ $(complete -p sprocket) =~ -F[[:space:]]+([^[:space:]]+) ]] || exit 1
"${BASH_REMATCH[1]}" "${COMP_WORDS[0]}" "${COMP_WORDS[COMP_CWORD]}" "${COMP_WORDS[COMP_CWORD-1]}"
if ((${#COMPREPLY[@]})); then printf '%s\n' "${COMPREPLY[@]}"; fi
"#,
            "test",
            &line,
        ])
        .args(words)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args}: {output:?}");
    assert!(output.stderr.is_empty(), "{args}: {output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn bash_completion_and_execution() {
    let dir = TempDir::new().unwrap();
    let binary = env!("CARGO_BIN_EXE_sprocket");
    fs::write(
        dir.path().join("study.wdl"),
        r#"version 1.2
workflow cohort {
    input {
        String sample_id
        String? sample_name
        Int count = 1
    }
    output { String result = sample_id }
}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("sprocket.toml"),
        "[run.backends.default]\ntype = \"local\"\n",
    )
    .unwrap();
    let mut generate = Command::new(binary);
    common::configure_child_llvm_profile(&mut generate);
    let output = generate
        .args(["--skip-config-search", "completions", "bash"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    fs::write(dir.path().join("completion.bash"), output.stdout).unwrap();
    assert_eq!(complete(dir.path(), "run study.wdl --tar"), ["--target"]);
    assert_eq!(
        complete(dir.path(), "run study.wdl --output-dir completion.b"),
        ["completion.bash"]
    );
    let version = Command::new("bash")
        .args(["-c", r#"printf '%s' "${BASH_VERSINFO[0]}""#])
        .output()
        .unwrap();
    if version.stdout == b"3" {
        return;
    }

    assert_eq!(
        complete(dir.path(), "run study.wdl cohort.sam"),
        ["cohort.sample_id=", "cohort.sample_name="]
    );
    assert_eq!(
        complete(dir.path(), "run study.wdl cohort.c"),
        ["cohort.count="]
    );
    fs::copy(
        dir.path().join("study.wdl"),
        dir.path().join("study file.wdl"),
    )
    .unwrap();
    fs::copy(
        dir.path().join("study.wdl"),
        dir.path().join("study:colon.wdl"),
    )
    .unwrap();
    fs::copy(dir.path().join("study.wdl"), dir.path().join("études.wdl")).unwrap();
    for args in [
        "run études.wdl cohort.sample_i",
        "run study.wdl cohort.sample_i",
        "run 'study file.wdl' cohort.sample_i",
        r#"run "study file.wdl" cohort.sample_i"#,
        r"run study\ file.wdl cohort.sample_i",
        "run study:colon.wdl cohort.sample_i",
        "--skip-config-search run study.wdl cohort.sample_i",
        "run study.wdl -- cohort.sample_i",
        "run study.wdl cohort.count=2 cohort.sample_i",
        "run study.wdl cohort.sample_name= cohort.sample_i",
        "run study.wdl cohort.sample_name='a=' cohort.sample_i",
    ] {
        assert_eq!(complete(dir.path(), args), ["cohort.sample_id="], "{args}");
    }
    for args in [
        "run study.wdl --target cohort sample_i",
        "run study.wdl -t cohort sample_i",
        "run study.wdl --target=cohort sample_i",
        "run study.wdl --target='cohort' sample_i",
        "run study.wdl cohort.sample_name= --target cohort sample_i",
        "run study.wdl cohort.sample_name='a=' --target cohort sample_i",
    ] {
        assert_eq!(complete(dir.path(), args), ["sample_id="], "{args}");
    }
    for args in [
        "run missing.wdl cohort.sam",
        "run study.wdl --target cohort.sam",
        "run study.wdl --target unknown sam",
        "run study.wdl cohort.sample_id=sam",
        "run study.wdl cohort.sample_name= --output-dir cohort.sam",
        "run study.wdl cohort.sample_name='a=' --output-dir cohort.sam",
        "run study.wdl cohort.sample_name= --target cohort.sam",
    ] {
        assert!(complete(dir.path(), args).is_empty(), "{args}");
    }
    for name in ["source.wdl", "child.wdl"] {
        fs::write(
            dir.path().join(name),
            fs::read(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/cli/run/help-nested-inputs/inputs")
                    .join(name),
            )
            .unwrap(),
        )
        .unwrap();
    }
    assert_eq!(
        complete(dir.path(), "run source.wdl wf.outer.inner.v"),
        ["wf.outer.inner.value="]
    );
    assert!(complete(dir.path(), "run source.wdl wf.outer.inner.sup").is_empty());
    assert_eq!(
        complete(dir.path(), "run child.wdl -t nested val"),
        ["value="]
    );
    fs::write(
        dir.path().join("task.wdl"),
        "version 1.2\ntask one { input { String value } command <<<>>> }\n",
    )
    .unwrap();
    assert_eq!(complete(dir.path(), "run task.wdl one.v"), ["one.value="]);
    fs::write(
        dir.path().join("ambiguous.wdl"),
        "version 1.2\ntask one { command <<<>>> } task two { command <<<>>> }\n",
    )
    .unwrap();
    fs::write(dir.path().join("bad.wdl"), "version 1.2\nworkflow broken {").unwrap();
    fs::write(dir.path().join("invalid.toml"), "[broken").unwrap();
    for args in [
        "run ambiguous.wdl one.v",
        "run bad.wdl cohort.sam",
        "run https://example.invalid/study.wdl cohort.sam",
        "--config invalid.toml run study.wdl cohort.sam",
    ] {
        assert!(complete(dir.path(), args).is_empty(), "{args}");
    }
    assert!(!dir.path().join("out").exists());
    for (target, prefix) in [(None, "cohort.sample_i"), (Some("cohort"), "sample_i")] {
        let line = if target.is_some() {
            format!("run study.wdl --target cohort {prefix}")
        } else {
            format!("run study.wdl {prefix}")
        };
        let keys = complete(dir.path(), &line);
        assert_eq!(keys.len(), 1);
        let mut run = Command::new(binary);
        common::configure_child_llvm_profile(&mut run);
        let out = if target.is_some() {
            "explicit"
        } else {
            "inferred"
        };
        run.current_dir(dir.path()).args([
            "--skip-config-search",
            "--config",
            "sprocket.toml",
            "run",
            "study.wdl",
            "--output-dir",
            out,
        ]);
        if let Some(name) = target {
            run.args(["--target", name]);
        }
        let output = run.arg(format!("{}demo", keys[0])).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let outputs = fs::read_to_string(
            dir.path()
                .join(out)
                .join("runs/cohort/_latest/outputs.json"),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&outputs).unwrap()["cohort.result"],
            "demo"
        );
    }
}

#[tokio::test]
async fn slow_import_returns_quietly() {
    use std::time::Duration;

    use tokio::io::AsyncReadExt as _;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    let dir = TempDir::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    fs::write(
        dir.path().join("slow.wdl"),
        format!(
            "version 1.2\nimport \"http://{}/child.wdl\"\nworkflow wf {{ input {{ String value }} \
             }}\n",
            listener.local_addr().unwrap()
        ),
    )
    .unwrap();
    let (requested, request) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let count = stream.read(&mut [0; 512]).await.unwrap();
        requested.send(count).unwrap();
        std::future::pending::<()>().await;
        drop(stream);
    });
    let mut command = Command::new(env!("CARGO_BIN_EXE_sprocket"));
    common::configure_child_llvm_profile(&mut command);
    let line = "sprocket --skip-config-search run slow.wdl wf.v";
    command
        .current_dir(dir.path())
        .args(["__complete", "wf.v", line]);
    let stdout = dir.path().join("stdout");
    let stderr = dir.path().join("stderr");
    command.stdout(fs::File::create(&stdout).unwrap());
    command.stderr(fs::File::create(&stderr).unwrap());
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(15), request)
            .await
            .expect("completion process did not request the import")
            .unwrap()
            > 0
    );
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    server.abort();
    assert!(
        status
            .expect("completion process did not exit before the import returned")
            .unwrap()
            .success()
    );
    assert!(fs::read(stdout).unwrap().is_empty());
    assert!(fs::read(stderr).unwrap().is_empty());
}
