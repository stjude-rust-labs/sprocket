//! CLI Tests
//!
//! This test looks for command files in the `tests/cli` directory to run with
//! Sprocket.
//!
//! These directories can be arbitrarily nested to group similar tests together.
//!
//! Each test can contain the following files (but all are optional):
//!
//! * `args` - entrypoint of each test; contains the arguments to pass to
//!   `sprocket` (without "sprocket").
//! * `inputs` - a directory containing the starting files that the test will
//!   run with. The contents of this directory are copied to a temp directory
//!   and the temporary directory used as the command's working directory.
//! * `outputs` - a directory containing the expected ending files that the temp
//!   directory will contain. If a test does not need to verify the resulting
//!   directory contents, it may omit an `outputs` directory.
//! * `stdout` - the expected stdout from the task.
//! * `stderr` - the expected stderr from the task.
//! * `exit_code` - the expected exit code from the task.
//!
//! The expected files may be automatically generated or updated by setting the
//! `BLESS` environment variable when running this test.

use std::collections::HashMap;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::LazyLock;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use libtest_mimic::Trial;
use pretty_assertions::StrComparison;
use regex::Regex;
use tempfile::NamedTempFile;
use tempfile::TempDir;
use tracing::debug;
use walkdir::WalkDir;

mod common;

/// Regex pattern for timestamp directories (e.g., `2026-02-05_123456789012`).
static TIMESTAMP_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d{4}-\d{2}-\d{2}_\d{12,}").unwrap());

/// Regex pattern for UUIDs.
static UUID_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
        .unwrap()
});

/// Backtick-quoted Windows absolute paths in human-readable diagnostics.
static WINDOWS_DRIVE_PATH_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"`([A-Za-z]:(?:[\\/]+[^\s\\/`]+)+[\\/]*)`"#).unwrap());

/// Backtick-quoted paths starting with `_TEMP_DIR_` in human-readable
/// diagnostics.
static TEMP_DIR_PATH_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"`(_TEMP_DIR_(?:[\\/]+[^\s\\/`]+)*[\\/]*)`"#).unwrap());

/// Binary file extensions that should only be checked for existence.
const BINARY_EXTENSIONS: &[&str] = &["db", "sqlite", "sqlite3"];

/// File names whose contents are inherently run-specific (e.g. random run
/// names, wall times) and should only be checked for existence.
const EXISTENCE_ONLY_FILES: &[&str] = &["metrics.json"];

/// Canonical contents for textual files whose contents are not compared.
const EXISTENCE_ONLY_PLACEHOLDER: &str = concat!(
    "{\n",
    "  \"note\": \"contents are run-specific and not compared; only presence is checked\"\n",
    "}\n",
);

/// Ignore SQLite journal files when blessing fixtures. `PERSIST` retains
/// them between transactions.
const TRANSIENT_SUFFIXES: &[&str] = &["-shm", "-wal", "-journal"];

/// Finds tests at the given root directory.
fn find_tests(starting_dir: &Path) -> Vec<PathBuf> {
    let mut tests: Vec<PathBuf> = Vec::new();
    for entry in starting_dir.read_dir().unwrap() {
        let entry = entry.expect("failed to read directory");
        let path = entry.path();
        if path.extension() == Some(OsStr::new("disabled")) {
            continue;
        }
        if path.is_dir() {
            // The following tests require Docker, so skip if the Docker tests
            // are disabled
            #[cfg(docker_tests_disabled)]
            match path.file_name().and_then(|n| n.to_str()) {
                Some("run") | Some("test") => continue,
                _ => {}
            }

            tests.append(&mut find_tests(path.as_path()));
        } else if path.file_name().unwrap() == "args" {
            tests.push(path.parent().unwrap().to_path_buf());
        }
    }
    tests.sort();
    tests
}

/// Gets the name of a test given the directory.
fn get_test_name(path: &Path, test_root: &Path) -> String {
    let root_path = test_root.as_os_str().to_str().unwrap();
    path.as_os_str().to_str().unwrap()[root_path.len() + 1..].to_string()
}

/// Represents output of a test command.
struct CommandOutput {
    /// The stdout of the command.
    stdout: String,
    /// The stderr of the command.
    stderr: String,
    /// The command's exit code.
    exit_code: i32,
}

/// Runs a test given the test root directory.
fn run_test(test_path: &Path, test_name: String) -> Result<()> {
    let working_test_directory = setup_working_test_directory(test_path)
        .context("failed to setup working test directory")?;
    let command_output = run_sprocket(test_path, working_test_directory.path())
        .context("failed to run sprocket command")?;

    compare_test_results(
        test_path,
        &test_name,
        working_test_directory.path(),
        &command_output,
    )
}

/// Sets up the working test directory by copying initial files.
fn setup_working_test_directory(test_path: &Path) -> Result<TempDir> {
    let inputs_directory = test_path.join("inputs");
    let working_test_directory = TempDir::new().context("failed to create temp directory")?;
    if inputs_directory.exists() {
        recursive_copy(&inputs_directory, working_test_directory.path())
            .context("failed to copy input files to temp directory")?;
    }
    Ok(working_test_directory)
}

