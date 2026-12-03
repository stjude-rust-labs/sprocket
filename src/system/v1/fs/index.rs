//! Index creation and management for run outputs.

use std::collections::HashSet;
use std::fmt;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;

use anyhow::Context as _;
use anyhow::Result;
use anyhow::anyhow;
use thiserror::Error;
use uuid::Uuid;
use wdl::engine::Outputs;
use wdl::engine::PrimitiveValue;
use wdl::engine::Value;

use crate::system::v1::db::Database;
use crate::system::v1::db::retry_on_lock;
use crate::system::v1::fs::FileSystemLock;
use crate::system::v1::fs::OutputDirectory;
use crate::system::v1::fs::RunDirectory;

/// Files to always symlink from execution directory to index directory.
const DEFAULT_SYMLINK_FILES: &[&str] = &["outputs.json"];

/// The prefix of the temporary name that a symlink is created under before it
/// is renamed into place.
const TEMP_LINK_PREFIX: &str = ".sprocket-";

/// The suffix of the temporary name that a symlink is created under before it
/// is renamed into place.
const TEMP_LINK_SUFFIX: &str = ".tmp";

/// The name of the lock file, in the root of an output directory, that
/// serializes changes to the index.
pub const INDEX_LOCK_FILE_NAME: &str = ".index.lock";

/// An error encountered while validating a user-supplied index path.
#[derive(Debug, Error)]
pub enum IndexPathError {
    /// The index path did not contain any path components.
    #[error("an index path cannot be empty")]
    Empty,
    /// The index path was absolute.
    #[error(
        "index path `{0}` cannot be absolute; index paths are relative to the `index` directory \
         of the output directory"
    )]
    Absolute(String),
    /// The index path contained a `.` or `..` component.
    #[error("index path `{0}` cannot contain `.` or `..` components")]
    NotNormalized(String),
}

/// A user-supplied path within the index directory of an output directory.
///
/// Run outputs are indexed at `<output directory>/index/<index path>`, so an
/// index path is always relative and never escapes the index directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexPath(PathBuf);

impl IndexPath {
    /// Gets the index path as a [`Path`].
    ///
    /// The returned path is relative to the index directory of an output
    /// directory.
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

impl FromStr for IndexPath {
    type Err = IndexPathError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut path = PathBuf::new();
        for component in Path::new(s).components() {
            match component {
                Component::Normal(component) => path.push(component),
                Component::Prefix(_) | Component::RootDir => {
                    return Err(IndexPathError::Absolute(s.to_string()));
                }
                Component::CurDir | Component::ParentDir => {
                    return Err(IndexPathError::NotNormalized(s.to_string()));
                }
            }
        }

        if path.as_os_str().is_empty() {
            return Err(IndexPathError::Empty);
        }

        Ok(Self(path))
    }
}

impl fmt::Display for IndexPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{path}", path = self.0.display())
    }
}

/// Create or replace a symlink using relative paths for portability.
///
/// The symlink is created under a temporary name in the same directory and
/// then renamed over `link`, so `link` always refers to either the old target
/// or the new one.
///
/// Fails if `link` exists and is not a symlink.
pub fn create_or_resymlink(link: &Path, target: &Path) -> Result<()> {
    let link_parent = link
        .parent()
        .ok_or_else(|| anyhow!("link path `{}` has no parent directory", link.display()))?;

    let relative_target = pathdiff::diff_paths(target, link_parent).ok_or_else(|| {
        anyhow!(
            "cannot create relative path from `{}` to `{}`",
            target.display(),
            link.display()
        )
    })?;

    // The temporary name does not include the link's name so that it stays
    // within file name length limits
    let temp = link_parent.join(format!(
        "{TEMP_LINK_PREFIX}{uuid}{TEMP_LINK_SUFFIX}",
        uuid = Uuid::new_v4().simple()
    ));

    create_symlink(&relative_target, target, &temp).map_err(|e| {
        anyhow!(
            "failed to create symlink `{}` -> `{}` ({})",
            temp.display(),
            relative_target.display(),
            e
        )
    })?;

    // Check right before the rename to leave as little time as possible for a
    // regular file to replace the link
    let result = match std::fs::symlink_metadata(link) {
        Ok(metadata) if !metadata.file_type().is_symlink() => Err(anyhow!(
            "cannot create symlink `{link}`: the path exists and is not a symlink",
            link = link.display()
        )),
        _ => replace_symlink(&temp, link).map_err(|e| {
            anyhow!(
                "failed to replace symlink `{}` -> `{}` ({})",
                link.display(),
                relative_target.display(),
                e
            )
        }),
    };

    if result.is_err() {
        let _ = remove_symlink(&temp);
    }

    result
}

