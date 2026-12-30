//! Implementation of the call cache.
//!
//! The call cache provides caching of WDL task invocations (i.e. a "call" from
//! a workflow).
//!
//! For the generic LRU cache implementation used in various places, see
//! [`Cache`](crate::Cache).

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::io::ErrorKind;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use arrayvec::ArrayString;
use serde::Deserialize;
use serde::Serialize;
use tokio::fs;
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use tracing::info;
use url::Url;

use crate::ContentKind;
use crate::EvaluationPath;
use crate::ImageSource;
use crate::Object;
use crate::PrimitiveValue;
use crate::Value;
use crate::backend::Input;
use crate::backend::TaskExecutionResult;
use crate::cache::hash::hash_sequence;
use crate::config::ContentDigestMode;
use crate::digest::DigestCalculator;
use crate::lock::LockedFile;
use crate::slow::warn_if_slow;

/// The current cache entry version.
///
/// This is a monotonic value that should increase whenever the serialization of
/// call cache entries change.
///
/// Bumping the version causes a change to cache key derivation.
const CURRENT_CACHE_VERSION: u32 = 2;

/// The name of the global cache lock file.
const CACHE_LOCK_FILE_NAME: &str = ".lock";

mod hash;

pub use hash::Hashable;

/// Hashes the evaluated command of a cache key request.
///
/// References to inputs and replaced with the content digest of the input.
///
/// If the input is not a temporary file, the input's file name is also hashed.
fn hash_command(request: &KeyRequest<'_>, input_digests: &[ArrayString<64>]) -> ArrayString<64> {
    let mut hasher = blake3::Hasher::new();
    match request.guest_inputs_dir {
        Some(prefix) => {
            // Find the next prefix in the command string
            let mut current = request.command;
            while let Some(start) = current.find(prefix) {
                // Hash what came before the match
                if start > 0 {
                    (&current[..start]).hash(&mut hasher);
                }

                // Find the longest match from the backend input guest paths
                let end = match request
                    .backend_inputs
                    .iter()
                    .enumerate()
                    .filter_map(|(index, input)| {
                        let p = input.guest_path()?.as_str();
                        current[start..].starts_with(p).then_some((index, p.len()))
                    })
                    .max_by_key(|(_, len)| *len)
                {
                    Some((index, len)) => {
                        let end = start + len;

                        // If the backend input is cacheable, hash the input
                        // kind, content digest,
                        // and file name (non-temporary only)
                        let input = &request.backend_inputs[index];
                        if input.cacheable() {
                            input.kind().hash(&mut hasher);

                            // Count the number of preceding non-cacheable
                            // inputs to offset by
                            let offset = (0..index)
                                .filter(|i| !request.backend_inputs[*i].cacheable())
                                .count();
                            input_digests[index - offset].as_bytes().hash(&mut hasher);
                            match input.kind() {
                                ContentKind::File | ContentKind::Directory => {
                                    // Hash the file name
                                    // SAFETY: guest paths are always Unix style
                                    // and have a slash
                                    let slash = start + current[start..end].rfind('/').unwrap();
                                    (&current[slash + 1..end]).hash(&mut hasher);
                                }
                                ContentKind::TempFile => {
                                    // Ignore the file name
                                }
                            }
                        }

                        end
                    }
                    None => {
                        // Otherwise, no match, so hash just the prefix
                        prefix.hash(&mut hasher);
                        start + prefix.len()
                    }
                };

                current = &current[end..];
            }

            // Hash the remainder of the command
            if !current.is_empty() {
                current.hash(&mut hasher);
            }
        }
        None => {
            request.command.hash(&mut hasher);
        }
    }

    hasher.finalize().to_hex()
}

/// Contains keys that are excluded from cache entry checking.
///
/// This is used to determine which keys to ignore when checking if a cache
/// entry is valid. The `inputs` field is used when computing the cache key for
/// a task, while the `requirements` and `hints` fields are used when checking
/// if a cache entry is valid.
#[derive(Default)]
pub struct CallCacheExclusions {
    /// The list of cache input keys to exclude when computing keys and checking
    /// cache entries.
    pub inputs: HashSet<String>,
    /// The list of cache requirement keys to exclude when checking cache
    /// entries.
    pub requirements: HashSet<String>,
    /// The list of cache hint keys to exclude when checking cache entries.
    pub hints: HashSet<String>,
}

/// Represents the internal state of the call cache.
struct State {
    /// The global cache file lock.
    ///
    /// Task and workflow evaluation typically acquires a single shared lock on
    /// the call cache per run.
    ///
    /// Operations to clean the cache will acquire an exclusive lock to ensure
    /// the cache is cleaned only when no evaluations are taking place.
    // This is kept alive as long as a reference to the cache exists; it is not used by the cache
    // itself.
    _lock: LockedFile,
    /// The path to the root call cache directory.
    cache_dir: PathBuf,
    /// The content digest mode used by the cache.
    mode: ContentDigestMode,
    /// The keys to exclude when checking cache entries for validity.
    exclusions: CallCacheExclusions,
}

impl State {
    /// Gets the path to an entry in the cache given the [`Key`].
    fn entry_path(&self, key: &Key) -> PathBuf {
        self.cache_dir.join(key.as_str())
    }
}

/// Represents information about content within a call cache entry.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Content {
    /// The location of the content.
    ///
    /// May be a local path or a remote URL.
    location: String,
    /// The digest of the content, as a hex string.
    digest: ArrayString<64>,
}