/// Recursively copies the source path to the target path.
///
/// Symlinks are recreated as symlinks pointing to the same relative target.
fn recursive_copy(source: &Path, target: &Path) -> Result<()> {
    if !target.exists() {
        fs::create_dir_all(target)
            .with_context(|| format!("failed to create target directory {target:?}"))?;
    }
    for entry in WalkDir::new(source).follow_links(false).into_iter() {
        let entry = entry?;
        let from = entry.path();
        let file_type = entry.file_type();
        let normalized_relative_path = from
            .strip_prefix(source)
            .context("failed to strip path prefix from source")?;
        let to = target.join(normalized_relative_path);

        if file_type.is_dir() {
            fs::create_dir_all(&to)
                .with_context(|| format!("failed to create directory at {:?}", to))?;
        } else if file_type.is_symlink() {
            // Recreate symlink with same target
            let link_target = fs::read_link(from)
                .with_context(|| format!("failed to read symlink at {:?}", from))?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link_target, &to)
                .with_context(|| format!("failed to create symlink at {:?}", to))?;
            #[cfg(windows)]
            {
                if link_target.is_dir() {
                    std::os::windows::fs::symlink_dir(&link_target, &to)
                        .with_context(|| format!("failed to create symlink at {:?}", to))?;
                } else {
                    std::os::windows::fs::symlink_file(&link_target, &to)
                        .with_context(|| format!("failed to create symlink at {:?}", to))?;
                }
            }
        } else {
            fs::copy(from, &to).with_context(|| format!("failed to copy file to {:?}", to))?;
        }
    }
    Ok(())
}

/// Runs sprocket for a test.
fn run_sprocket(test_path: &Path, working_test_directory: &Path) -> Result<CommandOutput> {
    debug!(test_path = %test_path.display(), "running Sprocket for test");
    let sprocket_exe = PathBuf::from(env!("CARGO_BIN_EXE_sprocket"));
    let args_path = test_path.join("args");
    let args_string = fs::read_to_string(&args_path)
        .with_context(|| format!("failed to read command at path {:?}", args_path))?;
    let args_string = args_string.replace("\r\n", "\n");
    let args = shlex::split(&format!("--skip-config-search {args_string}"))
        .ok_or_else(|| anyhow!("failed to split command args"))?;
    let mut command = Command::new(sprocket_exe);
    let config_root = TempDir::new().context("failed to create isolated config root")?;
    let cache_root = TempDir::new().context("failed to create isolated cache root")?;

    let env_path = test_path.join("env");

    let mut custom_envs = HashMap::new();
    if env_path.exists() {
        let env_string = fs::read_to_string(&env_path)
            .with_context(|| format!("failed to read env at path {env_path:?}"))?;

        for env in env_string
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            let Some((var, value)) = env.split_once('=') else {
                bail!("invalid env var `{env}` in path {env_path:?}")
            };

            custom_envs.insert(
                var.to_string(),
                shellexpand::full_with_context(
                    value,
                    || dirs::home_dir()?.into_os_string().into_string().ok(),
                    |var| {
                        if var == "CARGO_MANIFEST_DIR" {
                            // Used by the nested-input-expansion test
                            return Ok(Some(String::from(env!("CARGO_MANIFEST_DIR"))));
                        }

                        env::var(var).map(Some)
                    },
                )?
                .to_string(),
            );
        }
    }

    let env_config = resolve_env_config(test_path)?;
    if let Some(env_config) = env_config.as_ref() {
        // If an overridden config has been specified via environment variables,
        // synthesize a Sprocket config with that config.
        command.arg("--config");
        command.arg(env_config.path());
    }

    common::configure_child_llvm_profile(&mut command);
    command.current_dir(working_test_directory).args(args);
    let result = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(custom_envs)
        .env("SPROCKET_CONFIG_ROOT", config_root.path())
        .env("SPROCKET_CACHE_ROOT", cache_root.path())
        .env("RUST_LOG", "none")
        .env_remove("RUST_BACKTRACE")
        .spawn()
        .context("failed to spawn command")?
        .wait_with_output()
        .context("failed while waiting for command to finish")?;

    // Make sure the temporary config isn't dropped prematurely
    drop(env_config);

    Ok(CommandOutput {
        stdout: String::from_utf8(result.stdout).context("failed to convert stdout to string")?,
        stderr: String::from_utf8(result.stderr).context("failed to convert stderr to string")?,
        exit_code: result
            .status
            .code()
            .ok_or_else(|| anyhow!("failed to get status code"))?,
    })
}

/// Resolve a config file that incorporates optional overrides specified in
/// environment variables.
///
/// The current environment variables supported are:
///
/// - `SPROCKET_TEST_ENGINE_CONFIG`: a TOML-serialized [`wdl::engine::Config`]
///   that will be substituted in place of the default engine config for all of
///   the `run/` tests.
fn resolve_env_config(test_path: &Path) -> Result<Option<NamedTempFile>> {
    let mut config_overridden = false;
    let mut sprocket_config = sprocket::Config::default();
    // For `run` tests, allow overriding the engine config. We restrict the
    // override to this subset of tests in order to avoid messing with the
    // expected output for commands that format the config and therefore
    // expect the config to be exactly the default.
    if test_path.starts_with("tests/cli/run")
        && let Some(env_config) = env::var_os("SPROCKET_TEST_ENGINE_CONFIG")
    {
        sprocket_config.run.engine = toml_spanner::from_str(&fs::read_to_string(env_config)?)?;
        config_overridden = true;
    }

    if !config_overridden {
        Ok(None)
    } else {
        let config_str = sprocket_config.to_toml_string()?;
        let temp_config = tempfile::NamedTempFile::new()?;
        fs::write(temp_config.path(), config_str)?;
        Ok(Some(temp_config))
    }
}

