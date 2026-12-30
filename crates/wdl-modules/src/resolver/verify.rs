//! Post-materialization verification of module content.
//!
//! After a module tree is materialized on disk, the [`verify`] function
//! runs every integrity and policy check before the content is accepted:
//! resource-limit enforcement (file count and byte budget), content
//! hashing, large-file warnings, signature parsing and Ed25519
//! verification, trust-store key comparison, and lockfile checksum and
//! signer matching.

use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::Path;
use std::path::PathBuf;

use crate::Lockfile;
use crate::Manifest;
use crate::dependency::DependencyName;
use crate::dependency::DependencySource;
use crate::exclude::ExclusionSet;
use crate::hash::ContentHash;
use crate::hash::HashError;
use crate::module_walk;
use crate::project::ProjectFileKind;
use crate::project::ProjectValidationError;
use crate::relative_path::RelativePath;
use crate::resolver::config::LargeFileWarning;
use crate::resolver::error::ResolverError;
use crate::resolver::policy::ResolverPolicy;
use crate::resolver::trust::TrustStore;
use crate::signing::SignerIdentity;
use crate::signing::VerifyingKey;

/// An error from [`validate_module_content`].
#[derive(Debug, thiserror::Error)]
pub enum ModuleContentError {
    /// The module breaks a rule that dependency resolution enforces.
    #[error(transparent)]
    Resolver(#[from] ResolverError),

    /// The declared entrypoint cannot be used.
    #[error(transparent)]
    Entrypoint(#[from] ProjectValidationError),
}

/// Returns the directories below `module_root` that hold local path
/// dependencies of the module, directly or through other such dependencies.
fn nested_dependency_dirs(module_root: &Path, manifest: &Manifest) -> Vec<RelativePath> {
    let root = path_clean::clean(module_root);
    let mut found = HashSet::new();
    let mut pending = vec![(root.clone(), manifest.clone())];

    while let Some((dir, manifest)) = pending.pop() {
        for source in manifest.dependencies.values() {
            let DependencySource::LocalPath { path, .. } = source else {
                continue;
            };

            let dep = path_clean::clean(dir.join(path));
            let Ok(relative) = dep.strip_prefix(&root) else {
                continue;
            };
            if relative.as_os_str().is_empty()
                || !crate::module::is_module_root(&dep)
                || !found.insert(relative.to_path_buf())
            {
                continue;
            }

            // An unreadable dependency manifest is reported when that module
            // is validated itself.
            if let Ok(module) = crate::module::Module::load_from_path(&dep) {
                pending.push((dep, (*module.manifest).clone()));
            }
        }
    }

    found
        .into_iter()
        .filter_map(|dir| {
            let dir = dir.to_str()?.replace('\\', "/");
            globset::escape(&dir).parse().ok()
        })
        .collect()
}

/// Validates the module rooted at `module_root` the way a consumer of the
/// module would.
///
/// This checks the manifest, quoted imports, symbolic links, reserved
/// filenames, Unicode path collisions, and an explicitly declared
/// `entrypoint`. Resource limits and signatures are consumer policy and are
/// not checked.
///
/// Local path dependencies nested inside the module are separate modules: they
/// are left out of this module's tree checks and should be validated on their
/// own. Symbolic links are still rejected inside them.
///
/// # Examples
///
/// ```
/// use wdl_modules::resolver::validate_module_content;
///
/// let dir = tempfile::tempdir().unwrap();
/// std::fs::write(
///     dir.path().join("module.json"),
///     r#"{ "name": "example", "license": "MIT" }"#,
/// )
/// .unwrap();
///
/// validate_module_content(dir.path()).unwrap();
/// ```
pub fn validate_module_content(module_root: &Path) -> Result<(), ModuleContentError> {
    let (manifest, exclusions) =
        crate::exclude::load_from_root(module_root).map_err(ResolverError::from)?;

    // The name only labels quoted import errors.
    let name = manifest
        .as_ref()
        .and_then(|manifest| manifest.name.parse::<DependencyName>().ok())
        .unwrap_or_else(|| {
            "module"
                .parse()
                .expect("`module` is a valid dependency name")
        });

    check_quoted_imports(&name, module_root, manifest.as_ref(), &exclusions)?;
    let tree_exclusions = match manifest.as_ref() {
        Some(manifest) => {
            let mut patterns = manifest.exclude.clone();
            patterns.extend(nested_dependency_dirs(module_root, manifest));
            ExclusionSet::new(&patterns).map_err(|e| ResolverError::from(HashError::from(e)))?
        }
        None => exclusions.clone(),
    };
    crate::hash::hash_directory_with_exclusions(module_root, &tree_exclusions)
        .map_err(ResolverError::from)?;

    // An omitted `entrypoint` is allowed to be absent, as consumers may only
    // import the module by sub-path.
    if let Some(entrypoint) = manifest.as_ref().and_then(|m| m.entrypoint.as_ref()) {
        let entrypoint = entrypoint.as_path();
        if exclusions.is_excluded(entrypoint) {
            return Err(ProjectValidationError::ExcludedFile {
                kind: ProjectFileKind::Entrypoint,
                path: entrypoint.to_path_buf(),
            }
            .into());
        }
        crate::project::validate_regular_file(
            module_root,
            entrypoint,
            ProjectFileKind::Entrypoint,
        )?;
    }

    Ok(())
}

/// Walks every regular file under `root` using the shared safe
/// module-content walker. Converts errors to [`ResolverError`].
fn walk_module_tree(
    root: &Path,
    visitor: &mut dyn FnMut(&Path, u64) -> Result<(), ResolverError>,
) -> Result<module_walk::TreeStats, ResolverError> {
    module_walk::walk_module_tree(root, visitor).map_err(|e| match e {
        module_walk::WalkError::Walk(w) => ResolverError::Walk(w),
        module_walk::WalkError::Visitor(r) => r,
    })
}

/// Walks `module_root`, emits large-file warnings, and rejects the
/// tree if it exceeds configured file-count or byte-size limits.
fn check_materialized_tree(
    policy: &ResolverPolicy,
    name: &DependencyName,
    module_root: &Path,
) -> Result<(), ResolverError> {
    let large_file_threshold = match policy.large_file_warning {
        LargeFileWarning::Threshold(t) => Some(t),
        LargeFileWarning::Disabled => None,
    };
    let has_limits =
        policy.max_materialized_files.is_some() || policy.max_materialized_bytes.is_some();

    if large_file_threshold.is_none() && !has_limits {
        return Ok(());
    }

    let stats = walk_module_tree(module_root, &mut |entry, size| {
        if let Some(threshold) = large_file_threshold
            && size >= threshold
        {
            tracing::warn!(
                dep = name.manifest(),
                file = %entry.display(),
                size,
                threshold,
                "module contains a large file",
            );
        }
        Ok(())
    })?;

    if policy
        .max_materialized_files
        .is_some_and(|limit| stats.files > limit)
        || policy
            .max_materialized_bytes
            .is_some_and(|limit| stats.bytes > limit)
    {
        return Err(ResolverError::MaterializedTreeLimitExceeded {
            dep: name.manifest().to_string(),
            files: stats.files,
            bytes: stats.bytes,
        });
    }
    Ok(())
}

/// Artifacts produced by [`verify`].
#[derive(Debug)]
pub(crate) struct VerifiedModule {
    /// The module's content hash.
    pub checksum: ContentHash,
    /// The signer's public key, if the module was signed.
    pub signer: Option<VerifiedSigner>,
}

/// Verified signer metadata extracted from `module.sig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedSigner {
    /// The signer key found in `module.sig`.
    pub key: VerifyingKey,
    /// Optional signer identity found in `module.sig`.
    pub identity: Option<SignerIdentity>,
}

/// Runs all verification checks on a materialized module root.
///
/// Checks run in order: tree walk (large-file warnings and resource
/// limits), content hashing, then signature verification. Each step
/// short-circuits on failure.
pub(crate) fn verify(
    policy: &ResolverPolicy,
    name: &DependencyName,
    module_root: &Path,
) -> Result<VerifiedModule, ResolverError> {
    check_materialized_tree(policy, name, module_root)?;
    let (manifest, exclusions) = crate::exclude::load_from_root(module_root)?;
    check_quoted_imports(name, module_root, manifest.as_ref(), &exclusions)?;
    let checksum = crate::hash::hash_directory_with_exclusions(module_root, &exclusions)?;
    let signer = read_and_verify_signature(policy, name, module_root, &checksum)?;
    Ok(VerifiedModule { checksum, signer })
}

/// Validates a local path module's structure and resource limits
/// without recording a checksum or verifying a signature.
///
/// Local path sources are read as-is and are not subject to checksum or
/// signature verification (see the module specification's lockfile and
/// signing sections), but they must still be structurally valid modules:
/// no symbolic links, no reserved filenames outside the root, and within
/// the configured resource limits. Hashing runs only to exercise those
/// structural checks; the digest is discarded.
pub(crate) fn verify_structure(
    policy: &ResolverPolicy,
    name: &DependencyName,
    module_root: &Path,
) -> Result<(), ResolverError> {
    check_materialized_tree(policy, name, module_root)?;
    let (manifest, exclusions) = crate::exclude::load_from_root(module_root)?;
    check_quoted_imports(name, module_root, manifest.as_ref(), &exclusions)?;
    crate::hash::hash_directory_with_exclusions(module_root, &exclusions)?;
    Ok(())
}

/// Shared state for validating quoted imports within a single module root.
struct QuotedImportContext<'a> {
    /// The owning dependency name for diagnostics.
    dep: &'a DependencyName,
    /// The cleaned absolute path to the module root.
    root: PathBuf,
    /// The canonicalized path to the module root (for case-insensitive checks).
    canonical_root: PathBuf,
    /// Compiled manifest exclusions for this module.
    exclusions: &'a ExclusionSet,
}