impl Content {
    /// Constructs a new [`Content`] from the given evaluation path.
    ///
    /// The content digest of the path will be calculated.
    async fn from_evaluation_path(
        path: EvaluationPath,
        kind: ContentKind,
        mode: ContentDigestMode,
        digests: &DigestCalculator,
        token: &CancellationToken,
    ) -> Result<Self> {
        let digest = digests.calculate_digest(&path, kind, mode, token).await?;
        Ok(Self {
            location: path.try_into()?,
            digest: digest.to_hex(),
        })
    }

    /// Converts the [`Content`] to an evaluation path.
    ///
    /// Returns an error if the current (as it was first calculated and cached
    /// during evaluation) digest of the location does not match the stored
    /// digest.
    async fn to_evaluation_path(
        &self,
        kind: ContentKind,
        mode: ContentDigestMode,
        digests: &DigestCalculator,
        token: &CancellationToken,
    ) -> Result<EvaluationPath> {
        let path: EvaluationPath = self.location.parse()?;
        let digest = digests.calculate_digest(&path, kind, mode, token).await?;
        if digest.to_hex() != self.digest {
            bail!(
                "cached content `{location}` was modified",
                location = self.location
            );
        }

        Ok(path)
    }
}

/// Represents the serialization of a call cache entry.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CallCacheEntry {
    /// The digest of the command's evaluated task.
    command: ArrayString<64>,
    /// The container image source that was used during execution.
    ///
    /// `None` for tasks that did not run in a container.
    source: Option<ImageSource>,
    /// The ordered container image candidates after applying image overrides.
    /// Empty for backends that do not use containers.
    containers: Vec<ImageSource>,
    /// The configured default container at the time the entry was written.
    ///
    /// Only populated (and only compared) when the task declares no `container`
    /// requirement; otherwise the requirement digest covers it.
    default_container: Option<String>,
    /// The shell used by the task.
    shell: String,
    /// The requirement digests of the task.
    requirements: HashMap<String, ArrayString<64>>,
    /// The hint digests of the task.
    hints: HashMap<String, ArrayString<64>>,
    /// The sorted digests of the backend inputs of the task.
    inputs: Vec<ArrayString<64>>,
    /// The task's last exit code.
    exit: i32,
    /// The task's last stdout content.
    stdout: Content,
    /// The task's last stderr content.
    stderr: Content,
    /// The task's last work directory content.
    work: Content,
}

/// Represents a key for a [`CallCache`].
///
/// This type additionally stores digests used to validate cache entries during
/// a call to [`Cache::get`].
///
/// The digests are calculated once prior to accessing the cache and reused for
/// putting an entry into the cache.
///
/// If the digests match, the entry is considered valid and returned.
///
/// If the digests do not match, the entry is considered invalid and these
/// digests are used to overwrite the existing cache entry.
#[derive(Debug)]
pub struct Key {
    /// The cache key for the task.
    key: ArrayString<64>,
    /// The digest of the command's evaluated task.
    command: ArrayString<64>,
    /// The container image sources resolved for the task.
    ///
    /// See [`CallCacheEntry::containers`].
    containers: Vec<ImageSource>,
    /// The key of the `container` (or `docker`) requirement that supplied the
    /// task's container.
    ///
    /// See [`KeyRequest::container_requirement_key`].
    container_requirement_key: Option<&'static str>,
    /// The configured default container for the task.
    ///
    /// Only populated (and only compared) when the task declares no `container`
    /// requirement; otherwise the requirement digest covers it.
    default_container: Option<String>,
    /// The shell used by the task.
    shell: String,
    /// The requirement digests of the task.
    requirements: HashMap<String, ArrayString<64>>,
    /// The hint digests of the task.
    hints: HashMap<String, ArrayString<64>>,
    /// The sorted content digests of the backend inputs to the task.
    inputs: Vec<ArrayString<64>>,
}

impl Key {
    /// Gets the string representation of the key.
    pub fn as_str(&self) -> &str {
        self.key.as_str()
    }

    /// Ensure this [`Key`] matches the given [`CallCacheEntry`].
    ///
    /// Returns an error if there is a mismatch.
    fn ensure_matches(
        &self,
        entry: &CallCacheEntry,
        exclusions: &CallCacheExclusions,
    ) -> Result<()> {
        fn compare_maps<K, V>(
            a: &HashMap<K, V>,
            b: &HashMap<K, V>,
            kind: &str,
            excluded: &HashSet<String>,
        ) -> Result<()>
        where
            K: std::hash::Hash + fmt::Display + Eq,
            V: Eq,
        {
            for (k, v) in a {
                // Skip excluded keys
                let key_str = k.to_string();
                if excluded.contains(&key_str) {
                    debug!("{} `{}` is excluded from cache checking, skipping", kind, k);
                    continue;
                }

                match b.get(k) {
                    Some(ov) => {
                        if v != ov {
                            bail!("{kind} `{k}` was modified")
                        }
                    }
                    None => bail!("{kind} `{k}` was added"),
                }
            }

            for k in b.keys() {
                // Skip excluded keys
                let key_str = k.to_string();
                if excluded.contains(&key_str) {
                    debug!("{} `{}` is excluded from cache checking, skipping", kind, k);
                    continue;
                }

                if !a.contains_key(k) {
                    bail!("{kind} `{k}` was removed");
                }
            }

            Ok(())
        }

        if self.inputs.len() < entry.inputs.len() {
            bail!("a file or directory input was removed since last evaluation");
        }

        if self.inputs.len() > entry.inputs.len() {
            bail!("a file or directory input was added since last evaluation");
        }

        if self.inputs != entry.inputs {
            bail!("the content of a file or directory input was modified");
        }

        if self.command != entry.command {
            bail!("the command of the task was modified");
        }

        if self.default_container != entry.default_container {
            bail!("the default container for the task was modified");
        }

        if self.containers != entry.containers
            && self
                .container_requirement_key
                .is_none_or(|key| !exclusions.requirements.contains(key))
        {
            bail!("the container used by the task was modified");
        }

        if self.shell != entry.shell {
            bail!("the shell used by the task was modified");
        }

        compare_maps(
            &self.requirements,
            &entry.requirements,
            "task requirement",
            &exclusions.requirements,
        )?;
        compare_maps(&self.hints, &entry.hints, "task hint", &exclusions.hints)?;

        Ok(())
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.key.fmt(f)
    }
}