/// Converts a Windows drive path to a drive-independent path with `/`
/// separators.
fn normalize_windows_drive_path(path: &str) -> String {
    let mut normalized = String::with_capacity(path.len() - 1);
    let mut previous_was_separator = false;

    for c in path[2..].chars() {
        if matches!(c, '\\' | '/') {
            if !previous_was_separator {
                normalized.push('/');
            }
            previous_was_separator = true;
        } else {
            normalized.push(c);
            previous_was_separator = false;
        }
    }

    normalized
}

/// Normalizes a string for OS platform differences and dynamic content.
fn normalize_string(input: &str, temp_dir: &Path, normalize_container_images: bool) -> String {
    let mut s = normalize_temp_dir(input, temp_dir)
        .replace("\r\n", "\n")
        .replace("\\r\\n", "\\n")
        .replace("sprocket.exe", "sprocket");

    // Normalize Windows OS error messages to their Unix equivalents.
    const WINDOWS_TO_UNIX_ERRORS: &[(&str, &str)] = &[
        (
            "The system cannot find the file specified. (os error 2)",
            "No such file or directory (os error 2)",
        ),
        (
            "The system cannot find the path specified. (os error 3)",
            "No such file or directory (os error 2)",
        ),
        (
            "Access is denied. (os error 5)",
            "Permission denied (os error 13)",
        ),
    ];

    for (windows, unix) in WINDOWS_TO_UNIX_ERRORS {
        s = s.replace(windows, unix);
    }

    let s = WINDOWS_DRIVE_PATH_PATTERN.replace_all(&s, |captures: &regex::Captures<'_>| {
        let path = normalize_windows_drive_path(&captures[1]);
        format!("`{path}`")
    });

    // Same as above, except for paths that were already normalized
    let s = TEMP_DIR_PATH_PATTERN.replace_all(&s, |captures: &regex::Captures<'_>| {
        let path = captures[1].replace('\\', "/");
        format!("`{path}`")
    });

    let s = UUID_PATTERN.replace_all(&s, "_UUID_");
    let s = TIMESTAMP_PATTERN.replace_all(&s, "_TIMESTAMP_");
    let s = if normalize_container_images {
        normalize_image_digests(&s)
    } else {
        // Not all tests should have their images normalized. The `run` tests
        // need their lockfiles untouched.
        s.to_string()
    };

    trim_trailing_whitespace(&s)
}

/// Replace native, JSON-escaped, slash-normalized, and canonical forms of the
/// temporary directory.
fn normalize_temp_dir(s: &str, temp_dir: &Path) -> String {
    let canonical_path = temp_dir
        .canonicalize()
        .expect("failed to get canonical path");

    let mut s = s.to_string();

    // The order here is significant.
    //
    // On macOS, `/var` is a symlink to `/private/var`, so the path returned by
    // `TempDir::new()` (e.g. `/var/folders/...`) differs from the path the OS
    // actually reports back in subprocess output (e.g.
    // `/private/var/folders/...`).
    for path in [&canonical_path, temp_dir] {
        let path_str = path.to_string_lossy();
        let escaped_path_str = path_str.replace('\\', "\\\\");
        let slash_path_str = path_str.replace('\\', "/");

        s = s
            .replace(escaped_path_str.as_str(), "_TEMP_DIR_")
            .replace(slash_path_str.as_str(), "_TEMP_DIR_")
            .replace(path_str.as_ref(), "_TEMP_DIR_");

        // Strip UNC prefixes
        if let Some(stripped_str) = path_str.strip_prefix(r"\\?\") {
            let escaped_stripped = stripped_str.replace('\\', "\\\\");
            let slash_stripped = stripped_str.replace('\\', "/");

            s = s
                .replace(escaped_stripped.as_str(), "_TEMP_DIR_")
                .replace(slash_stripped.as_str(), "_TEMP_DIR_")
                .replace(stripped_str, "_TEMP_DIR_");
        }
    }

    s
}

/// Replaces the mutable tags in the `dev lock` tests to placeholders.
fn normalize_image_digests(s: &str) -> String {
    static OCI_IMAGE_PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(.*?)://(.*?):(.*?)@sha256:[A-Za-z0-9]{64}").unwrap());
    static SYLABS_IMAGE_PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"library://(.*?):sha256.[A-Za-z0-9]{64}").unwrap());
    let s = OCI_IMAGE_PATTERN.replace_all(s, "$1://$2:$3@sha256:_IMAGE_DIGEST_");
    let s = SYLABS_IMAGE_PATTERN.replace_all(&s, "library://$1:sha256._IMAGE_DIGEST_");

    s.to_string()
}

/// Removes trailing horizontal whitespace and excess blank lines.
fn trim_trailing_whitespace(s: &str) -> String {
    let terminated = s.ends_with('\n') || s.ends_with('\r');
    let mut lines = s.lines().map(str::trim_end).collect::<Vec<_>>();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }

    let mut normalized = lines.join("\n");
    if terminated {
        normalized.push('\n');
    }
    normalized
}

/// Normalizes a path by replacing dynamic components (timestamps) with
/// placeholders.
fn normalize_path(path: &Path) -> PathBuf {
    let path_str = path.to_string_lossy();
    let normalized = TIMESTAMP_PATTERN.replace_all(&path_str, "_TIMESTAMP_");
    PathBuf::from(normalized.as_ref())
}