/// Creates a symlink at `link` that points to `relative_target`.
///
/// `target` is the absolute path of the target; Windows uses it to choose
/// between a file and a directory symlink.
#[cfg_attr(unix, allow(unused_variables))]
fn create_symlink(relative_target: &Path, target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(relative_target, link)
    }

    #[cfg(windows)]
    {
        if target.is_dir() {
            std::os::windows::fs::symlink_dir(relative_target, link)
        } else {
            std::os::windows::fs::symlink_file(relative_target, link)
        }
    }
}

/// Renames the symlink at `from` over the symlink at `to`.
///
/// On Unix the rename atomically replaces `to`. Windows cannot rename over a
/// directory symlink, so if the first rename fails and `to` is a symlink, it
/// is removed and the rename is tried again.
fn replace_symlink(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) => match std::fs::symlink_metadata(to) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                match remove_symlink(to) {
                    Ok(()) => {}
                    // Another process removed the symlink first
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }

                std::fs::rename(from, to)
            }
            _ => Err(e),
        },
    }
}

/// Removes a symlink to a file or a directory.
fn remove_symlink(path: &Path) -> std::io::Result<()> {
    // Windows removes directory symlinks with `remove_dir`
    std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
}

/// Acquires the lock on the index of an output directory before changing it.
///
/// An index symlink and its database entry are written separately, so
/// concurrent runs that index to the same name must take turns or the latest
/// database entry may not match the symlink.
///
/// This lock is separate from the one that run setup holds, so new runs do not
/// wait for index updates. Waiting does not block the thread, so an interrupt
/// can stop it.
async fn lock_index(output_dir: &OutputDirectory) -> Result<FileSystemLock> {
    FileSystemLock::acquire_file(output_dir.root().join(INDEX_LOCK_FILE_NAME))
        .await
        .context("failed to acquire lock on the index")
}

/// Removes temporary symlinks that were left in `dir` when a process exited
/// between creating a temporary symlink and renaming it into place.
///
/// The caller must hold the index lock so that no other process is in the
/// middle of replacing a symlink in `dir`.
fn remove_abandoned_temp_links(dir: &Path) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!(
                "failed to read directory `{dir}` to remove temporary symlinks: {e}",
                dir = dir.display()
            );
            return;
        }
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let is_temp_name = name.to_str().is_some_and(|name| {
            name.starts_with(TEMP_LINK_PREFIX) && name.ends_with(TEMP_LINK_SUFFIX)
        });

        // `DirEntry::file_type` does not follow symlinks
        if !is_temp_name || !entry.file_type().is_ok_and(|t| t.is_symlink()) {
            continue;
        }

        let path = entry.path();
        if let Err(e) = remove_symlink(&path) {
            tracing::warn!(
                "failed to remove temporary symlink `{path}`: {e}",
                path = path.display()
            );
        }
    }
}

