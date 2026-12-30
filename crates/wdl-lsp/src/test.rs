//! Utilities for working with `sprocket test` test definitions.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::OsStr;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use anyhow::bail;
use line_index::LineIndex;
use sprocket_test_types::DocumentTests;
use tokio::sync::Mutex;
use url::Url;
use uuid::Uuid;
use wdl_analysis::Analyzer;
use wdl_analysis::Diagnostics;
use wdl_analysis::IncrementalChange;

use crate::server::ProgressToken;

/// The result of a [`SprocketTestYaml`] analysis.
#[derive(Debug)]
pub struct AnalysisResult {
    /// The unique ID of this analysis.
    pub id: Arc<str>,
    /// The analyzed document.
    pub document: Arc<SprocketTestYaml>,
    /// The diagnostics from parsing and analysis.
    pub diagnostics: Diagnostics,
}

/// A cached validation result.
#[derive(Clone, Debug)]
struct ValidationResult {
    /// The ID of this current revision of the document.
    id: Arc<str>,
    /// The ID of the associated WDL document.
    wdl_id: Arc<String>,
    /// The validation diagnostics.
    diagnostics: Diagnostics,
}

/// The parse status of a `sprocket test` YAML file.
#[derive(Clone, Debug)]
enum DocumentState {
    /// The document was successfully parsed.
    Parsed {
        /// The parsed test definitions.
        tests: DocumentTests,
        /// Any diagnostics encountered during parsing.
        parse_diagnostics: Diagnostics,
        /// Cached validation result.
        validated: Option<ValidationResult>,
    },
    /// The document failed to parse.
    Failed(Diagnostics),
}

/// A `sprocket test` YAML file.
#[derive(Clone, Debug)]
pub struct SprocketTestYaml {
    /// The ID of this current revision of the document.
    pub id: Arc<str>,
    /// The line index of the document.
    pub lines: LineIndex,
    /// The current source of the file.
    pub source: String,
    /// The path to the file on disk.
    pub path: PathBuf,
    /// Whether this file has been recognized as a Sprocket test definition.
    ///
    /// Once an associated WDL file is seen for this YAML, this remains `true`
    /// even if the WDL is later closed or deleted.
    pub recognized: bool,
    /// The WDL file currently associated with this test, if one exists.
    pub associated_wdl: Option<Url>,
    /// The parsed document, if any.
    document: Option<DocumentState>,
}

impl SprocketTestYaml {
    /// Get the tests from the document, if it was parsed.
    pub fn tests(&self) -> Option<&DocumentTests> {
        match self.document.as_ref() {
            Some(DocumentState::Parsed { tests, .. }) => Some(tests),
            _ => None,
        }
    }

    /// Ensures the document has been parsed.
    fn ensure_parsed(&mut self) {
        if self.document.is_some() {
            return;
        }

        let mut parse_diagnostics = Diagnostics::default();
        let new_state = match DocumentTests::parse(&self.source, &mut parse_diagnostics) {
            Some(tests) => DocumentState::Parsed {
                tests,
                parse_diagnostics,
                validated: None,
            },
            _ => DocumentState::Failed(parse_diagnostics),
        };
        self.document = Some(new_state);
    }
}

/// A cache of all known `sprocket test` YAML files.
#[derive(Debug, Default)]
pub struct SprocketTestCache {
    /// The documents in the cache.
    documents: Mutex<HashMap<Url, Arc<SprocketTestYaml>>>,
}

impl SprocketTestCache {
    /// Add a Sprocket test YAML file to the cache.
    ///
    /// If `associated_wdl` is `Some`, the file is immediately marked as
    /// recognized (see [`Self::is_recognized()`]).
    pub async fn open(
        &self,
        uri: Url,
        content: String,
        associated_wdl: Option<Url>,
    ) -> Result<Arc<SprocketTestYaml>> {
        let Ok(path) = uri.to_file_path() else {
            // `Analyzer` only supports `file://` URIs anyway.
            bail!("unsupported uri: {uri}");
        };

        let mut docs = self.documents.lock().await;
        let test_yaml = Arc::new(SprocketTestYaml {
            id: Uuid::new_v4().to_string().into(),
            lines: LineIndex::new(&content),
            source: content,
            path,
            recognized: associated_wdl.is_some(),
            associated_wdl,
            document: None,
        });
        docs.insert(uri, test_yaml.clone());
        Ok(test_yaml)
    }

    /// Checks if any cached test YAML document depends on the given WDL
    /// document.
    pub async fn has_dependent_test(&self, uri: &Url) -> bool {
        let docs = self.documents.lock().await;
        docs.values()
            .any(|entry| entry.associated_wdl.as_ref() == Some(uri))
    }