/// Returns true if the file is a binary file that should only be checked for
/// existence.
fn is_binary_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| BINARY_EXTENSIONS.contains(&ext))
}

/// Returns true if the path's contents are inherently run-specific and should
/// only be checked for existence.
fn is_existence_only(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| EXISTENCE_ONLY_FILES.contains(&name))
}

/// Returns true if the path is a symlink.
fn is_symlink(base_path: &Path, relative_path: &Path) -> bool {
    let full_path = base_path.join(relative_path);
    full_path.symlink_metadata().is_ok_and(|m| m.is_symlink())
}

/// Normalizes the expected outputs directory for stable comparison.
///
/// This function:
///
/// 1. Removes transient files (e.g., SQLite `-shm`, `-wal` files)
/// 2. Zeroes out binary files so they exist but have no content to compare
/// 3. Replaces textual existence-only files with a canonical placeholder
/// 4. Updates symlink targets to replace timestamps with `_TIMESTAMP_`
/// 5. Renames timestamp directories to `_TIMESTAMP_`
fn normalize_expected_outputs(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }

    // Remove transient files and zero out binary files
    for entry in WalkDir::new(path).follow_links(false).into_iter() {
        let entry = entry?;
        if entry.file_type().is_file() {
            let name = entry.file_name().to_string_lossy();

            if TRANSIENT_SUFFIXES
                .iter()
                .any(|suffix| name.ends_with(suffix))
            {
                fs::remove_file(entry.path())?;
            } else if is_binary_file(entry.path()) {
                fs::write(entry.path(), b"")?;
            } else if is_existence_only(entry.path()) {
                fs::write(entry.path(), EXISTENCE_ONLY_PLACEHOLDER)?;
            }
        }
    }

    // Update symlink targets to normalize timestamps
    for entry in WalkDir::new(path).follow_links(false).into_iter() {
        let entry = entry?;
        if entry.file_type().is_symlink() {
            let link_path = entry.path();
            let target = fs::read_link(link_path)?;
            let target_str = target.to_string_lossy();
            if TIMESTAMP_PATTERN.is_match(&target_str) {
                let normalized_target = TIMESTAMP_PATTERN.replace_all(&target_str, "_TIMESTAMP_");
                fs::remove_file(link_path)?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(normalized_target.as_ref(), link_path)?;
                #[cfg(windows)]
                {
                    let normalized_path = PathBuf::from(normalized_target.as_ref());
                    if normalized_path.is_dir() {
                        std::os::windows::fs::symlink_dir(normalized_target.as_ref(), link_path)?;
                    } else {
                        std::os::windows::fs::symlink_file(normalized_target.as_ref(), link_path)?;
                    }
                }
            }
        }
    }

    // Collect directories to rename (depth-first to handle nested timestamps)
    let dirs_to_rename = WalkDir::new(path)
        .follow_links(false)
        .contents_first(true)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_type().is_dir() && TIMESTAMP_PATTERN.is_match(&e.file_name().to_string_lossy())
        })
        .map(|e| e.path().to_path_buf())
        .collect::<Vec<_>>();

    // Rename directories
    for dir in dirs_to_rename {
        let parent = dir.parent().context("directory should have parent")?;
        let new_path = parent.join("_TIMESTAMP_");
        if new_path.exists() {
            fs::remove_dir_all(&new_path)?;
        }
        fs::rename(&dir, &new_path)?;
    }

    Ok(())
}

/// Normalizes temp dir paths inside text files copied into the expected outputs
/// directory during `BLESS`.
///
/// `recursive_copy` preserves file contents verbatim. If a task wrote the temp
/// directory path into an output file, blessing would store that one-run
/// absolute path and every future comparison would fail. This function rewrites
/// any such occurrences with `_TEMP_DIR_`.
fn normalize_output_files(
    outputs_dir: &Path,
    temp_dir: &Path,
    normalize_container_images: bool,
) -> Result<()> {
    for entry in WalkDir::new(outputs_dir)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
    {
        let path = entry.path();
        if is_binary_file(path) {
            continue;
        }
        if let Ok(contents) = fs::read_to_string(path) {
            let normalized = normalize_string(&contents, temp_dir, normalize_container_images);
            if normalized != contents {
                fs::write(path, normalized)
                    .with_context(|| format!("failed to normalize output file {path:?}"))?;
            }
        }
    }
    Ok(())
}

/// Compares the contents in the expected file with the actual test results.
fn compare_results(
    expected_path: &Path,
    actual: &str,
    temp_dir: &Path,
    normalize_container_images: bool,
) -> Result<()> {
    let expected = fs::read_to_string(expected_path)
        .with_context(|| format!("failed to read result file {expected_path:?}"))?;

    let expected = normalize_string(&expected, temp_dir, normalize_container_images);
    let actual = normalize_string(actual, temp_dir, normalize_container_images);
    if expected != actual {
        bail!(
            "result from `{}` is not as expected:\nafter normalization:\n{}",
            expected_path.display(),
            StrComparison::new(&expected, &actual)
        )
    }

    Ok(())
}

/// Compares the contents of two text files.
fn compare_files(
    expected_path: &Path,
    actual_path: &Path,
    temp_dir: &Path,
    normalize_container_images: bool,
) -> Result<()> {
    let actual = fs::read_to_string(actual_path)
        .with_context(|| format!("failed to read actual file {actual_path:?}"))?;
    compare_results(expected_path, &actual, temp_dir, normalize_container_images)
}