impl<'a> QuotedImportContext<'a> {
    /// Builds a quoted-import verification context for `module_root`.
    fn new(
        dep: &'a DependencyName,
        module_root: &Path,
        exclusions: &'a ExclusionSet,
    ) -> Result<Self, ResolverError> {
        let root = absolutize_clean(module_root)?;
        let canonical_root = std::fs::canonicalize(&root).map_err(|source| ResolverError::Io {
            path: root.clone(),
            source,
        })?;
        Ok(Self {
            dep,
            root,
            canonical_root,
            exclusions,
        })
    }

    /// Collects all included `.wdl` files plus an included custom entrypoint.
    fn collect_seed_documents(
        &self,
        module_root: &Path,
        manifest: Option<&Manifest>,
    ) -> Result<VecDeque<PathBuf>, ResolverError> {
        let mut queue = VecDeque::new();
        module_walk::walk_module_content_tree(
            module_root,
            self.exclusions,
            &mut |path: &Path, _size| {
                if path.extension().and_then(|extension| extension.to_str()) == Some("wdl") {
                    let relative = path.strip_prefix(module_root).unwrap_or(path);
                    queue.push_back(path_clean::clean(self.root.join(relative)));
                }
                Ok::<_, ResolverError>(())
            },
        )
        .map_err(|error| match error {
            module_walk::WalkError::Walk(error) => ResolverError::Walk(error),
            module_walk::WalkError::Visitor(error) => error,
        })?;

        if let Some(entrypoint) = manifest.map(Manifest::entrypoint_filename)
            && !self.exclusions.excludes_content_path(entrypoint)
        {
            let path = path_clean::clean(self.root.join(entrypoint));
            if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                let canonical =
                    std::fs::canonicalize(&path).map_err(|source| ResolverError::Io {
                        path: path.clone(),
                        source,
                    })?;
                if let Ok(actual) = canonical.strip_prefix(&self.canonical_root)
                    && !self.exclusions.excludes_content_path(actual)
                {
                    queue.push_back(path);
                }
            }
        }