    /// Drop a [`SprocketTestYaml`] from the cache.
    ///
    /// Returns the document that was removed.
    pub async fn close(&self, uri: &Url) -> Option<Arc<SprocketTestYaml>> {
        let mut documents = self.documents.lock().await;
        documents.remove(uri)
    }

    /// Apply a change to a [`SprocketTestYaml`].
    pub async fn change(&self, uri: Url, change: IncrementalChange) -> Result<(), anyhow::Error> {
        let mut docs = self.documents.lock().await;
        let Entry::Occupied(mut entry) = docs.entry(uri) else {
            return Ok(());
        };

        let test_yaml = Arc::make_mut(entry.get_mut());
        let (new_source, new_lines) = if change.start.is_some() {
            change.apply()?
        } else {
            let mut source = test_yaml.source.clone();
            let mut lines = test_yaml.lines.clone();
            change.apply_to(&mut source, &mut lines)?;
            (source, lines)
        };

        test_yaml.id = Uuid::new_v4().to_string().into();
        test_yaml.source = new_source;
        test_yaml.lines = new_lines;
        test_yaml.document = None;
        Ok(())
    }

    /// Returns true if the URI exists in the server's test YAML cache.
    pub async fn contains(&self, uri: &Url) -> bool {
        self.documents.lock().await.contains_key(uri)
    }

    /// Returns true if the URI exists in the cache and is recognized as a valid
    /// test.
    ///
    /// Unfortunately, since the tests use standard `.yml`/`.yaml` extensions,
    /// there's no way to determine whether a file is a test YAML file
    /// without first seeing an [associated WDL].
    ///
    /// If we ever encounter an associated WDL file, this will remain `true`,
    /// even if the WDL is eventually closed or deleted.
    ///
    /// [associated WDL]: possible_associated_wdl_paths
    pub async fn is_recognized(&self, uri: &Url) -> bool {
        let docs = self.documents.lock().await;
        docs.get(uri).is_some_and(|d| d.recognized)
    }

    /// Update cached test YAML associations after WDL files are updated
    /// (opened/created/renamed/deleted).
    ///
    /// Returns `(added_wdls, removed_wdls)` representing WDL URIs that gained
    /// or lost test YAML dependents.
    pub async fn update_wdls<F>(
        &self,
        affected_wdls: &[Url],
        mut find_wdl: F,
    ) -> (Vec<Url>, Vec<Url>)
    where
        F: FnMut(&Path) -> Option<Url>,
    {
        if affected_wdls.is_empty() {
            return (Vec::new(), Vec::new());
        }

        let mut added_wdls = Vec::new();
        let mut removed_wdls = Vec::new();

        let mut docs = self.documents.lock().await;
        for doc in docs.values_mut() {
            let matches_affected = doc
                .associated_wdl
                .as_ref()
                .is_some_and(|w| affected_wdls.contains(w))
                || possible_associated_wdl_paths(&doc.path).is_some_and(|paths| {
                    affected_wdls.contains(&paths.sibling.1)
                        || paths
                            .parent
                            .as_ref()
                            .is_some_and(|(_, parent_uri)| affected_wdls.contains(parent_uri))
                });

            if !matches_affected {
                continue;
            }

            let new_wdl = find_wdl(&doc.path);
            let newly_recognized = new_wdl.is_some() && !doc.recognized;
            let wdl_changed = doc.associated_wdl != new_wdl;

            if !newly_recognized && !wdl_changed {
                continue;
            }

            let doc = Arc::make_mut(doc);
            if new_wdl.is_some() {
                doc.recognized = true;
            }

            if wdl_changed {
                if let Some(old_wdl) = doc.associated_wdl.take() {
                    removed_wdls.push(old_wdl);
                }
                if let Some(new_wdl) = new_wdl {
                    added_wdls.push(new_wdl.clone());
                    doc.associated_wdl = Some(new_wdl);
                }
            }
        }

        (added_wdls, removed_wdls)
    }

    /// Get a [`SprocketTestYaml`] by its URI, ensuring it is parsed beforehand.
    pub async fn ensure_parsed(
        &self,
        uri: Url,
    ) -> Result<Option<Arc<SprocketTestYaml>>, Diagnostics> {
        let mut docs = self.documents.lock().await;
        let Entry::Occupied(mut entry) = docs.entry(uri) else {
            return Ok(None);
        };

        let test_yaml = Arc::make_mut(entry.get_mut());

        test_yaml.ensure_parsed();

        match &test_yaml.document.as_ref().unwrap() {
            DocumentState::Parsed { .. } => Ok(Some(Arc::clone(entry.get()))),
            DocumentState::Failed(diagnostics) => Err(diagnostics.clone()),
        }
    }