/// Resolves a run output path to an absolute path.
///
/// Relative paths are joined onto the run directory and symlinks within the
/// parent directory of the path are resolved, which allows the result to be
/// compared against the root of an output directory. The final component is
/// never resolved, so an output that is itself a symlink is indexed where it
/// was produced.
fn resolve_output_path(run_dir: &RunDirectory, path: &Path) -> Result<PathBuf> {
    let path = run_dir.root().join(path);

    let parent = path.parent().ok_or_else(|| {
        anyhow!(
            "path `{path}` has no parent directory",
            path = path.display()
        )
    })?;
    let file_name = path
        .file_name()
        .ok_or_else(|| anyhow!("path `{path}` has no file name", path = path.display()))?;

    let parent = std::fs::canonicalize(parent).map_err(|e| {
        anyhow!(
            "failed to resolve directory `{parent}` ({e})",
            parent = parent.display()
        )
    })?;

    Ok(parent.join(file_name))
}

/// Symlink a single run output into the index directory and log it to the
/// database.
///
/// Both `output_dir` and `target` must be absolute; `relative_target` is
/// `target` relative to `output_dir`.
async fn symlink_and_log(
    db: &dyn Database,
    run_id: Uuid,
    output_dir: &OutputDirectory,
    index_path: &IndexPath,
    target: &Path,
    relative_target: &str,
) -> Result<()> {
    let file_name = target
        .file_name()
        .ok_or_else(|| anyhow!("invalid file path `{target}`", target = target.display()))?;

    let link = output_dir.index_dir(index_path).join(file_name);

    create_or_resymlink(&link, target)?;

    let relative_link = output_dir.make_relative_to(&link).ok_or_else(|| {
        anyhow!(
            "index entry `{link}` is not within the output directory `{root}`",
            link = link.display(),
            root = output_dir.root().display()
        )
    })?;

    retry_on_lock(|| db.create_index_log_entry(run_id, &relative_link, relative_target)).await?;

    Ok(())
}

/// Create index entries for a completed run.
///
/// Returns the index directory of the run relative to the output directory.
///
/// Outputs that reside outside of the output directory (e.g. a `File` input
/// passed straight through to an output) cannot be recorded relative to the
/// output directory, which the provenance database and the index symlinks
/// require; such outputs are logged and left out of the index.
pub async fn create_index_entries(
    db: &dyn Database,
    run_id: Uuid,
    run_dir: &RunDirectory,
    index_path: &IndexPath,
    outputs: &Outputs,
) -> Result<String> {
    // The root of the output directory may be relative (e.g. `./out`) while the
    // paths of the outputs are absolute, so resolve the root before comparing
    // the two.
    let output_dir = run_dir.output_directory().canonicalize().with_context(|| {
        format!(
            "failed to resolve output directory `{root}`",
            root = run_dir.output_directory().root().display()
        )
    })?;

    let _lock = lock_index(&output_dir).await?;

    let index_dir = output_dir
        .ensure_index_dir(index_path)
        .map_err(|e| anyhow!("failed to create index directory for `{index_path}` ({e})"))?;

    remove_abandoned_temp_links(&index_dir);

    let relative_index_dir = output_dir.make_relative_to(&index_dir).ok_or_else(|| {
        anyhow!(
            "index directory `{index_dir}` is not within the output directory `{root}`",
            index_dir = index_dir.display(),
            root = output_dir.root().display()
        )
    })?;

    let mut files_to_symlink: Vec<PathBuf> =
        DEFAULT_SYMLINK_FILES.iter().map(PathBuf::from).collect();

    for (_, value) in outputs.iter() {
        extract_symlink_paths(value, &mut files_to_symlink);
    }

    let mut had_errors = false;

    for file_path in files_to_symlink {
        let target = match resolve_output_path(run_dir, &file_path) {
            Ok(target) if target.exists() => target,
            Ok(target) => {
                tracing::error!(
                    "failed to create index entry for `{file_path}`: target `{target}` does not \
                     exist",
                    file_path = file_path.display(),
                    target = target.display()
                );
                had_errors = true;
                continue;
            }
            Err(e) => {
                tracing::error!(
                    "failed to create index entry for `{file_path}`: {e}",
                    file_path = file_path.display()
                );
                had_errors = true;
                continue;
            }
        };

        let Some(relative_target) = output_dir.make_relative_to(&target) else {
            tracing::warn!(
                "not indexing `{target}`: the path is outside of the output directory `{root}`",
                target = target.display(),
                root = output_dir.root().display()
            );
            continue;
        };

        if let Err(e) = symlink_and_log(
            db,
            run_id,
            &output_dir,
            index_path,
            &target,
            &relative_target,
        )
        .await
        {
            tracing::error!(
                "failed to create index entry for `{target}`: {e}",
                target = target.display()
            );
            had_errors = true;
        }
    }

    if had_errors {
        return Err(anyhow!("failed to create one or more index entries"));
    }

    Ok(relative_index_dir)
}

