//! CLI tests for the execution server's bind policy.

use std::fs;
use std::net::Ipv4Addr;
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::process::Output;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use tempfile::tempdir;
use tokio::time::timeout;

mod common;

/// Runs the CLI in isolation and bounds the wait for the child process.
async fn run(dir: &Path, args: &[&str]) -> Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sprocket"));
    common::configure_child_llvm_profile(&mut command);
    command
        .current_dir(dir)
        .env("SPROCKET_CONFIG_ROOT", dir)
        .env("SPROCKET_CACHE_ROOT", dir)
        .env("RUST_LOG", "off")
        .args(["--skip-config-search", "--color", "never"])
        .args(args);
    let mut command = tokio::process::Command::from(command);
    timeout(Duration::from_secs(30), command.kill_on_drop(true).output())
        .await
        .with_context(|| format!("timed out waiting for sprocket {args:?}"))?
        .context("failed to run sprocket")
}

/// Starts the server against an occupied port and captures its error.
async fn start(dir: &Path, listener: &TcpListener, args: &[&str]) -> Result<String> {
    // If binding succeeds unexpectedly, fail database startup before serving
    // requests.
    fs::write(dir.join("blocked"), "")?;
    let port = listener.local_addr()?.port().to_string();
    let mut command = vec![
        "dev",
        "server",
        "start",
        "--port",
        &port,
        "--allowed-file-paths",
        ".",
        "--database-url",
        "blocked/sprocket.db",
    ];
    command.extend_from_slice(args);
    let output = run(dir, &command).await?;
    assert!(
        !output.status.success(),
        "server start should fail: {args:?}"
    );
    Ok(String::from_utf8(output.stderr)?)
}

/// Checks that the request reached the bind attempt at the expected address.
fn assert_bind_attempt(stderr: &str, listener: &TcpListener) -> Result<()> {
    let addr = listener.local_addr()?;
    let expected = format!(
        "failed to bind server host `{}` on port {}",
        addr.ip(),
        addr.port()
    );
    assert!(stderr.contains(&expected), "{stderr}");
    Ok(())
}

/// Checks that the startup guard rejected a non-loopback address.
fn assert_refused(stderr: &str, listener: &TcpListener) -> Result<()> {
    let addr = listener.local_addr()?;
    assert!(
        stderr.contains(&format!("non-loopback address `{addr}`"))
            && stderr.contains("--allow-non-loopback"),
        "{stderr}"
    );
    Ok(())
}

#[tokio::test]
async fn defaults_to_ipv4_loopback() -> Result<()> {
    let dir = tempdir()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let stderr = start(dir.path(), &listener, &[]).await?;
    assert_bind_attempt(&stderr, &listener)
}

#[tokio::test]
async fn wildcard_cli_host_requires_opt_in() -> Result<()> {
    let dir = tempdir()?;
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let args = ["--host", "0.0.0.0"];
    let stderr = start(dir.path(), &listener, &args).await?;
    assert_refused(&stderr, &listener)?;

    let args = ["--host", "0.0.0.0", "--allow-non-loopback"];
    let stderr = start(dir.path(), &listener, &args).await?;
    assert_bind_attempt(&stderr, &listener)
}

#[tokio::test]
async fn wildcard_config_host_requires_cli_opt_in() -> Result<()> {
    let dir = tempdir()?;
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let config = dir.path().join("sprocket.toml");
    fs::write(&config, "[server]\nhost = '0.0.0.0'\n")?;
    let args = ["--config", "sprocket.toml"];
    let stderr = start(dir.path(), &listener, &args).await?;
    assert_refused(&stderr, &listener)?;

    let args = ["--config", "sprocket.toml", "--allow-non-loopback"];
    let stderr = start(dir.path(), &listener, &args).await?;
    assert_bind_attempt(&stderr, &listener)?;

    fs::write(
        &config,
        "[server]\nhost = '0.0.0.0'\nallow_non_loopback = true\n",
    )?;
    let args = ["--config", "sprocket.toml"];
    let stderr = start(dir.path(), &listener, &args).await?;
    assert_refused(&stderr, &listener)
}

#[tokio::test]
async fn remote_host_is_valid_config() -> Result<()> {
    let dir = tempdir()?;
    fs::write(
        dir.path().join("sprocket.toml"),
        "[server]\nhost = 'example.invalid'\n",
    )?;
    let args = ["--config", "sprocket.toml", "config", "resolve"];
    let output = run(dir.path(), &args).await?;
    assert!(
        output.status.success(),
        "{}",
        str::from_utf8(&output.stderr)?
    );
    let config: toml::Table = toml::from_str(str::from_utf8(&output.stdout)?)?;
    assert_eq!(config["server"]["host"].as_str(), Some("example.invalid"));
    Ok(())
}