    /// Evaluates the document's validation state and returns all associated
    /// diagnostics.
    ///
    /// Returns `Ok(None)` if the document hasn't yet been recognized as a test
    /// file.
    pub async fn analyze_document(
        &self,
        uri: Url,
        analyzer: &Analyzer<ProgressToken>,
    ) -> Result<Option<AnalysisResult>> {
        let associated_wdl_uri = {
            let docs = self.documents.lock().await;
            let Some(doc) = docs.get(&uri) else {
                return Ok(None);
            };

            if !doc.recognized {
                return Ok(None);
            }

            doc.associated_wdl.clone()
        };

        let associated_wdl = if let Some(wdl_uri) = associated_wdl_uri {
            let results = analyzer
                .analyze_document(ProgressToken::default(), wdl_uri.clone())
                .await?;

            results.into_iter().find_map(|r| {
                if *r.document().uri() == wdl_uri {
                    Some(r.document().clone())
                } else {
                    None
                }
            })
        } else {
            None
        };

        let mut docs = self.documents.lock().await;
        let Entry::Occupied(mut entry) = docs.entry(uri) else {
            return Ok(None);
        };

        let test_yaml = Arc::make_mut(entry.get_mut());
        if !test_yaml.recognized {
            return Ok(None);
        }

        test_yaml.ensure_parsed();

        let doc = test_yaml.document.as_mut().unwrap();

        let (diagnostics, id) = match doc {
            DocumentState::Failed(diagnostics) => (diagnostics.clone(), test_yaml.id.clone()),
            DocumentState::Parsed {
                validated:
                    Some(ValidationResult {
                        id,
                        wdl_id,
                        diagnostics,
                    }),
                ..
            } if Some(&*wdl_id) == associated_wdl.as_ref().map(|w| w.id()) => {
                (diagnostics.clone(), id.clone())
            }
            DocumentState::Parsed {
                tests,
                parse_diagnostics,
                validated,
            } => {
                let mut diagnostics = parse_diagnostics.clone();
                let id: Arc<str> = match associated_wdl {
                    Some(associated_wdl) => {
                        if let Err(e) = tests.validate(&associated_wdl) {
                            diagnostics.extend(e);
                        }

                        let id: Arc<str> =
                            format!("{}-{}", test_yaml.id, associated_wdl.id()).into();
                        *validated = Some(ValidationResult {
                            id: id.clone(),
                            diagnostics: diagnostics.clone(),
                            wdl_id: associated_wdl.id().clone(),
                        });

                        id
                    }
                    None => {
                        *validated = None;
                        test_yaml.id.clone()
                    }
                };
                (diagnostics, id)
            }
        };

        Ok(Some(AnalysisResult {
            id,
            document: entry.get().clone(),
            diagnostics,
        }))
    }
}

/// Returns whether the path has a YAML extension (`.yaml` or `.yml`).
pub fn is_yaml_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml")
}

/// Converts a URI into a YAML file path.
pub fn to_yaml_file_path(uri: &Url) -> Option<PathBuf> {
    if let Ok(path) = uri.to_file_path()
        && is_yaml_file(&path)
    {
        return Some(path);
    }

    None
}

/// See [`possible_associated_wdl_paths()`].
pub(crate) struct AssociatedWdlPaths {
    /// The sibling WDL file in the same directory as the test YAML.
    pub(crate) sibling: (PathBuf, Url),
    /// A matching WDL in the parent directory of the test YAML.
    ///
    /// This is only possible if the YAML file is in a directory named `test`.
    pub(crate) parent: Option<(PathBuf, Url)>,
}