/// Builds a list of entry paths in a directory relative to the directory's
/// path. Paths are normalized to replace dynamic components (e.g., timestamps)
/// with placeholders like `_TIMESTAMP_` for stable comparison.
///
/// Symlinks are included for existence checking but their content is not
/// compared. Binary files are similarly included for existence but skipped for
/// content comparison. Transient files (e.g., SQLite `-shm`, `-wal`) are
/// excluded entirely.
///
/// Returns a list of tuples: `(normalized_path, original_path)` so we can use
/// the original path to read file contents while comparing normalized paths.
fn build_relative_path_list(path: &Path) -> Result<Vec<(PathBuf, PathBuf)>> {
    if !path.exists() {
        return Ok(Vec::new());
    }

    let is_transient = |name: &str| {
        TRANSIENT_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
    };

    let mut path_list = WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_type().is_dir())
        .filter(|e| !is_transient(&e.file_name().to_string_lossy()))
        .map(|e| {
            let relative = e.path().strip_prefix(path).unwrap().to_path_buf();
            let normalized = normalize_path(&relative);
            (normalized, relative)
        })
        .collect::<Vec<_>>();

    path_list.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(path_list)
}

/// Recursively compares the contents of two paths.
///
/// Paths are normalized before comparison so that dynamic components like
/// timestamps match their `_TIMESTAMP_` placeholders in expected outputs.
/// Binary files (e.g., `.db`) are only checked for existence, not content.
fn recursive_compare(
    expected_path: &Path,
    actual_path: &Path,
    temp_dir: &Path,
    normalize_container_images: bool,
) -> Result<()> {
    use std::collections::HashMap;
    use std::collections::HashSet;

    let expected_list = build_relative_path_list(expected_path)?;
    let actual_list = build_relative_path_list(actual_path)?;

    let expected_set = expected_list.iter().map(|(n, _)| n).collect::<HashSet<_>>();
    let actual_set = actual_list.iter().map(|(n, _)| n).collect::<HashSet<_>>();

    if expected_set != actual_set {
        let matches = expected_set.intersection(&actual_set).collect::<Vec<_>>();
        let missing = expected_set.difference(&actual_set).collect::<Vec<_>>();
        let unexpected = actual_set.difference(&expected_set).collect::<Vec<_>>();

        bail!(
            r#"expected and actual outputs do not contain the same files
__MATCHES_FOUND__
{:?}

__EXPECTED_BUT_NOT_FOUND__
{:?}

__UNEXPECTED_FILES_FOUND__
{:?}"#,
            matches,
            missing,
            unexpected
        );
    }

    let actual_map = actual_list.into_iter().collect::<HashMap<_, _>>();

    let failed_comparisons = expected_list
        .iter()
        .filter(|(normalized, expected_original)| {
            !is_binary_file(normalized)
                && !is_existence_only(normalized)
                && !is_symlink(expected_path, expected_original)
        })
        .filter_map(|(normalized, expected_original)| {
            let expected_full_path = expected_path.join(expected_original);
            let actual_original = actual_map.get(normalized).expect("path should exist");
            let actual_full_path = actual_path.join(actual_original);
            compare_files(
                &expected_full_path,
                &actual_full_path,
                temp_dir,
                normalize_container_images,
            )
            .err()
        })
        .collect::<Vec<_>>();

    if !failed_comparisons.is_empty() {
        let errors = failed_comparisons
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        bail!("output files did not match:\n{errors}");
    }

    Ok(())
}

/// Compares the result of the command output with the expected baseline.
fn compare_test_results(
    test_path: &Path,
    test_name: &str,
    working_test_directory: &Path,
    command_output: &CommandOutput,
) -> Result<()> {
    let expected_output_dir = test_path.join("outputs");
    let expected_stderr_file = test_path.join("stderr");
    let expected_stdout_file = test_path.join("stdout");
    let expected_exit_code_file = test_path.join("exit_code");
    let expects_outputs = expected_output_dir.is_dir();

    // `dev lock` tests need their container image digests normalized, but
    // lockfiles in `run` tests should be untouched.
    let test_name_normalized = test_name.replace('\\', "/");
    let normalize_container_images = !test_name_normalized.starts_with("run/");

    if env::var_os("BLESS").is_some() {
        fs::write(
            &expected_stderr_file,
            normalize_string(
                &command_output.stderr,
                working_test_directory,
                normalize_container_images,
            ),
        )
        .context("failed to write stderr output")?;
        fs::write(
            &expected_stdout_file,
            normalize_string(
                &command_output.stdout,
                working_test_directory,
                normalize_container_images,
            ),
        )
        .context("failed to write stdout output")?;
        fs::remove_dir_all(&expected_output_dir).unwrap_or_default();
        fs::write(
            &expected_exit_code_file,
            command_output.exit_code.to_string(),
        )
        .context("failed to write exit code")?;

        // Only re-bless outputs if the test already had an outputs directory
        if expects_outputs {
            recursive_copy(working_test_directory, &expected_output_dir).context(
                "failed to copy output files from test results to setup new expected outputs",
            )?;
            normalize_expected_outputs(&expected_output_dir)
                .context("failed to normalize expected outputs")?;
            // Normalize temp dir paths inside any text files copied into
            // outputs/ during BLESS. `recursive_copy` preserves
            // file contents verbatim, so any file that captured the
            // temp path will embed a one-run absolute
            // path that future comparisons will never match.
            normalize_output_files(
                &expected_output_dir,
                working_test_directory,
                normalize_container_images,
            )
            .context("failed to normalize output file contents")?;
        }
    }
    compare_results(
        &expected_stderr_file,
        &command_output.stderr,
        working_test_directory,
        normalize_container_images,
    )?;
    compare_results(
        &expected_stdout_file,
        &command_output.stdout,
        working_test_directory,
        normalize_container_images,
    )?;

    if expects_outputs {
        recursive_compare(
            &expected_output_dir,
            working_test_directory,
            working_test_directory,
            normalize_container_images,
        )?;
    }

    // https://github.com/stjude-rust-labs/sprocket/issues/861
    if test_name == "run/missing-required-array-input"
        && working_test_directory.join("out").exists()
    {
        bail!("invalid CLI inputs shouldn't produce an output directory")
    }

    compare_results(
        &expected_exit_code_file,
        &command_output.exit_code.to_string(),
        working_test_directory,
        normalize_container_images,
    )?;
    Ok(())
}