/// Extract file and directory paths from a WDL value that should be symlinked.
fn extract_symlink_paths(value: &Value, paths: &mut Vec<PathBuf>) {
    match value {
        Value::Primitive(PrimitiveValue::File(path)) => {
            paths.push(path.into());
        }
        Value::Primitive(PrimitiveValue::Directory(path)) => {
            paths.push(path.into());
        }
        Value::Compound(compound) => {
            if let Some(array) = compound.as_array() {
                for item in array.as_slice() {
                    extract_symlink_paths(item, paths);
                }
            }
        }
        _ => {}
    }
}

/// Resolves a path recorded in the provenance database against the root of an
/// output directory.
///
/// Recorded paths are relative to the root of the output directory (e.g.
/// `./index/yak/outputs.json`). Returns `None` if the recorded path is absolute
/// or leaves the output directory, which a database written before index paths
/// were validated may contain.
fn resolve_recorded_path(root: &Path, recorded: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for component in Path::new(recorded).components() {
        match component {
            Component::Normal(component) => path.push(component),
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => return None,
        }
    }

    Some(path)
}

/// Rebuild index from database history.
///
/// Entries that do not resolve within the output directory are reported and
/// skipped.
pub async fn rebuild_index(db: &dyn Database, output_directory: &OutputDirectory) -> Result<()> {
    let _lock = lock_index(output_directory).await?;

    let entries = db.list_latest_index_entries().await?;

    let mut had_errors = false;
    let mut cleaned_dirs = HashSet::new();

    for entry in entries {
        let index_path = PathBuf::from(&entry.link_path);

        let (Some(link), Some(target)) = (
            resolve_recorded_path(output_directory.root(), &entry.link_path),
            resolve_recorded_path(output_directory.root(), &entry.target_path),
        ) else {
            tracing::warn!(
                "skipping index entry for `{link_path}`: the entry does not resolve within the \
                 output directory `{root}`",
                link_path = entry.link_path,
                root = output_directory.root().display()
            );
            continue;
        };

        // Create parent directory for link if needed
        if let Some(parent) = link.parent()
            && let Err(e) = std::fs::create_dir_all(parent).map_err(|e| {
                anyhow!(
                    "failed to create parent directory `{}` ({})",
                    parent.display(),
                    e
                )
            })
        {
            tracing::error!(
                "failed to rebuild index entry for `{}`: {}",
                index_path.display(),
                e
            );
            had_errors = true;
            continue;
        }

        if let Some(parent) = link.parent()
            && cleaned_dirs.insert(parent.to_path_buf())
        {
            remove_abandoned_temp_links(parent);
        }

        // Check if target exists
        if !target.exists() {
            tracing::warn!(
                "skipping index entry for `{}`: target `{}` does not exist",
                index_path.display(),
                target.display()
            );
            continue;
        }

        // Create or replace symlink
        if let Err(e) = create_or_resymlink(&link, &target) {
            tracing::error!(
                "failed to rebuild index entry for `{}`: {}",
                index_path.display(),
                e
            );
            had_errors = true;
            continue;
        }
    }

    if had_errors {
        return Err(anyhow!("failed to rebuild one or more index entries"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_path_accepts_relative_paths() {
        let path: IndexPath = "project/2026/sample".parse().unwrap();
        assert_eq!(path.as_path(), Path::new("project/2026/sample"));
        assert_eq!(path.to_string().replace('\\', "/"), "project/2026/sample");
    }

    #[test]
    fn index_path_drops_redundant_separators() {
        let path: IndexPath = "project//sample/".parse().unwrap();
        assert_eq!(path.as_path(), Path::new("project/sample"));
    }

    #[test]
    fn index_path_rejects_empty_paths() {
        assert!(matches!(
            "".parse::<IndexPath>(),
            Err(IndexPathError::Empty)
        ));
    }

    #[test]
    fn index_path_rejects_absolute_paths() {
        assert!(matches!(
            "/project/sample".parse::<IndexPath>(),
            Err(IndexPathError::Absolute(_))
        ));
    }

    #[test]
    fn index_path_rejects_relative_components() {
        assert!(matches!(
            "../escape".parse::<IndexPath>(),
            Err(IndexPathError::NotNormalized(_))
        ));
        assert!(matches!(
            "project/../../escape".parse::<IndexPath>(),
            Err(IndexPathError::NotNormalized(_))
        ));
        assert!(matches!(
            "./project".parse::<IndexPath>(),
            Err(IndexPathError::NotNormalized(_))
        ));
    }

    /// Returns the names of the entries in `dir`, sorted.
    #[cfg(unix)]
    fn entry_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    #[test]
    fn resymlink_replaces_existing_and_dangling_links() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.txt");
        let second = dir.path().join("second.txt");
        std::fs::write(&first, "first").unwrap();
        std::fs::write(&second, "second").unwrap();

        let index = dir.path().join("index");
        std::fs::create_dir(&index).unwrap();
        let link = index.join("out.txt");

        create_or_resymlink(&link, &first).unwrap();
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "first");

        create_or_resymlink(&link, &second).unwrap();
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "second");

        // A dangling link is replaced too
        std::fs::remove_file(&second).unwrap();
        create_or_resymlink(&link, &first).unwrap();
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "first");

        assert_eq!(entry_names(&index), ["out.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn resymlink_does_not_replace_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link.txt");
        std::fs::write(&target, "target").unwrap();
        std::fs::write(&link, "existing").unwrap();

        let error = create_or_resymlink(&link, &target).unwrap_err();
        assert!(error.to_string().contains("is not a symlink"), "{error}");
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "existing");
        assert_eq!(entry_names(dir.path()), ["link.txt", "target.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn resymlink_supports_long_link_names() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, "target").unwrap();

        // Most file systems limit file names to 255 bytes
        let link = dir.path().join("a".repeat(250));
        create_or_resymlink(&link, &target).unwrap();
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "target");
    }

    #[cfg(unix)]
    #[test]
    fn removes_abandoned_temp_links() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, "target").unwrap();

        let index = dir.path().join("index");
        std::fs::create_dir(&index).unwrap();
        for name in [".sprocket-abandoned.tmp", ".sprocket-kept.txt", "out.txt"] {
            std::os::unix::fs::symlink(&target, index.join(name)).unwrap();
        }
        std::fs::write(index.join(".sprocket-file.tmp"), "file").unwrap();

        remove_abandoned_temp_links(&index);

        // Only symlinks with a temporary name are removed
        assert_eq!(
            entry_names(&index),
            [".sprocket-file.tmp", ".sprocket-kept.txt", "out.txt"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn resymlink_tolerates_concurrent_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let targets: Vec<_> = (0..8)
            .map(|i| {
                let target = dir.path().join(format!("target{i}.txt"));
                std::fs::write(&target, i.to_string()).unwrap();
                target
            })
            .collect();

        let index = dir.path().join("index");
        std::fs::create_dir(&index).unwrap();
        let link = index.join("out.txt");

        std::thread::scope(|scope| {
            for target in &targets {
                let link = &link;
                scope.spawn(move || {
                    for _ in 0..50 {
                        create_or_resymlink(link, target).unwrap();
                    }
                });
            }
        });

        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(entry_names(&index), ["out.txt"]);
    }
}