/// Get the possible paths to the WDL file associated with a test YAML file.
///
/// Returns `None` if the `yaml_path` isn't a valid test YAML path.
pub(crate) fn possible_associated_wdl_paths(yaml_path: &Path) -> Option<AssociatedWdlPaths> {
    let base_name = yaml_path.file_name()?;
    let expected_wdl = Path::new(base_name).with_extension("wdl");
    let parent = yaml_path.parent()?;

    let sibling_wdl = parent.join(&expected_wdl);
    let sibling_wdl_url = Url::from_file_path(&sibling_wdl).ok()?;

    let in_test_dir = parent.file_name().and_then(OsStr::to_str) == Some("test");
    let parent = if in_test_dir {
        let parent = parent.parent()?;
        let parent_wdl_path = parent.join(expected_wdl);
        let parent_wdl_url = Url::from_file_path(&parent_wdl_path).ok()?;
        Some((parent_wdl_path, parent_wdl_url))
    } else {
        None
    };

    Some(AssociatedWdlPaths {
        sibling: (sibling_wdl, sibling_wdl_url),
        parent,
    })
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use tempfile::tempdir;

    use super::*;

    fn associated_wdl_file(path: &Path) -> Option<(PathBuf, Url)> {
        let paths = possible_associated_wdl_paths(path)?;
        let mut target = paths.sibling;
        if !target.0.is_file() {
            target = paths.parent?;
        }

        if !target.0.is_file() {
            return None;
        }

        Some(target)
    }

    #[tokio::test]
    async fn test_sprocket_test_cache_lifecycle() {
        let temp_dir = tempdir().unwrap();
        let wdl_path = temp_dir.path().join("foo.wdl");
        std::fs::write(&wdl_path, "version 1.1\nworkflow test {}\n").unwrap();
        let yaml_path = temp_dir.path().join("foo.yaml");
        std::fs::write(&yaml_path, "test: []").unwrap();

        let yaml_uri = Url::from_file_path(&yaml_path).unwrap();
        let wdl_uri = Url::from_file_path(&wdl_path).unwrap();

        let cache = SprocketTestCache::default();
        let entry = cache
            .open(
                yaml_uri.clone(),
                "test: []".to_string(),
                Some(wdl_uri.clone()),
            )
            .await
            .unwrap();
        assert_eq!(associated_wdl_file(&entry.path).unwrap().1, wdl_uri.clone());

        assert!(cache.has_dependent_test(&wdl_uri).await);

        let other_uri = Url::from_file_path(temp_dir.path().join("other.wdl")).unwrap();
        assert!(!cache.has_dependent_test(&other_uri).await);

        // Closing the test YAML removes the dependency
        assert!(cache.close(&yaml_uri).await.is_some());
        assert!(!cache.has_dependent_test(&wdl_uri).await);
    }

    #[test]
    fn associated_wdl_search() {
        for (wdl_path, yaml_path) in [
            ("foo.wdl", "foo.yaml"),
            ("foo.wdl", "test/foo.yaml"),
            // Make sure we don't get tripped up on WDL files _inside_ test
            // directories
            ("test/foo.wdl", "test/foo.yaml"),
        ] {
            let dir = tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("test")).unwrap();

            let expected_wdl_path = dir.path().join(wdl_path);
            File::create(&expected_wdl_path).unwrap();

            let yaml_path = dir.path().join(yaml_path);
            File::create(&yaml_path).unwrap();

            assert_eq!(
                associated_wdl_file(&yaml_path).unwrap().0,
                expected_wdl_path
            );
        }
    }

    #[test]
    fn associated_wdl_search_both_exist() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("test")).unwrap();

        let parent_wdl = dir.path().join("foo.wdl");
        File::create(&parent_wdl).unwrap();

        let sibling_wdl = dir.path().join("test/foo.wdl");
        File::create(&sibling_wdl).unwrap();

        let yaml_path = dir.path().join("test/foo.yaml");
        File::create(&yaml_path).unwrap();

        // When both exist, sibling takes priority over parent
        assert_eq!(associated_wdl_file(&yaml_path).unwrap().0, sibling_wdl);
    }

    #[test]
    fn associated_wdl_search_moved() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("test")).unwrap();

        let parent_wdl = dir.path().join("foo.wdl");
        let sibling_wdl = dir.path().join("test/foo.wdl");
        let yaml_path = dir.path().join("test/foo.yaml");
        File::create(&yaml_path).unwrap();

        // Sibling exists
        File::create(&sibling_wdl).unwrap();
        assert_eq!(associated_wdl_file(&yaml_path).unwrap().0, sibling_wdl);

        // Move from sibling to parent
        std::fs::rename(&sibling_wdl, &parent_wdl).unwrap();
        assert_eq!(associated_wdl_file(&yaml_path).unwrap().0, parent_wdl);

        // Move from parent back to sibling
        std::fs::rename(&parent_wdl, &sibling_wdl).unwrap();
        assert_eq!(associated_wdl_file(&yaml_path).unwrap().0, sibling_wdl);
    }

    #[tokio::test]
    async fn cache_preserves_invalid_test_name_diagnostic() {
        let source = "main:\n  - name: \"../escape\"\n";
        let uri =
            Url::from_file_path(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test-name.yml"))
                .unwrap();
        let cache = SprocketTestCache::default();
        cache.open(uri.clone(), source.into(), None).await.unwrap();
        let document = cache.ensure_parsed(uri).await.unwrap().unwrap();
        let Some(DocumentState::Parsed {
            tests,
            parse_diagnostics,
            ..
        }) = &document.document
        else {
            panic!("test document should be parsed");
        };
        assert!(tests.targets.values().all(Vec::is_empty));
        assert!(parse_diagnostics.has_errors());
        let diagnostic = parse_diagnostics.iter().next().unwrap();
        assert!(diagnostic.severity().is_error());
        assert_eq!(diagnostic.message(), "invalid test name");
        assert_eq!(
            diagnostic.labels().next().unwrap().span(),
            wdl_ast::Span::new(source.find("\"../escape\"").unwrap(), "\"../escape\"".len()),
        );
    }
}