/// Verifies that existence-only fixtures are stable across blessing while
/// their presence remains part of recursive comparison.
fn test_existence_only_file_normalization() -> Result<()> {
    let expected = TempDir::new().context("failed to create expected output directory")?;
    let actual = TempDir::new().context("failed to create actual output directory")?;
    let expected_metrics = expected.path().join("metrics.json");
    let actual_metrics = actual.path().join("metrics.json");

    fs::write(
        &expected_metrics,
        r#"{"run":{"name":"random-run","wall_time_ms":123}}"#,
    )?;

    normalize_expected_outputs(expected.path())?;
    assert_eq!(
        fs::read_to_string(&expected_metrics)?,
        EXISTENCE_ONLY_PLACEHOLDER
    );

    let first = fs::read(&expected_metrics)?;
    normalize_expected_outputs(expected.path())?;
    assert_eq!(fs::read(&expected_metrics)?, first);

    fs::write(
        &actual_metrics,
        r#"{"run":{"name":"different-run","wall_time_ms":987}}"#,
    )?;
    recursive_compare(expected.path(), actual.path(), actual.path(), false)?;

    fs::remove_file(&actual_metrics)?;
    assert!(recursive_compare(expected.path(), actual.path(), actual.path(), false).is_err());

    Ok(())
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let args = libtest_mimic::Arguments::from_args();

    let test_root = Path::new("tests/cli");
    let tests = find_tests(test_root);

    let mut trials = tests
        .into_iter()
        .map(|test| {
            let name = get_test_name(&test, test_root);
            Trial::test(name.clone(), move || {
                run_test(&test, name).map_err(Into::into)
            })
        })
        .collect::<Vec<_>>();

    trials.push(Trial::test("harness/existence-only-files", || {
        test_existence_only_file_normalization().map_err(Into::into)
    }));

    trials.push(Trial::test("check/json-report", || {
        test_json_report().map_err(Into::into)
    }));

    trials.push(Trial::test("check/json-baseline", || {
        test_json_baseline().map_err(Into::into)
    }));

    libtest_mimic::run(&args, trials).exit();
}