/// Represents a request to calculate a [`Key`].
#[derive(Debug, Copy, Clone)]
pub struct KeyRequest<'a> {
    /// The URI of the document containing the task.
    ///
    /// This field directly contributes to the cache key.
    pub document_uri: &'a Url,
    /// The name of the backend that is executing the task.
    ///
    /// This field directly contributes to the cache key.
    pub backend: &'a str,
    /// The name of the task.
    ///
    /// This field directly contributes to the cache key.
    pub task_name: &'a str,
    /// The map of evaluated input values for the task.
    ///
    /// This field directly contributes to the cache key.
    pub inputs: &'a BTreeMap<String, Value>,
    /// The evaluated command of the task.
    ///
    /// This field contributes to the digests stored in a cache entry.
    pub command: &'a str,
    /// The container image sources resolved for the task.
    ///
    /// A change to the resolved containers invalidates a cache entry.
    pub containers: &'a [ImageSource],
    /// The key of the `container` (or `docker`) requirement that supplied the
    /// task's container.
    ///
    /// A change to the resolved containers is ignored when this key is excluded
    /// from cache checking.
    ///
    /// This should be `None` if the task has no `container` (or `docker`)
    /// requirement.
    pub container_requirement_key: Option<&'static str>,
    /// The configured default container for the task.
    ///
    /// This field is only meaningful when the task has no `container` (or
    /// `docker`) requirement; in that case, a change to the default container
    /// invalidates cached entries. When the task declares a `container`
    /// requirement, the requirement digest already captures the container, so
    /// this field should be `None`.
    pub default_container: Option<&'a str>,
    /// The shell used by the task.
    ///
    /// This field contributes to the digests stored in a cache entry.
    pub shell: &'a str,
    /// The evaluated requirements of the task.
    ///
    /// This field contributes to the digests stored in a cache entry.
    pub requirements: &'a Object,
    /// The evaluated hints of the task.
    ///
    /// This field contributes to the digests stored in a cache entry.
    pub hints: &'a Object,
    /// The backend's guest input directory.
    ///
    /// This field is used to detect guest input paths in the evaluated command.
    pub guest_inputs_dir: Option<&'a str>,
    /// The backend inputs of the task.
    ///
    /// This field contributes to the digests stored in a cache entry.
    pub backend_inputs: &'a [Input],
}

/// Represents an evaluation call cache.
///
/// A call cache can be used to cache the result of task executions so previous
/// results can be reused and a task's execution skipped.
///
/// A [`CallCache`] can be cheaply cloned.
#[derive(Clone)]
pub struct CallCache(Arc<State>);

impl CallCache {
    /// Creates a new call cache for the given cache directory.
    pub async fn new(
        cache_dir: impl Into<PathBuf>,
        mode: ContentDigestMode,
        exclusions: CallCacheExclusions,
    ) -> Result<Self> {
        let cache_dir = cache_dir.into();

        info!(
            "using call cache directory `{cache_dir}`",
            cache_dir = cache_dir.display()
        );

        fs::create_dir_all(&cache_dir).await.with_context(|| {
            format!(
                "failed to create call cache directory `{dir}`",
                dir = cache_dir.display()
            )
        })?;

        Ok(Self(Arc::new(State {
            _lock: LockedFile::acquire_shared(&cache_dir.join(CACHE_LOCK_FILE_NAME), true)
                .await?
                .expect("file should exist"),
            cache_dir,
            mode,
            exclusions,
        })))
    }

    /// Calculates a new [`Key`] to use for the cache.
    ///
    /// This will calculate digests for the command, requirements, hints, and
    /// inputs.
    pub async fn key(
        &self,
        request: &KeyRequest<'_>,
        digests: &DigestCalculator,
        token: &CancellationToken,
    ) -> Result<Key> {
        // Calculate the requirement digests
        let requirement_digests = request
            .requirements
            .iter()
            .map(|(k, v)| {
                let mut hasher = blake3::Hasher::new();
                v.hash(&mut hasher);
                (k.to_string(), hasher.finalize().to_hex())
            })
            .collect();

        // Calculate the hint digests
        let hint_digests = request
            .hints
            .iter()
            .map(|(k, v)| {
                let mut hasher = blake3::Hasher::new();
                v.hash(&mut hasher);
                (k.to_string(), hasher.finalize().to_hex())
            })
            .collect();

        // Calculate the digests of the backend inputs
        let mut inputs = Vec::with_capacity(request.backend_inputs.len());
        for input in request.backend_inputs.iter().filter(|i| i.cacheable()) {
            inputs.push(
                digests
                    .calculate_digest(input.path(), input.kind(), self.0.mode, token)
                    .await?
                    .to_hex(),
            );
        }

        // Calculate the command digest
        let command_digest = hash_command(request, &inputs);

        // Sort the input digests so that they can be easily compared with an
        // entry
        inputs.sort();

        // Calculate the task's cache key
        let mut hasher = blake3::Hasher::new();
        CURRENT_CACHE_VERSION
            .to_le_bytes()
            .as_ref()
            .hash(&mut hasher);
        request.document_uri.hash(&mut hasher);
        request.backend.hash(&mut hasher);
        request.task_name.hash(&mut hasher);
        hash_sequence(
            &mut hasher,
            request
                .inputs
                .iter()
                .filter(|(k, _)| !self.0.exclusions.inputs.contains(*k))
                .collect::<Vec<_>>()
                .into_iter(),
        );
        let key = hasher.finalize().to_hex();

        Ok(Key {
            key,
            command: command_digest,
            containers: request.containers.to_vec(),
            container_requirement_key: request.container_requirement_key,
            default_container: request.default_container.map(Into::into),
            shell: request.shell.into(),
            requirements: requirement_digests,
            hints: hint_digests,
            inputs,
        })
    }