        Ok(queue)
    }

    /// Validates a single quoted import from `source_path` and returns the
    /// cleaned local target path when it names an existing file to traverse.
    fn verify_import(
        &self,
        source_path: &Path,
        base: &url::Url,
        import: String,
    ) -> Result<Option<PathBuf>, ResolverError> {
        let Ok(resolved_url) = base.join(&import) else {
            // Analysis reports malformed import URIs separately.
            return Ok(None);
        };
        // Absolute non-file URIs are not paths within module content.
        if resolved_url.scheme() != "file" {
            return Ok(None);
        }

        let resolved = match resolved_url.to_file_path() {
            Ok(path) => path_clean::clean(path),
            Err(()) => return Err(self.escapes_root_error(source_path, import)),
        };
        let Ok(target) = resolved.strip_prefix(&self.root) else {
            return Err(self.escapes_root_error(source_path, import));
        };
        if self.exclusions.excludes_content_path(target) {
            return Err(self.excluded_error(source_path, import));
        }

        match std::fs::symlink_metadata(&resolved) {
            Ok(metadata) if metadata.is_file() => {
                let canonical =
                    std::fs::canonicalize(&resolved).map_err(|source| ResolverError::Io {
                        path: resolved.clone(),
                        source,
                    })?;
                let Ok(canonical_target) = canonical.strip_prefix(&self.canonical_root) else {
                    return Err(self.escapes_root_error(source_path, import));
                };
                // Match again using the target's actual on-disk spelling.
                // Case-insensitive filesystems may resolve a differently
                // cased URI to an excluded file.
                if self.exclusions.excludes_content_path(canonical_target) {
                    return Err(self.excluded_error(source_path, import));
                }
                // Keep the lexical root spelling for subsequent URL joins;
                // `canonical_root` may use a platform alias such as
                // `/private/var` for a lexical `/var` root.
                Ok(Some(resolved))
            }
            Ok(_) => Ok(None),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(ResolverError::Io {
                path: resolved,
                source,
            }),
        }
    }

    /// Formats a [`ResolverError::QuotedImportEscapesRoot`] error.
    fn escapes_root_error(&self, source_path: &Path, import: String) -> ResolverError {
        ResolverError::QuotedImportEscapesRoot {
            dep: self.dep.manifest().to_string(),
            file: module_relative_path(&self.root, source_path),
            import,
        }
    }

    /// Formats a [`ResolverError::QuotedImportExcluded`] error.
    fn excluded_error(&self, source_path: &Path, import: String) -> ResolverError {
        ResolverError::QuotedImportExcluded {
            dep: self.dep.manifest().to_string(),
            file: module_relative_path(&self.root, source_path),
            import,
        }
    }
}

/// Validates that every quoted `import` in included module documents resolves
/// to included content inside the module root.
///
/// A quoted import such as `import "../shared.wdl"` that escapes the
/// module root makes the module invalid, even if the target exists.
/// Absolute non-file URIs are not file-relative and are not subject to this
/// check. File URLs are decoded and checked like relative file imports.
///
/// Every included `.wdl` file (plus any included custom entrypoint) is parsed
/// with the WDL grammar. Local imports are followed recursively regardless of
/// file extension because WDL import URIs do not require one. Actual import
/// statements are inspected, so `import` appearing in a command block or after
/// a definition cannot bypass the check. Files that fail to parse yield no
/// imports here; analysis reports their syntax errors separately.
fn check_quoted_imports(
    name: &DependencyName,
    module_root: &Path,
    manifest: Option<&Manifest>,
    exclusions: &ExclusionSet,
) -> Result<(), ResolverError> {
    // Symbolic links are already forbidden by the tree walk, so a lexical
    // comparison of cleaned paths is supplemented with canonical checks for
    // case-insensitive filesystems.
    let ctx = QuotedImportContext::new(name, module_root, exclusions)?;
    let mut queue = ctx.collect_seed_documents(module_root, manifest)?;

    // Start with every included `.wdl` file to preserve whole-module
    // validation, then follow local imports regardless of file extension.
    // This catches import chains through extensionless documents without
    // loading unrelated binary module assets into memory.
    let mut visited = HashSet::new();
    while let Some(path) = queue.pop_front() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let contents = std::fs::read_to_string(&path).map_err(|source| ResolverError::Io {
            path: path.clone(),
            source,
        })?;
        let base = url::Url::from_file_path(&path).map_err(|()| ResolverError::Io {
            path: path.clone(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "could not convert module path to a file URL",
            ),
        })?;
        for import in quoted_imports(&contents) {
            if let Some(target) = ctx.verify_import(&path, &base, import)? {
                queue.push_back(target);
            }
        }
    }
    Ok(())
}