/// Exercises the JSON CLI boundary with portable, locally created sources.
fn test_json_report() -> Result<()> {
    use serde_json::Value;

    fn has_rule(report: &Value, rule: &str) -> bool {
        report["files"][0]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["rule"] == rule)
    }

    let temp_root = env::temp_dir();
    // On Unix the child's working directory resolves symlinks such as macOS's
    // /var.
    #[cfg(unix)]
    let temp_root = temp_root.canonicalize()?;
    let dir = TempDir::new_in(temp_root)?;
    let clean = dir.path().join("clean.wdl");
    let lint_source = dir.path().join("lint.wdl");
    let broken = dir.path().join("broken.wdl");
    let importing = dir.path().join("importing.wdl");
    let imported = dir.path().join("imported.wdl");
    let config = dir.path().join("sprocket.toml");
    let clean_text = "version 1.1\nworkflow clean {}\n";
    let lint_text =
        "version 1.1\nworkflow test {\n    input {\n        Int unused_value\n    }\n}\n";
    fs::write(&clean, clean_text)?;
    fs::write(&lint_source, lint_text)?;
    fs::write(&broken, "version 1.1\nworkflow broken {\n")?;
    fs::write(
        &importing,
        "version 1.1\nimport \"imported.wdl\" as imported\nworkflow main {}\n",
    )?;
    fs::write(&imported, lint_text)?;
    fs::write(
        &config,
        "[common]\nreport_mode = \"json\"\n[check]\nunknown_key = true\n",
    )?;

    let run = |args: &[&str]| -> Result<std::process::Output> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sprocket"));
        common::configure_child_llvm_profile(&mut command);
        Ok(command
            .current_dir(dir.path())
            .env("SPROCKET_CONFIG_ROOT", dir.path())
            .env("SPROCKET_CACHE_ROOT", dir.path().join("cache"))
            .env("RUST_LOG", "sprocket::commands::check=info")
            .args(args)
            .output()?)
    };
    let parse = |output: &std::process::Output| -> Result<Value> {
        let stdout = std::str::from_utf8(&output.stdout)?;
        let mut stream = serde_json::Deserializer::from_str(stdout).into_iter::<Value>();
        let value = stream
            .next()
            .ok_or_else(|| anyhow!("missing JSON report"))??;
        if stream.next().is_some() {
            bail!("stdout contains more than one JSON value");
        }
        Ok(value)
    };

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "check",
        "clean.wdl",
        "lint.wdl",
    ])?;
    assert!(output.status.success());
    let report = parse(&output)?;
    assert_eq!(report["schema_version"].as_u64(), Some(1));
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    for (index, (file, (path, text))) in files
        .iter()
        .zip([(&clean, clean_text), (&lint_source, lint_text)])
        .enumerate()
    {
        assert_eq!(file["source"], path.to_str().unwrap());
        assert_eq!(file["hash"]["algorithm"], "blake3");
        assert_eq!(
            file["hash"]["value"],
            blake3::hash(text.as_bytes()).to_hex().as_str()
        );
        if index == 0 {
            assert_eq!(file["diagnostics"], serde_json::json!([]));
        } else {
            assert_eq!(file["diagnostics"][0]["rule"], "UnusedInput");
        }
    }

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "check",
        "clean.wdl",
    ])?;
    assert!(output.status.success());
    let clean_report = parse(&output)?;
    assert_eq!(clean_report["schema_version"].as_u64(), Some(1));
    assert_eq!(clean_report["files"].as_array().unwrap().len(), 1);
    assert_eq!(
        clean_report["files"][0]["diagnostics"],
        serde_json::json!([])
    );

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "lint",
        "lint.wdl",
    ])?;
    assert!(output.status.success());
    let report = parse(&output)?;
    let diagnostic = report["files"][0]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|diagnostic| diagnostic["rule"] == "UnusedInput")
        .unwrap();
    let start = lint_text.find("unused_value").unwrap();
    assert_eq!(diagnostic["rule"], "UnusedInput");
    assert_eq!(diagnostic["severity"], "warning");
    assert_eq!(diagnostic["labels"][0]["start"], start);
    assert_eq!(diagnostic["labels"][0]["end"], start + "unused_value".len());
    assert_eq!(diagnostic["labels"][0]["primary"], true);
    assert!(!std::str::from_utf8(&output.stderr)?.contains("UnusedInput"));

    let output = run(&[
        "--skip-config-search",
        "--config",
        "sprocket.toml",
        "lint",
        "lint.wdl",
    ])?;
    assert!(output.status.success());
    assert!(has_rule(&parse(&output)?, "UnusedInput"));
    assert!(std::str::from_utf8(&output.stderr)?.contains("unknown configuration field"));

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "check",
        "--deny-warnings",
        "lint.wdl",
    ])?;
    assert_eq!(output.status.code(), Some(1));
    let report = parse(&output)?;
    assert!(has_rule(&report, "UnusedInput"));
    assert_eq!(
        report["files"][0]["diagnostics"].as_array().unwrap().len(),
        1
    );
    assert!(std::str::from_utf8(&output.stderr)?.contains("failing due to 1 warning"));

    let output = run(&[
        "--skip-config-search",
        "--config",
        "sprocket.toml",
        "--report-mode",
        "one-line",
        "lint",
        "lint.wdl",
    ])?;
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(std::str::from_utf8(&output.stderr)?.contains("UnusedInput"));

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "lint",
        "--deny-warnings",
        "lint.wdl",
    ])?;
    assert_eq!(output.status.code(), Some(1));
    assert!(has_rule(&parse(&output)?, "UnusedInput"));
    assert!(std::str::from_utf8(&output.stderr)?.contains("failing due to"));

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "lint",
        "--note",
        "UnusedInput",
        "--deny-notes",
        "lint.wdl",
    ])?;
    assert_eq!(output.status.code(), Some(1));
    let report = parse(&output)?;
    assert!(
        report["files"][0]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["rule"] == "UnusedInput"
                && diagnostic["severity"] == "note")
    );

    let output = run(&[
        "--skip-config-search",
        "--color",
        "always",
        "--report-mode",
        "json",
        "lint",
        "--hide-warnings",
        "lint.wdl",
    ])?;
    assert!(output.status.success());
    assert_eq!(
        parse(&output)?["files"][0]["diagnostics"],
        serde_json::json!([])
    );
    assert!(!output.stdout.contains(&0x1B));

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "lint",
        "--off",
        "UnusedInput",
        "lint.wdl",
    ])?;
    assert!(output.status.success());
    assert!(!has_rule(&parse(&output)?, "UnusedInput"));

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "lint",
        "--suppress-imports",
        "importing.wdl",
    ])?;
    assert!(output.status.success());
    let report = parse(&output)?;
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert!(files.iter().any(|file| {
        file["source"] == imported.to_str().unwrap() && file["diagnostics"] == serde_json::json!([])
    }));

    let runtime = tokio::runtime::Runtime::new()?;
    let remote = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let app = axum::Router::new().route(
            "/remote.wdl",
            axum::routing::get(move || async move { lint_text }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok::<_, std::io::Error>(format!("http://{addr}/remote.wdl"))
    })?;
    fs::write(
        &importing,
        format!("version 1.1\nimport \"{remote}\" as imported\nworkflow main {{}}\n"),
    )?;
    for (args, expect_remote) in [
        (vec!["importing.wdl"], false),
        (vec!["--show-remote-diagnostics", "importing.wdl"], true),
    ] {
        let mut command = vec!["--skip-config-search", "--report-mode", "json", "check"];
        command.extend_from_slice(&args);
        let output = run(&command)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report = parse(&output)?;
        assert!(!std::str::from_utf8(&output.stderr)?.contains("UnusedInput"));
        let entry = report["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["source"] == remote);
        assert_eq!(entry.is_some(), expect_remote);
        if let Some(entry) = entry {
            assert_eq!(entry["diagnostics"][0]["rule"], "UnusedInput");
        }
    }

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "check",
        "broken.wdl",
    ])?;
    assert_eq!(output.status.code(), Some(1));
    let report = parse(&output)?;
    let diagnostic = &report["files"][0]["diagnostics"][0];
    assert_eq!(diagnostic["severity"], "error");
    assert_eq!(diagnostic.get("rule"), Some(&Value::Null));
    assert!(!diagnostic["message"].as_str().unwrap().trim().is_empty());
    for key in ["help", "fix"] {
        let text = diagnostic.get(key).unwrap();
        assert!(text.is_null() || text.is_string());
    }
    assert!(std::str::from_utf8(&output.stderr)?.contains("failing due to"));

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "check",
        "missing.wdl",
    ])?;
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());

    let invalid_config = dir.path().join("invalid.toml");
    fs::write(&invalid_config, "[common\n")?;
    let output = run(&[
        "--skip-config-search",
        "--config",
        "invalid.toml",
        "--report-mode",
        "json",
        "check",
        "clean.wdl",
    ])?;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "lint",
        "--generate-baseline",
        "lint.wdl",
    ])?;
    assert!(output.status.success());
    let baseline_path = dir.path().join("sprocket-baseline.toml");
    assert_eq!(
        parse(&output)?,
        serde_json::json!({
            "schema_version": 1,
            "baseline": {
                "path": fs::canonicalize(&baseline_path)?,
                "entry_count": wdl::lint::Baseline::load(&baseline_path)?.entries().len(),
            }
        })
    );

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "lint",
        "lint.wdl",
    ])?;
    assert!(output.status.success());
    assert!(!has_rule(&parse(&output)?, "UnusedInput"));

    fs::write(&lint_source, clean_text)?;
    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "lint",
        "lint.wdl",
    ])?;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(parse(&output)?["files"].as_array().unwrap().len(), 1);
    assert!(std::str::from_utf8(&output.stderr)?.contains("stale"));

    Ok(())
}