    /// Gets an entry from the [`CallCache`] given the cache key and information
    /// about the current task.
    ///
    /// Returns `Ok(None)` if a cache entry with the given key does not exist.
    ///
    /// Returns an error if the entry could not be read or if the entry is no
    /// longer valid.
    ///
    /// Entries are read without a file lock because [`CallCache::put`]
    /// replaces them atomically.
    pub async fn get(
        &self,
        key: &Key,
        digests: &DigestCalculator,
        token: &CancellationToken,
    ) -> Result<Option<TaskExecutionResult>> {
        let path = self.0.entry_path(key);
        let contents = match warn_if_slow(fs::read(&path), || {
            format!("reading call cache entry `{path}`", path = path.display())
        })
        .await
        {
            Ok(contents) => contents,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(e).with_context(|| {
                    format!(
                        "failed to read call cache entry file `{path}`",
                        path = path.display()
                    )
                });
            }
        };

        // Deserialize the entry and ensure it matches the current evaluation
        let entry: CallCacheEntry = serde_json::from_slice(&contents)
            .with_context(|| format!("failed to deserialize call cache entry `{key}`"))?;

        // Ensure the key matches the cache entry
        key.ensure_matches(&entry, &self.0.exclusions)?;

        let stdout = entry
            .stdout
            .to_evaluation_path(ContentKind::File, self.0.mode, digests, token)
            .await?;
        let stderr = entry
            .stderr
            .to_evaluation_path(ContentKind::File, self.0.mode, digests, token)
            .await?;
        let work = entry
            .work
            .to_evaluation_path(ContentKind::Directory, self.0.mode, digests, token)
            .await?;