/// Returns an absolute, lexically cleaned version of `path`.
fn absolutize_clean(path: &Path) -> Result<PathBuf, ResolverError> {
    if path.is_absolute() {
        return Ok(path_clean::clean(path));
    }
    Ok(path_clean::clean(
        std::env::current_dir()
            .map_err(|source| ResolverError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .join(path),
    ))
}

/// Returns a module-root-relative path using portable separators.
fn module_relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Extracts the target of each quoted (URI) `import` statement from WDL
/// source by parsing it and walking the real import nodes.
///
/// Symbolic module-path imports are not quoted and are resolved through
/// the module system, so they are ignored here. A file that does not
/// parse yields no imports (analysis surfaces the syntax error).
fn quoted_imports(source: &str) -> Vec<String> {
    use wdl_ast::Ast;
    use wdl_ast::Document;
    use wdl_ast::v1::ImportSource;

    let (document, _) = Document::parse(source, None);
    let Ast::V1(ast) = document.ast() else {
        return Vec::new();
    };

    ast.imports()
        .filter_map(|import| match import.source() {
            ImportSource::Uri(uri) => uri.text().map(|t| t.text().to_string()),
            ImportSource::ModulePath(_) => None,
        })
        .collect()
}

/// Reads the signature file from `module_root` and verifies it.
fn read_and_verify_signature(
    policy: &ResolverPolicy,
    name: &DependencyName,
    module_root: &Path,
    checksum: &ContentHash,
) -> Result<Option<VerifiedSigner>, ResolverError> {
    let sig_path = module_root.join(crate::SIGNATURE_FILENAME);
    let bytes = match std::fs::read(&sig_path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if policy.require_signed {
                return Err(ResolverError::RequireSignedViolation {
                    dep: name.manifest().to_string(),
                });
            }
            return Ok(None);
        }
        Err(source) => {
            return Err(ResolverError::Io {
                path: sig_path,
                source,
            });
        }
    };
    let sig = crate::signing::ModuleSignature::parse(&bytes).map_err(|source| {
        ResolverError::SignatureParse {
            dep: name.manifest().to_string(),
            source,
        }
    })?;
    sig.verify(checksum)
        .map_err(|_| ResolverError::SignatureVerificationFailed {
            dep: name.manifest().to_string(),
            signer: Box::new(sig.public_key()),
        })?;
    Ok(Some(VerifiedSigner {
        key: sig.public_key(),
        identity: sig.identity().cloned(),
    }))
}