/// Checks baseline generation output and ensures write failures emit no
/// summary.
fn test_json_baseline() -> Result<()> {
    let dir = TempDir::new()?;
    let source = dir.path().join("source.wdl");
    let baseline_path = dir.path().join("sprocket-baseline.toml");
    fs::write(
        &source,
        "version 1.1\nworkflow test {\n    input {\n        Int unused_value\n    }\n}\n",
    )?;

    let run = |args: &[&str]| -> Result<std::process::Output> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sprocket"));
        common::configure_child_llvm_profile(&mut command);
        Ok(command
            .current_dir(dir.path())
            .env("SPROCKET_CONFIG_ROOT", dir.path())
            .env("SPROCKET_CACHE_ROOT", dir.path().join("cache"))
            .args(args)
            .output()?)
    };

    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "lint",
        "--generate-baseline",
        "source.wdl",
    ])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let saved = wdl::lint::Baseline::load(&baseline_path)?;
    assert!(!saved.entries().is_empty());
    assert!(baseline_path.is_file());
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(summary["schema_version"].as_u64(), Some(1));
    assert!(Path::new(summary["baseline"]["path"].as_str().unwrap()).is_absolute());
    assert_eq!(
        summary,
        serde_json::json!({
            "schema_version": 1,
            "baseline": {
                "path": fs::canonicalize(&baseline_path)?,
                "entry_count": saved.entries().len(),
            }
        })
    );
    assert!(std::str::from_utf8(&output.stderr)?.contains("Generated baseline with"));

    fs::write(&source, "version 1.1\nworkflow clean {}\n")?;
    let output = run(&[
        "--skip-config-search",
        "--report-mode",
        "json",
        "check",
        "--generate-baseline",
        "source.wdl",
    ])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(summary["schema_version"].as_u64(), Some(1));
    assert_eq!(
        summary,
        serde_json::json!({
            "schema_version": 1,
            "baseline": {
                "path": fs::canonicalize(&baseline_path)?,
                "entry_count": 0,
            }
        })
    );
    assert_eq!(
        wdl::lint::Baseline::load(&baseline_path)?.entries().len(),
        0
    );

    fs::write(
        dir.path().join("sprocket.toml"),
        "[check]\nbaseline = \"missing/baseline.toml\"\n",
    )?;
    let output = run(&[
        "--skip-config-search",
        "--config",
        "sprocket.toml",
        "--report-mode",
        "json",
        "lint",
        "--generate-baseline",
        "source.wdl",
    ])?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(std::str::from_utf8(&output.stderr)?.contains("failed to write baseline file"));
    assert!(!dir.path().join("missing/baseline.toml").exists());

    fs::write(
        &source,
        "version 1.1\nworkflow test { input { Int unused_value } }\n",
    )?;
    let output = run(&[
        "--skip-config-search",
        "lint",
        "--generate-baseline",
        "source.wdl",
    ])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    assert!(std::str::from_utf8(&output.stderr)?.contains("Generated baseline with"));
    assert!(baseline_path.exists());

    Ok(())
}