        Ok(Some(TaskExecutionResult {
            execution_name_override: None,
            image: entry.source,
            exit_code: entry.exit,
            work_dir: work,
            stdout: PrimitiveValue::new_file(String::try_from(stdout)?).into(),
            stderr: PrimitiveValue::new_file(String::try_from(stderr)?).into(),
            preemptions: 0,
        }))
    }

    /// Puts an entry into the call cache.
    ///
    /// Upon a successful update of the key, returns the key as an
    /// [`ArrayString`].
    ///
    /// The entry is written to a temporary file that is then renamed over the
    /// entry file, so concurrent readers see either the previous entry or the
    /// new one, and no file lock is needed.
    pub async fn put(
        &self,
        key: Key,
        result: &TaskExecutionResult,
        digests: &DigestCalculator,
        token: &CancellationToken,
    ) -> Result<ArrayString<64>> {
        let path = self.0.entry_path(&key);

        let entry = CallCacheEntry {
            command: key.command,
            source: result.image.clone(),
            containers: key.containers,
            default_container: key.default_container,
            shell: key.shell,
            requirements: key.requirements,
            hints: key.hints,
            inputs: key.inputs,
            exit: result.exit_code,
            stdout: Content::from_evaluation_path(
                result
                    .stdout
                    .as_file()
                    .expect("value should be a `File`")
                    .as_str()
                    .parse()?,
                ContentKind::File,
                self.0.mode,
                digests,
                token,
            )
            .await?,
            stderr: Content::from_evaluation_path(
                result
                    .stderr
                    .as_file()
                    .expect("value should be a `File`")
                    .as_str()
                    .parse()?,
                ContentKind::File,
                self.0.mode,
                digests,
                token,
            )
            .await?,
            work: Content::from_evaluation_path(
                result.work_dir.clone(),
                ContentKind::Directory,
                self.0.mode,
                digests,
                token,
            )
            .await?,
        };

        let contents = serde_json::to_vec(&entry).with_context(|| {
            format!(
                "failed to serialize call cache entry file `{path}`",
                path = path.display()
            )
        })?;

        let cache_dir = self.0.cache_dir.clone();
        let entry_key = key.key;
        warn_if_slow(
            spawn_blocking({
                let path = path.clone();
                move || -> Result<()> {
                    let mut file = tempfile::Builder::new()
                        .prefix(&format!(".{entry_key}."))
                        .suffix(".tmp")
                        .tempfile_in(&cache_dir)
                        .with_context(|| {
                            format!(
                                "failed to create temporary call cache entry file in `{dir}`",
                                dir = cache_dir.display()
                            )
                        })?;

                    file.write_all(&contents).with_context(|| {
                        format!(
                            "failed to write temporary call cache entry file `{path}`",
                            path = file.path().display()
                        )
                    })?;

                    file.persist(&path).map_err(|e| e.error).with_context(|| {
                        format!(
                            "failed to replace call cache entry file `{path}`",
                            path = path.display()
                        )
                    })?;

                    Ok(())
                }
            }),
            || format!("writing call cache entry `{path}`", path = path.display()),
        )
        .await
        .context("call cache entry write task panicked")??;

        Ok(entry_key)
    }

    /// Determines if an input is excluded from the cache.
    pub(crate) fn is_input_excluded(&self, input: &str) -> bool {
        self.0.exclusions.inputs.contains(input)
    }
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;
    use tempfile::tempdir;

    use super::*;
    use crate::GuestPath;
    use crate::digest::tests::digests;

    /// Stores a call cache for testing
    struct TestCache {
        /// The root directory for the test.
        root_dir: TempDir,
        /// The path to a dummy stdout file.
        stdout: PathBuf,
        /// The path to a dummy stderr file.
        stderr: PathBuf,
        /// The path to a dummy working directory.
        work_dir: PathBuf,
        /// The call cache used by the test.
        inner: CallCache,
    }

    impl TestCache {
        /// Constructs a new test cache.
        async fn new() -> Self {
            Self::new_with_exclusions(Default::default()).await
        }

        /// Constructs a new test cache with the given exclusions
        async fn new_with_exclusions(exclusions: CallCacheExclusions) -> Self {
            // Create a root directory for the test
            let root_dir = tempdir().expect("failed to create temporary directory");

            // Create the inner cache
            let inner = CallCache::new(
                root_dir.path().join(".cache"),
                ContentDigestMode::Strong,
                exclusions,
            )
            .await
            .unwrap();

            let stdout = root_dir.path().join("stdout");
            let stderr = root_dir.path().join("stderr");
            let work_dir = root_dir.path().join("work");

            Self {
                root_dir,
                stdout,
                stderr,
                work_dir,
                inner,
            }
        }

        /// Creates a dummy task execution result.
        ///
        /// This will also create dummy files for the task execution result to
        /// reference.
        async fn create_execution_result(&self) -> TaskExecutionResult {
            // Write a stdout file
            if let Some(parent) = self.stdout.parent() {
                fs::create_dir_all(parent).await.unwrap();
            }

            fs::write(&self.stdout, "stdout").await.unwrap();

            // Write a stderr file
            if let Some(parent) = self.stdout.parent() {
                fs::create_dir_all(parent).await.unwrap();
            }

            fs::write(&self.stderr, "stderr").await.unwrap();

            // Create a work directory
            fs::create_dir(&self.work_dir).await.unwrap();

            TaskExecutionResult {
                execution_name_override: None,
                image: Some("ubuntu:latest".parse().unwrap()),
                exit_code: 0,
                work_dir: EvaluationPath::from_local_path(self.work_dir.clone()),
                stdout: PrimitiveValue::new_file(self.stdout.to_str().unwrap()).into(),
                stderr: PrimitiveValue::new_file(self.stderr.to_str().unwrap()).into(),
                preemptions: 0,
            }
        }

        /// Populates a dummy execution result into the cache for the given key
        /// request.
        async fn populate(
            &self,
            request: &KeyRequest<'_>,
            digests: &DigestCalculator,
            token: &CancellationToken,
        ) {
            // Get a key for the cache (should not exist)
            let key = self.inner.key(request, digests, token).await.unwrap();
            assert!(
                self.inner
                    .get(&key, digests, token)
                    .await
                    .unwrap()
                    .is_none()
            );

            // Cache a dummy execution result
            self.inner
                .put(key, &self.create_execution_result().await, digests, token)
                .await
                .unwrap();

            // Get the entry we just put and ensure it is returned
            self.inner.key(request, digests, token).await.unwrap();
        }
    }

    #[tokio::test]
    async fn modified_command() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Check for modified command
        let key = cache
            .inner
            .key(
                &KeyRequest {
                    command: "modified!",
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "the command of the task was modified"
        );
    }

    #[tokio::test]
    async fn modified_guest_path() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        // Create an input file
        let input_file_path = cache.root_dir.path().join("input");
        fs::write(&input_file_path, "hello world!").await.unwrap();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "cat /mnt/task/inputs/0/input",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[Input::new(
                ContentKind::File,
                EvaluationPath::from_local_path(input_file_path.clone()),
                Some(GuestPath::new("/mnt/task/inputs/0/input")),
            )],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Change the input's guest path, but keep the file name the same
        // The entry should be valid as the input's contents and file name
        // remained the same
        let key = cache
            .inner
            .key(
                &KeyRequest {
                    command: "cat /mnt/task/inputs/100/input",
                    backend_inputs: &[Input::new(
                        ContentKind::File,
                        EvaluationPath::from_local_path(input_file_path.clone()),
                        Some(GuestPath::new("/mnt/task/inputs/100/input")),
                    )],
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        cache
            .inner
            .get(&key, &digests, &token)
            .await
            .unwrap()
            .unwrap();

        // Change the input's file name
        let key = cache
            .inner
            .key(
                &KeyRequest {
                    command: "cat /mnt/task/inputs/0/foo",
                    backend_inputs: &[Input::new(
                        ContentKind::File,
                        EvaluationPath::from_local_path(input_file_path),
                        Some(GuestPath::new("/mnt/task/inputs/0/foo")),
                    )],
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "the command of the task was modified"
        );
    }

    #[tokio::test]
    async fn modified_temp_file_name() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        // Create an input file
        let input_file_path = cache.root_dir.path().join("input");
        fs::write(&input_file_path, "hello world!").await.unwrap();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "cat /mnt/task/inputs/0/input",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[Input::new(
                ContentKind::TempFile,
                EvaluationPath::from_local_path(input_file_path.clone()),
                Some(GuestPath::new("/mnt/task/inputs/0/input")),
            )],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Change the input's file name doesn't invalidate the entry because the
        // file contents remained the same and file names are ignored
        // for temporary files
        let key = cache
            .inner
            .key(
                &KeyRequest {
                    command: "cat /mnt/task/inputs/0/foo",
                    backend_inputs: &[Input::new(
                        ContentKind::TempFile,
                        EvaluationPath::from_local_path(input_file_path.clone()),
                        Some(GuestPath::new("/mnt/task/inputs/0/foo")),
                    )],
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        cache
            .inner
            .get(&key, &digests, &token)
            .await
            .unwrap()
            .unwrap();

        // Changing the temp file's contents invalidates the entry
        fs::write(&input_file_path, "changed!").await.unwrap();
        digests.clear();

        assert_eq!(
            cache
                .inner
                .get(
                    &cache.inner.key(&request, &digests, &token).await.unwrap(),
                    &digests,
                    &token,
                )
                .await
                .unwrap_err()
                .to_string(),
            "the content of a file or directory input was modified"
        );
    }

    #[tokio::test]
    async fn modified_default_container() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[ImageSource::Docker("ubuntu:latest".into())],
            container_requirement_key: None,
            default_container: Some("ubuntu:latest"),
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache
            .inner
            .key(
                &KeyRequest {
                    containers: &[ImageSource::Docker("ubuntu:cthulhu".into())],
                    default_container: Some("ubuntu:cthulhu"),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "the default container for the task was modified"
        );
    }

    #[tokio::test]
    async fn modified_shell() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: Some("ubuntu:latest"),
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache
            .inner
            .key(
                &KeyRequest {
                    shell: "zsh",
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "the shell used by the task was modified"
        );
    }

    #[tokio::test]
    async fn requirement_removed() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Object::new(IndexMap::from_iter([(
            "container".into(),
            PrimitiveValue::new_string("ubuntu:latest").into(),
        )]));
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache
            .inner
            .key(
                &KeyRequest {
                    requirements: &Object::default(),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "task requirement `container` was removed"
        );
    }

    #[tokio::test]
    async fn requirement_added() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache
            .inner
            .key(
                &KeyRequest {
                    requirements: &Object::new(IndexMap::from_iter([(
                        "container".into(),
                        PrimitiveValue::new_string("ubuntu:latest").into(),
                    )])),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "task requirement `container` was added"
        );
    }

    #[tokio::test]
    async fn requirement_modified() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Object::new(IndexMap::from_iter([(
            "container".into(),
            PrimitiveValue::new_string("ubuntu:latest").into(),
        )]));
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache
            .inner
            .key(
                &KeyRequest {
                    requirements: &Object::new(IndexMap::from_iter([(
                        "container".into(),
                        PrimitiveValue::new_string("ubuntu:cthulhu").into(),
                    )])),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "task requirement `container` was modified"
        );
    }

    #[tokio::test]
    async fn hint_removed() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Object::new(IndexMap::from_iter([(
            "foo".into(),
            PrimitiveValue::new_string("bar").into(),
        )]));

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache
            .inner
            .key(
                &KeyRequest {
                    hints: &Object::default(),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "task hint `foo` was removed"
        );
    }

    #[tokio::test]
    async fn hint_added() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache
            .inner
            .key(
                &KeyRequest {
                    hints: &Object::new(IndexMap::from_iter([(
                        "foo".into(),
                        PrimitiveValue::new_string("bar").into(),
                    )])),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "task hint `foo` was added"
        );
    }

    #[tokio::test]
    async fn hint_modified() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Object::new(IndexMap::from_iter([(
            "foo".into(),
            PrimitiveValue::new_string("bar").into(),
        )]));

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache
            .inner
            .key(
                &KeyRequest {
                    hints: &Object::new(IndexMap::from_iter([(
                        "foo".into(),
                        PrimitiveValue::new_string("baz").into(),
                    )])),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "task hint `foo` was modified"
        );
    }

    #[tokio::test]
    async fn backend_input_removed() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        // Create an input file
        let input_file_path = cache.root_dir.path().join("input");
        fs::write(&input_file_path, "hello world!").await.unwrap();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[Input::new(
                ContentKind::File,
                EvaluationPath::from_local_path(input_file_path),
                Some(GuestPath::new("/mnt/task/inputs/0/input")),
            )],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache
            .inner
            .key(
                &KeyRequest {
                    backend_inputs: &[],
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "a file or directory input was removed since last evaluation"
        );
    }

    #[tokio::test]
    async fn backend_input_added() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        // Create an input file
        let input_file_path = cache.root_dir.path().join("input");
        fs::write(&input_file_path, "hello world!").await.unwrap();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache
            .inner
            .key(
                &KeyRequest {
                    backend_inputs: &[Input::new(
                        ContentKind::File,
                        EvaluationPath::from_local_path(input_file_path),
                        Some(GuestPath::new("/mnt/task/inputs/0/input")),
                    )],
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "a file or directory input was added since last evaluation"
        );
    }

    #[tokio::test]
    async fn backend_input_modified() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        // Create an input file
        let input_file_path = cache.root_dir.path().join("input");
        fs::write(&input_file_path, "hello world!").await.unwrap();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[Input::new(
                ContentKind::File,
                EvaluationPath::from_local_path(input_file_path.clone()),
                Some(GuestPath::new("/mnt/task/inputs/0/input")),
            )],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Changing the file's contents invalidates the entry
        fs::write(&input_file_path, "changed!").await.unwrap();
        digests.clear();

        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "the content of a file or directory input was modified"
        );
    }

    #[tokio::test]
    async fn stdout_modified() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Changing the stdout file invalidates the entry
        fs::write(&cache.stdout, "changed!").await.unwrap();
        digests.clear();

        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            format!(
                "cached content `{stdout}` was modified",
                stdout = cache.stdout.display()
            )
        );
    }

    #[tokio::test]
    async fn stdout_missing() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Deleting the stdout file invalidates the entry
        fs::remove_file(&cache.stdout).await.unwrap();
        digests.clear();

        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            format!(
                "failed to read metadata of `{stdout}`",
                stdout = cache.stdout.display()
            )
        );
    }

    #[tokio::test]
    async fn stderr_modified() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Changing the stderr file invalidates the entry
        fs::write(&cache.stderr, "changed!").await.unwrap();
        digests.clear();

        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            format!(
                "cached content `{stderr}` was modified",
                stderr = cache.stderr.display()
            )
        );
    }

    #[tokio::test]
    async fn stderr_missing() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Deleting the stderr file invalidates the entry
        fs::remove_file(&cache.stderr).await.unwrap();
        digests.clear();

        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            format!(
                "failed to read metadata of `{stderr}`",
                stderr = cache.stderr.display()
            )
        );
    }

    #[tokio::test]
    async fn work_dir_modified() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Changing the work directory (by adding a file) invalidates the entry
        fs::write(&cache.work_dir.join("foo"), "added!")
            .await
            .unwrap();
        digests.clear();

        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            format!(
                "cached content `{work_dir}` was modified",
                work_dir = cache.work_dir.display()
            )
        );
    }

    #[tokio::test]
    async fn work_dir_missing() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Deleting the working directory invalidates the entry
        fs::remove_dir_all(&cache.work_dir).await.unwrap();
        digests.clear();

        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            format!(
                "failed to read metadata of `{work_dir}`",
                work_dir = cache.work_dir.display()
            )
        );
    }

    #[tokio::test]
    async fn excluded_requirement_modified() {
        // Exclude the memory requirement
        let cache = TestCache::new_with_exclusions(CallCacheExclusions {
            requirements: HashSet::from_iter(["memory".to_string()]),
            ..Default::default()
        })
        .await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Object::new(IndexMap::from_iter([
            (
                "container".into(),
                PrimitiveValue::new_string("ubuntu:latest").into(),
            ),
            ("memory".into(), 1.into()),
        ]));
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Modify the memory requirement; this should not affect the entry
        let key = cache
            .inner
            .key(
                &KeyRequest {
                    requirements: &Object::new(IndexMap::from_iter([
                        (
                            "container".into(),
                            PrimitiveValue::new_string("ubuntu:latest").into(),
                        ),
                        ("memory".into(), 1000.into()),
                    ])),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        cache
            .inner
            .get(&key, &digests, &token)
            .await
            .unwrap()
            .unwrap();

        // Modify the container requirement; this should affect the entry
        let key = cache
            .inner
            .key(
                &KeyRequest {
                    requirements: &Object::new(IndexMap::from_iter([
                        (
                            "container".into(),
                            PrimitiveValue::new_string("ubuntu:cthulhu").into(),
                        ),
                        ("memory".into(), 1.into()),
                    ])),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "task requirement `container` was modified"
        );
    }

    #[tokio::test]
    async fn modified_container() {
        for (case, container_requirement_key, excluded, expected_hit) in [
            ("container changed", Some("container"), "cpu", false),
            ("container excluded", Some("container"), "container", true),
            ("docker excluded", Some("docker"), "docker", true),
            ("other alias excluded", Some("container"), "docker", false),
            ("default container", None, "container", false),
        ] {
            let cache = TestCache::new_with_exclusions(CallCacheExclusions {
                requirements: HashSet::from_iter([excluded.to_string()]),
                ..Default::default()
            })
            .await;

            let document_uri =
                Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
            let inputs = Default::default();
            let requirements = Default::default();
            let hints = Default::default();

            let request = KeyRequest {
                document_uri: &document_uri,
                backend: "backend",
                task_name: "test",
                inputs: &inputs,
                command: "echo hello world!",
                containers: &[ImageSource::Docker("ubuntu:latest".into())],
                container_requirement_key,
                default_container: None,
                shell: "bash",
                requirements: &requirements,
                hints: &hints,
                guest_inputs_dir: Some("/mnt/task/inputs/"),
                backend_inputs: &[],
            };

            let token = Default::default();
            let digests = digests(Default::default()).await;
            cache.populate(&request, &digests, &token).await;

            let key = cache
                .inner
                .key(
                    &KeyRequest {
                        containers: &[
                            ImageSource::Docker("ubuntu:latest@sha256:1234".into()),
                            ImageSource::Docker("ubuntu:latest".into()),
                        ],
                        ..request
                    },
                    &digests,
                    &token,
                )
                .await
                .unwrap();
            let result = cache.inner.get(&key, &digests, &token).await;
            if expected_hit {
                assert!(
                    result.as_ref().is_ok_and(|entry| entry.is_some()),
                    "{case}: expected the resolved container to be ignored"
                );
            } else {
                assert_eq!(
                    result.as_ref().unwrap_err().to_string(),
                    "the container used by the task was modified",
                    "{case}: expected the resolved container to be compared"
                );
            }
        }
    }

    #[tokio::test]
    async fn excluded_hint_modified() {
        // Exclude the `localization_optional` hint
        let cache = TestCache::new_with_exclusions(CallCacheExclusions {
            hints: HashSet::from_iter(["localization_optional".into()]),
            ..Default::default()
        })
        .await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Object::new(IndexMap::from_iter([
            ("foo".into(), PrimitiveValue::new_string("bar").into()),
            ("localization_optional".into(), true.into()),
        ]));

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Modify the `localization_optional` hint; this should not affect the
        // entry
        let key = cache
            .inner
            .key(
                &KeyRequest {
                    hints: &Object::new(IndexMap::from_iter([
                        ("foo".into(), PrimitiveValue::new_string("bar").into()),
                        ("localization_optional".into(), false.into()),
                    ])),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        cache
            .inner
            .get(&key, &digests, &token)
            .await
            .unwrap()
            .unwrap();

        // Modify the `foo` hint; this should affect the entry
        let key = cache
            .inner
            .key(
                &KeyRequest {
                    hints: &Object::new(IndexMap::from_iter([
                        ("foo".into(), PrimitiveValue::new_string("baz").into()),
                        ("localization_optional".into(), true.into()),
                    ])),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap_err()
                .to_string(),
            "task hint `foo` was modified"
        );
    }

    #[tokio::test]
    async fn excluded_input_modified() {
        // Exclude the `foo` input
        let cache = TestCache::new_with_exclusions(CallCacheExclusions {
            inputs: HashSet::from_iter(["foo".into()]),
            ..Default::default()
        })
        .await;

        // Create an input file
        let input_file_path = cache.root_dir.path().join("input");
        fs::write(&input_file_path, "hello world!").await.unwrap();

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = BTreeMap::from_iter([
            (
                "foo".to_string(),
                Value::from(PrimitiveValue::new_file(input_file_path.to_str().unwrap())),
            ),
            ("bar".into(), PrimitiveValue::new_string("baz").into()),
        ]);
        let requirements = Default::default();
        let hints = Default::default();

        let mut input = Input::new(
            ContentKind::File,
            EvaluationPath::from_local_path(input_file_path.clone()),
            Some(GuestPath::new("/mnt/task/inputs/0/input")),
        );
        input.update_cacheable(false);
        let backend_inputs = [input];

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "cat /mnt/task/inputs/0/input",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &backend_inputs,
        };

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Modify the `foo` input; this should not affect the entry
        let key = cache
            .inner
            .key(
                &KeyRequest {
                    inputs: &BTreeMap::from_iter([
                        ("foo".into(), 1.into()),
                        ("bar".into(), PrimitiveValue::new_string("baz").into()),
                    ]),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        cache
            .inner
            .get(&key, &digests, &token)
            .await
            .unwrap()
            .unwrap();

        // Changing the file's contents should not invalidate the entry
        fs::write(&input_file_path, "changed!").await.unwrap();
        digests.clear();

        // Modify the `foo` input; this should not affect the entry as the
        // backend input was excluded
        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        cache
            .inner
            .get(&key, &digests, &token)
            .await
            .unwrap()
            .unwrap();

        // Modify the `bar` input; the key should change and the entry should
        // not exist
        let key = cache
            .inner
            .key(
                &KeyRequest {
                    inputs: &BTreeMap::from_iter([
                        (
                            "foo".to_string(),
                            Value::from(PrimitiveValue::new_file(
                                input_file_path.to_str().unwrap(),
                            )),
                        ),
                        ("bar".into(), PrimitiveValue::new_string("qux").into()),
                    ]),
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();
        assert!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn backend_in_cache_key() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let requirements = Default::default();
        let hints = Default::default();

        let request = KeyRequest {
            document_uri: &document_uri,
            backend: "backend",
            task_name: "test",
            inputs: &inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: &requirements,
            hints: &hints,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        };

        // Compute the cache key
        let token = Default::default();
        let digests = digests(Default::default()).await;
        let original = cache.inner.key(&request, &digests, &token).await.unwrap();

        // Compute a key with a different backend
        let modified = cache
            .inner
            .key(
                &KeyRequest {
                    backend: "different",
                    ..request
                },
                &digests,
                &token,
            )
            .await
            .unwrap();

        assert_ne!(
            original.key, modified.key,
            "expected different cache keys for different backends"
        );
    }

    /// Creates a key request for a simple task.
    fn simple_request<'a>(
        document_uri: &'a Url,
        inputs: &'a BTreeMap<String, Value>,
        object: &'a Object,
    ) -> KeyRequest<'a> {
        KeyRequest {
            document_uri,
            backend: "backend",
            task_name: "test",
            inputs,
            command: "echo hello world!",
            containers: &[],
            container_requirement_key: None,
            default_container: None,
            shell: "bash",
            requirements: object,
            hints: object,
            guest_inputs_dir: Some("/mnt/task/inputs/"),
            backend_inputs: &[],
        }
    }

    #[tokio::test]
    async fn put_replaces_entry_without_temporary_files() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let object = Default::default();
        let request = simple_request(&document_uri, &inputs, &object);

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        // Replace the existing entry
        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        let result = cache
            .inner
            .get(&key, &digests, &token)
            .await
            .unwrap()
            .unwrap();
        cache
            .inner
            .put(key, &result, &digests, &token)
            .await
            .unwrap();

        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        assert!(
            cache
                .inner
                .get(&key, &digests, &token)
                .await
                .unwrap()
                .is_some()
        );

        let mut names = Vec::new();
        let mut entries = fs::read_dir(&cache.inner.0.cache_dir).await.unwrap();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            names.push(entry.file_name().into_string().unwrap());
        }
        names.sort();
        assert_eq!(names, [CACHE_LOCK_FILE_NAME, key.as_str()]);
    }

    /// Ensures entries are read and written without taking file locks, which
    /// can stall indefinitely on some network file systems.
    #[cfg(unix)]
    #[tokio::test]
    async fn entries_ignore_file_locks() {
        let cache = TestCache::new().await;

        let document_uri = Url::from_file_path(cache.root_dir.path().join("source.wdl")).unwrap();
        let inputs = Default::default();
        let object = Default::default();
        let request = simple_request(&document_uri, &inputs, &object);

        let token = Default::default();
        let digests = digests(Default::default()).await;
        cache.populate(&request, &digests, &token).await;

        let key = cache.inner.key(&request, &digests, &token).await.unwrap();
        let _lock = LockedFile::acquire_exclusive(cache.inner.0.entry_path(&key))
            .await
            .unwrap();

        let timeout = std::time::Duration::from_secs(5);
        let result = tokio::time::timeout(timeout, cache.inner.get(&key, &digests, &token))
            .await
            .expect("reading an entry should not wait for a file lock")
            .unwrap()
            .unwrap();
        tokio::time::timeout(timeout, cache.inner.put(key, &result, &digests, &token))
            .await
            .expect("writing an entry should not wait for a file lock")
            .unwrap();
    }
}