/// Checks a dependency's content hash and signer against the lockfile.
///
/// Called only by the `materialize` path, where a lockfile already
/// exists and the materialized content must match the locked
/// expectations.
pub(crate) fn verify_against_lockfile(
    lockfile: &Lockfile,
    trust: &TrustStore,
    scope: &[DependencyName],
    name: &DependencyName,
    checksum: &ContentHash,
    signer: Option<&VerifyingKey>,
    signer_identity: Option<&SignerIdentity>,
) -> Result<(), ResolverError> {
    let locked_entry =
        lockfile
            .find_scoped(scope, name)
            .ok_or_else(|| ResolverError::NotInLockfile {
                dep: name.manifest().to_string(),
            })?;
    // A Git-sourced entry always records a checksum; a local path entry
    // records none and is verified only by re-reading its content.
    if let Some(expected) = locked_entry.checksum
        && expected != *checksum
    {
        return Err(ResolverError::ChecksumMismatch {
            dep: name.manifest().to_string(),
            expected,
            observed: *checksum,
        });
    }
    match (locked_entry.signer, signer) {
        (None, Some(observed)) => {
            return Err(ResolverError::UnexpectedSigner {
                dep: name.manifest().to_string(),
                observed: Box::new(*observed),
                identity: signer_identity.cloned(),
            });
        }
        (Some(expected), None) => {
            return Err(ResolverError::SignatureDowngrade {
                dep: name.manifest().to_string(),
                expected_signer: Box::new(expected),
            });
        }
        (Some(expected), Some(observed)) if expected != *observed => {
            return Err(ResolverError::SignerKeyMismatch {
                dep: name.manifest().to_string(),
                source_url: Some(locked_entry.source.source_url()),
                path: locked_entry.source_path().map(ToString::to_string),
                expected: Box::new(expected),
                observed: Box::new(*observed),
            });
        }
        _ => {}
    }
    if let Some(signer) = locked_entry.signer
        && !trust.contains_key(&signer)
    {
        return Err(ResolverError::UntrustedSigner {
            dep: name.manifest().to_string(),
            signer: Box::new(signer),
            identity: signer_identity.cloned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use tempfile::tempdir;

    use super::*;
    use crate::dependency::GitSelector;
    use crate::lockfile::DependencyEntry;
    use crate::lockfile::GitCommit;
    use crate::lockfile::ResolvedSource;
    use crate::resolver::config::ModulesConfig;
    use crate::signing::test_utils::signing_key_from_seed;

    fn test_dep() -> DependencyName {
        "foo".parse().unwrap()
    }

    fn test_source() -> ResolvedSource {
        ResolvedSource::Git {
            git: "https://github.com/example/foo".parse().unwrap(),
            sha: GitCommit::try_from("a".repeat(40)).unwrap(),
            selector: GitSelector::Version("^1".parse().unwrap()),
            path: None,
        }
    }

    fn trust_with(key: VerifyingKey) -> TrustStore {
        let mut trust = TrustStore::default();
        trust.insert_key(key);
        trust
    }

    fn write_module(dir: &std::path::Path, content: &str) {
        fs::write(dir.join("index.wdl"), content).unwrap();
    }

    fn write_manifest(dir: &std::path::Path, exclusions: &[&str]) {
        let body = serde_json::json!({
            "name": "foo",
            "license": "MIT",
            "readme": false,
            "exclude": exclusions,
        });
        fs::write(
            dir.join(crate::MANIFEST_FILENAME),
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
    }

    fn write_signed_module(dir: &std::path::Path, content: &str, seed: u64) {
        write_module(dir, content);
        let checksum = crate::hash::hash_directory(dir).unwrap();
        let signing_key = signing_key_from_seed(seed);
        // SAFETY: `None` contains no invalid signer identity fields.
        let sig = crate::signing::ModuleSignature::new(&signing_key, &checksum, None).unwrap();
        let mut buf = Vec::new();
        sig.write(&mut buf).unwrap();
        fs::write(dir.join(crate::SIGNATURE_FILENAME), buf).unwrap();
    }

    #[test]
    fn verify_unsigned_module() {
        let dir = tempdir().unwrap();
        write_module(dir.path(), "version 1.4\n");
        let policy = ResolverPolicy::default();
        let result = verify(&policy, &test_dep(), dir.path());
        assert!(result.is_ok(), "unsigned module should verify: {result:?}");
        assert!(result.unwrap().signer.is_none());
    }

    #[test]
    fn quoted_imports_uses_real_import_nodes() {
        // Parsing (not line scanning) means `import` inside a command
        // block is ignored, and an import *after* a definition is still
        // found — both cases the old line scanner mishandled.
        let src = "version 1.4\nimport \"sort.wdl\"\nimport \"https://example.com/lib.wdl\" as \
                   lib\ntask t {\ncommand <<< import \"not-an-import.wdl\" >>>\n}\nimport \
                   \"grep.wdl\"\n";
        assert_eq!(
            quoted_imports(src),
            vec![
                "sort.wdl".to_string(),
                "https://example.com/lib.wdl".to_string(),
                "grep.wdl".to_string(),
            ]
        );
    }

    #[test]
    fn verify_rejects_escaping_import_after_a_definition() {
        // An escaping import placed after a task definition (which the
        // old line scanner stopped at) is still rejected.
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("index.wdl"),
            "version 1.4\ntask t {\n    command <<<>>>\n}\nimport \"../shared.wdl\"\n",
        )
        .unwrap();
        let policy = ResolverPolicy::default();
        let err = verify(&policy, &test_dep(), dir.path()).unwrap_err();
        assert!(
            matches!(err, ResolverError::QuotedImportEscapesRoot { .. }),
            "expected `QuotedImportEscapesRoot`, got: {err}"
        );
    }

    #[test]
    fn verify_rejects_quoted_import_escaping_module_root() {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("index.wdl"),
            "version 1.4\nimport \"../shared.wdl\"\n",
        )
        .unwrap();
        let policy = ResolverPolicy::default();
        let err = verify(&policy, &test_dep(), dir.path()).unwrap_err();
        assert!(
            matches!(err, ResolverError::QuotedImportEscapesRoot { .. }),
            "expected `QuotedImportEscapesRoot`, got: {err}"
        );
    }

    #[test]
    fn verify_allows_in_root_and_absolute_uri_imports() {
        let dir = tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/helper.wdl"), "version 1.4\n").unwrap();
        fs::write(
            dir.path().join("index.wdl"),
            "version 1.4\nimport \"sub/helper.wdl\"\nimport \"https://example.com/remote.wdl\"\n",
        )
        .unwrap();
        let policy = ResolverPolicy::default();
        assert!(verify(&policy, &test_dep(), dir.path()).is_ok());
    }

    #[test]
    fn verify_accepts_relative_module_root() {
        let current = std::env::current_dir().unwrap();
        let dir = tempfile::tempdir_in(&current).unwrap();
        let relative = dir.path().strip_prefix(&current).unwrap();
        write_manifest(dir.path(), &[]);
        write_module(dir.path(), "version 1.3\nimport \"helper.wdl\"\n");
        fs::write(dir.path().join("helper.wdl"), "version 1.3\n").unwrap();

        let result = verify(&ResolverPolicy::default(), &test_dep(), relative);
        assert!(
            result.is_ok(),
            "relative module root should verify: {result:?}"
        );
    }

    #[test]
    fn verify_ignores_escaping_import_in_excluded_file() {
        let dir = tempdir().unwrap();
        write_manifest(dir.path(), &["testrun.wdl"]);
        write_module(dir.path(), "version 1.3\n");
        fs::write(
            dir.path().join("testrun.wdl"),
            "version 1.3\nimport \"../shared.wdl\"\n",
        )
        .unwrap();

        let result = verify(&ResolverPolicy::default(), &test_dep(), dir.path());
        assert!(
            result.is_ok(),
            "excluded harness should be ignored: {result:?}"
        );
    }

    #[test]
    fn verify_rejects_included_import_targeting_excluded_content() {
        let dir = tempdir().unwrap();
        write_manifest(dir.path(), &["private/**"]);
        write_module(dir.path(), "version 1.3\nimport \"private/helper.wdl\"\n");
        fs::create_dir(dir.path().join("private")).unwrap();
        fs::write(dir.path().join("private/helper.wdl"), "version 1.3\n").unwrap();

        let error = verify(&ResolverPolicy::default(), &test_dep(), dir.path()).unwrap_err();
        assert!(matches!(error, ResolverError::QuotedImportExcluded { .. }));
    }

    #[test]
    fn verify_checks_imports_in_wdl_documents_without_wdl_extension() {
        let dir = tempdir().unwrap();
        write_manifest(dir.path(), &["private.wdl"]);
        write_module(dir.path(), "version 1.3\nimport \"helper.txt\"\n");
        fs::write(
            dir.path().join("helper.txt"),
            "version 1.3\nimport \"private.wdl\"\n",
        )
        .unwrap();
        fs::write(dir.path().join("private.wdl"), "version 1.3\n").unwrap();

        let error = verify(&ResolverPolicy::default(), &test_dep(), dir.path()).unwrap_err();
        assert!(matches!(error, ResolverError::QuotedImportExcluded { .. }));
    }

    #[test]
    fn verify_checks_custom_entrypoint_without_wdl_extension() {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join(crate::MANIFEST_FILENAME),
            br#"{
                "name":"foo",
                "license":"MIT",
                "readme":false,
                "entrypoint":"main.txt",
                "exclude":["private.wdl"]
            }"#,
        )
        .unwrap();
        fs::write(
            dir.path().join("main.txt"),
            "version 1.3\nimport \"private.wdl\"\n",
        )
        .unwrap();
        fs::write(dir.path().join("private.wdl"), "version 1.3\n").unwrap();

        let error = verify(&ResolverPolicy::default(), &test_dep(), dir.path()).unwrap_err();
        assert!(matches!(error, ResolverError::QuotedImportExcluded { .. }));
    }

    #[test]
    fn verify_rejects_import_of_unhashed_metadata() {
        let dir = tempdir().unwrap();
        write_manifest(dir.path(), &[]);
        write_module(dir.path(), "version 1.3\nimport \"module-lock.json\"\n");
        fs::write(dir.path().join(crate::LOCKFILE_FILENAME), "version 1.3\n").unwrap();

        let error = verify(&ResolverPolicy::default(), &test_dep(), dir.path()).unwrap_err();
        assert!(matches!(error, ResolverError::QuotedImportExcluded { .. }));
    }

    #[test]
    fn verify_decodes_file_uri_before_checking_exclusions() {
        let dir = tempdir().unwrap();
        write_manifest(dir.path(), &["private files/**"]);
        fs::create_dir(dir.path().join("private files")).unwrap();
        let target = dir.path().join("private files/helper.wdl");
        fs::write(&target, "version 1.3\n").unwrap();
        let target = url::Url::from_file_path(&target).unwrap();
        write_module(dir.path(), &format!("version 1.3\nimport \"{target}\"\n"));

        let error = verify(&ResolverPolicy::default(), &test_dep(), dir.path()).unwrap_err();
        assert!(matches!(error, ResolverError::QuotedImportExcluded { .. }));
    }

    #[test]
    fn verify_decodes_relative_uri_before_checking_exclusions() {
        let dir = tempdir().unwrap();
        write_manifest(dir.path(), &["private.wdl"]);
        write_module(
            dir.path(),
            "version 1.3\nimport \"private%2Ewdl#fragment\"\n",
        );
        fs::write(dir.path().join("private.wdl"), "version 1.3\n").unwrap();

        let error = verify(&ResolverPolicy::default(), &test_dep(), dir.path()).unwrap_err();
        assert!(matches!(error, ResolverError::QuotedImportExcluded { .. }));
    }

    #[test]
    fn verify_matches_actual_path_case_on_case_insensitive_filesystems() {
        let dir = tempdir().unwrap();
        write_manifest(dir.path(), &["private.wdl"]);
        fs::write(dir.path().join("private.wdl"), "version 1.3\n").unwrap();
        if !dir.path().join("PRIVATE.wdl").exists() {
            return;
        }
        write_module(dir.path(), "version 1.3\nimport \"PRIVATE.wdl\"\n");

        let error = verify(&ResolverPolicy::default(), &test_dep(), dir.path()).unwrap_err();
        assert!(matches!(error, ResolverError::QuotedImportExcluded { .. }));
    }

    #[test]
    fn physical_limits_count_excluded_files() {
        let dir = tempdir().unwrap();
        write_manifest(dir.path(), &["testrun.wdl"]);
        write_module(dir.path(), "version 1.3\n");
        fs::write(dir.path().join("testrun.wdl"), "version 1.3\n").unwrap();
        let policy = ResolverPolicy::try_from(&ModulesConfig {
            max_materialized_files: Some(2),
            ..ModulesConfig::default()
        })
        .unwrap();

        let error = verify(&policy, &test_dep(), dir.path()).unwrap_err();
        assert!(matches!(
            error,
            ResolverError::MaterializedTreeLimitExceeded { files: 3, .. }
        ));
    }

    #[test]
    fn verify_signed_module() {
        let dir = tempdir().unwrap();
        write_signed_module(dir.path(), "version 1.4\n", 0xAB);
        let policy = ResolverPolicy::default();
        let result = verify(&policy, &test_dep(), dir.path());
        assert!(result.is_ok(), "signed module should verify: {result:?}");
        let verified = result.unwrap();
        assert!(verified.signer.is_some());
        assert_eq!(
            verified.signer.unwrap().key,
            signing_key_from_seed(0xAB).verifying_key()
        );
    }

    #[test]
    fn require_signed_rejects_unsigned() {
        let dir = tempdir().unwrap();
        write_module(dir.path(), "version 1.4\n");
        let config = ModulesConfig {
            require_signed: true,
            ..Default::default()
        };
        let policy = ResolverPolicy::try_from(&config).unwrap();
        let err = verify(&policy, &test_dep(), dir.path()).unwrap_err();
        assert!(
            matches!(err, ResolverError::RequireSignedViolation { .. }),
            "expected `RequireSignedViolation`, got: {err}"
        );
    }

    #[test]
    fn lockfile_checksum_mismatch() {
        let dir = tempdir().unwrap();
        write_module(dir.path(), "version 1.4\n");
        let checksum = crate::hash::hash_directory(dir.path()).unwrap();
        let wrong_checksum = ContentHash::from([0xFFu8; 32]);
        assert_ne!(checksum, wrong_checksum);

        let dep = test_dep();
        let mut deps = BTreeMap::new();
        deps.insert(
            dep.clone(),
            DependencyEntry {
                source: test_source(),
                checksum: Some(wrong_checksum),
                signer: None,
                dependencies: BTreeMap::new(),
            },
        );
        let lockfile = Lockfile {
            version: crate::lockfile::LOCKFILE_VERSION,
            dependencies: deps,
        };
        let err = verify_against_lockfile(
            &lockfile,
            &TrustStore::default(),
            &[],
            &dep,
            &checksum,
            None,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(err, ResolverError::ChecksumMismatch { .. }),
            "expected `ChecksumMismatch`, got: {err}"
        );
    }

    #[test]
    fn lockfile_checksum_match() {
        let dir = tempdir().unwrap();
        write_module(dir.path(), "version 1.4\n");
        let checksum = crate::hash::hash_directory(dir.path()).unwrap();

        let dep = test_dep();
        let mut deps = BTreeMap::new();
        deps.insert(
            dep.clone(),
            DependencyEntry {
                source: test_source(),
                checksum: Some(checksum),
                signer: None,
                dependencies: BTreeMap::new(),
            },
        );
        let lockfile = Lockfile {
            version: crate::lockfile::LOCKFILE_VERSION,
            dependencies: deps,
        };
        let result = verify_against_lockfile(
            &lockfile,
            &TrustStore::default(),
            &[],
            &dep,
            &checksum,
            None,
            None,
        );
        assert!(result.is_ok(), "matching checksum should pass: {result:?}");
    }

    #[test]
    fn signature_downgrade_detected() {
        let key = signing_key_from_seed(0xAB).verifying_key();
        let checksum = ContentHash::from([0x01u8; 32]);
        let dep = test_dep();
        let mut deps = BTreeMap::new();
        deps.insert(
            dep.clone(),
            DependencyEntry {
                source: test_source(),
                checksum: Some(checksum),
                signer: Some(key),
                dependencies: BTreeMap::new(),
            },
        );
        let lockfile = Lockfile {
            version: crate::lockfile::LOCKFILE_VERSION,
            dependencies: deps,
        };
        let err = verify_against_lockfile(
            &lockfile,
            &TrustStore::default(),
            &[],
            &dep,
            &checksum,
            None,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(err, ResolverError::SignatureDowngrade { .. }),
            "expected `SignatureDowngrade`, got: {err}"
        );
    }

    #[test]
    fn unexpected_signer_detected() {
        let key = signing_key_from_seed(0xAB).verifying_key();
        let checksum = ContentHash::from([0x01u8; 32]);
        let dep = test_dep();
        let mut deps = BTreeMap::new();
        deps.insert(
            dep.clone(),
            DependencyEntry {
                source: test_source(),
                checksum: Some(checksum),
                signer: None,
                dependencies: BTreeMap::new(),
            },
        );
        let lockfile = Lockfile {
            version: crate::lockfile::LOCKFILE_VERSION,
            dependencies: deps,
        };
        let result = verify_against_lockfile(
            &lockfile,
            &TrustStore::default(),
            &[],
            &dep,
            &checksum,
            Some(&key),
            None,
        );

        assert!(
            matches!(result, Err(ResolverError::UnexpectedSigner { .. })),
            "expected `UnexpectedSigner`, got: {result:?}"
        );
    }

    #[test]
    fn signer_key_mismatch_detected() {
        let key_a = signing_key_from_seed(0xAB).verifying_key();
        let key_b = signing_key_from_seed(0xCD).verifying_key();
        let checksum = ContentHash::from([0x01u8; 32]);
        let dep = test_dep();
        let mut deps = BTreeMap::new();
        deps.insert(
            dep.clone(),
            DependencyEntry {
                source: test_source(),
                checksum: Some(checksum),
                signer: Some(key_a),
                dependencies: BTreeMap::new(),
            },
        );
        let lockfile = Lockfile {
            version: crate::lockfile::LOCKFILE_VERSION,
            dependencies: deps,
        };
        let err = verify_against_lockfile(
            &lockfile,
            &TrustStore::default(),
            &[],
            &dep,
            &checksum,
            Some(&key_b),
            None,
        )
        .unwrap_err();
        assert!(
            matches!(err, ResolverError::SignerKeyMismatch { .. }),
            "expected `SignerKeyMismatch`, got: {err}"
        );
    }

    #[test]
    fn locked_signer_must_be_trusted() {
        let key = signing_key_from_seed(0xAB).verifying_key();
        let checksum = ContentHash::from([0x01u8; 32]);
        let dep = test_dep();
        let mut deps = BTreeMap::new();
        deps.insert(
            dep.clone(),
            DependencyEntry {
                source: test_source(),
                checksum: Some(checksum),
                signer: Some(key),
                dependencies: BTreeMap::new(),
            },
        );
        let lockfile = Lockfile {
            version: crate::lockfile::LOCKFILE_VERSION,
            dependencies: deps,
        };

        let err = verify_against_lockfile(
            &lockfile,
            &TrustStore::default(),
            &[],
            &dep,
            &checksum,
            Some(&key),
            None,
        )
        .unwrap_err();
        assert!(
            matches!(err, ResolverError::UntrustedSigner { .. }),
            "expected `UntrustedSigner`, got: {err}"
        );

        verify_against_lockfile(
            &lockfile,
            &trust_with(key),
            &[],
            &dep,
            &checksum,
            Some(&key),
            None,
        )
        .expect("trusted locked signer should verify");
    }

    #[test]
    fn file_count_limit_exceeded() {
        let dir = tempdir().unwrap();
        for i in 0..5 {
            fs::write(dir.path().join(format!("file_{i}.wdl")), "version 1.4\n").unwrap();
        }
        let config = ModulesConfig {
            max_materialized_files: Some(2),
            ..Default::default()
        };
        let policy = ResolverPolicy::try_from(&config).unwrap();
        let err = verify(&policy, &test_dep(), dir.path()).unwrap_err();
        assert!(
            matches!(err, ResolverError::MaterializedTreeLimitExceeded { .. }),
            "expected `MaterializedTreeLimitExceeded`, got: {err}"
        );
    }

    #[test]
    fn byte_limit_exceeded() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("big.wdl"), "x".repeat(1000)).unwrap();
        let config = ModulesConfig {
            max_materialized_bytes: Some(100),
            ..Default::default()
        };
        let policy = ResolverPolicy::try_from(&config).unwrap();
        let err = verify(&policy, &test_dep(), dir.path()).unwrap_err();
        assert!(
            matches!(err, ResolverError::MaterializedTreeLimitExceeded { .. }),
            "expected `MaterializedTreeLimitExceeded`, got: {err}"
        );
    }

    #[test]
    fn not_in_lockfile() {
        let dep = test_dep();
        let checksum = ContentHash::from([0x01u8; 32]);
        let lockfile = Lockfile::default();
        let err = verify_against_lockfile(
            &lockfile,
            &TrustStore::default(),
            &[],
            &dep,
            &checksum,
            None,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(err, ResolverError::NotInLockfile { .. }),
            "expected `NotInLockfile`, got: {err}"
        );
    }

    /// Writes a module with the given manifest and a single `m.wdl`.
    fn content_module(manifest: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("module.json"), manifest).unwrap();
        std::fs::write(dir.path().join("m.wdl"), "version 1.3\n").unwrap();
        dir
    }

    /// A manifest with an explicit entrypoint.
    const CONTENT_MANIFEST: &str = r#"{ "name": "m", "license": "MIT", "entrypoint": "m.wdl" }"#;

    #[test]
    fn content_validation_accepts_a_valid_module() {
        let dir = content_module(CONTENT_MANIFEST);
        validate_module_content(dir.path()).unwrap();
    }

    #[test]
    fn content_validation_rejects_an_invalid_license() {
        let dir = content_module(r#"{ "name": "m", "license": "Nope" }"#);
        assert!(matches!(
            validate_module_content(dir.path()),
            Err(ModuleContentError::Resolver(_))
        ));
    }

    #[test]
    fn content_validation_rejects_a_missing_declared_entrypoint() {
        let dir = content_module(CONTENT_MANIFEST);
        std::fs::remove_file(dir.path().join("m.wdl")).unwrap();
        assert!(matches!(
            validate_module_content(dir.path()),
            Err(ModuleContentError::Entrypoint(
                ProjectValidationError::MissingFile { .. }
            ))
        ));
    }

    #[test]
    fn content_validation_allows_a_missing_default_entrypoint() {
        let dir = content_module(r#"{ "name": "m", "license": "MIT" }"#);
        validate_module_content(dir.path()).unwrap();
    }

    #[test]
    fn content_validation_rejects_an_excluded_entrypoint() {
        let dir = content_module(
            r#"{ "name": "m", "license": "MIT", "entrypoint": "m.wdl", "exclude": ["m.wdl"] }"#,
        );
        assert!(matches!(
            validate_module_content(dir.path()),
            Err(ModuleContentError::Entrypoint(
                ProjectValidationError::ExcludedFile { .. }
            ))
        ));
    }

    #[test]
    fn content_validation_rejects_a_nested_reserved_filename() {
        let dir = content_module(CONTENT_MANIFEST);
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/module.sig"), "{}").unwrap();
        assert!(validate_module_content(dir.path()).is_err());
    }

    #[test]
    fn content_validation_rejects_an_escaping_quoted_import() {
        let dir = content_module(CONTENT_MANIFEST);
        std::fs::write(
            dir.path().join("m.wdl"),
            "version 1.3\nimport \"../other.wdl\"\n",
        )
        .unwrap();
        assert!(matches!(
            validate_module_content(dir.path()),
            Err(ModuleContentError::Resolver(
                ResolverError::QuotedImportEscapesRoot { .. }
            ))
        ));
    }

    #[test]
    fn content_validation_allows_a_nested_local_path_dependency() {
        let dir = content_module(
            r#"{ "name": "m", "license": "MIT", "dependencies": { "a": { "path": "a" } } }"#,
        );
        let a = dir.path().join("a");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(
            a.join("module.json"),
            r#"{ "name": "a", "license": "MIT", "dependencies": { "b": { "path": "../b" } } }"#,
        )
        .unwrap();
        let b = dir.path().join("b");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(
            b.join("module.json"),
            r#"{ "name": "b", "license": "MIT" }"#,
        )
        .unwrap();

        validate_module_content(dir.path()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn content_validation_rejects_a_symbolic_link() {
        let dir = content_module(CONTENT_MANIFEST);
        std::os::unix::fs::symlink("m.wdl", dir.path().join("link.wdl")).unwrap();
        assert!(validate_module_content(dir.path()).is_err());
    }
}
