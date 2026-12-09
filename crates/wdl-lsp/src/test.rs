//! Utilities for working with `sprocket test` test definitions.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use anyhow::bail;
use line_index::LineIndex;
use sprocket_test_types::DocumentTests;
use tokio::sync::Mutex;
use url::Url;
use wdl_analysis::Diagnostics;
use wdl_analysis::IncrementalChange;

/// The parse status of a `sprocket test` YAML file.
#[derive(Clone, Debug)]
pub enum Document {
    /// The document was successfully parsed.
    Parsed((DocumentTests, Diagnostics)),
    /// The document failed to parse.
    #[allow(dead_code)]
    Failed(Diagnostics),
}

/// A `sprocket test` YAML file.
#[derive(Clone, Debug)]
pub struct SprocketTestYaml {
    /// The line index of the document.
    pub lines: LineIndex,
    /// The current source of the file.
    pub source: String,
    /// The path to the file on disk.
    pub path: PathBuf,
    /// The parsed document, if any.
    pub document: Option<Document>,
}

/// A cache of all known `sprocket test` YAML files.
#[derive(Debug, Default)]
pub struct SprocketTestCache {
    /// The documents in the cache.
    documents: Mutex<HashMap<Url, Arc<SprocketTestYaml>>>,
}

impl SprocketTestCache {
    /// Add a Sprocket test YAML file to the cache.
    pub async fn open(&self, uri: Url, content: String) -> Result<Arc<SprocketTestYaml>> {
        let Ok(path) = uri.to_file_path() else {
            // `Analyzer` only supports `file://` URIs anyway.
            bail!("unsupported uri: {uri}");
        };

        let mut docs = self.documents.lock().await;
        let test_yaml = Arc::new(SprocketTestYaml {
            lines: LineIndex::new(&content),
            source: content,
            path,
            document: None,
        });
        docs.insert(uri, test_yaml.clone());
        Ok(test_yaml)
    }

    /// Drop a [`SprocketTestYaml`] from the cache.
    ///
    /// If `uri` is a directory, all cached test documents within that directory
    /// are dropped.
    pub async fn close(&self, uri: &Url) {
        let mut documents = self.documents.lock().await;

        let Ok(path) = uri.to_file_path() else {
            documents.remove(uri);
            return;
        };

        documents.retain(|doc_uri, _| {
            if doc_uri == uri {
                return false;
            }
            if let Ok(doc_path) = doc_uri.to_file_path()
                && doc_path.starts_with(&path)
            {
                return false;
            }
            true
        });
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

        test_yaml.source = new_source;
        test_yaml.lines = new_lines;
        test_yaml.document = None;
        Ok(())
    }

    /// Returns true if the URI exists in the server's test YAML cache.
    pub async fn contains(&self, uri: &Url) -> bool {
        self.documents.lock().await.contains_key(uri)
    }

    /// Get a [`SprocketTestYaml`] by its URI, ensuring it is parsed beforehand.
    pub async fn ensure_parsed(&self, uri: Url) -> Result<Option<Arc<SprocketTestYaml>>> {
        let mut docs = self.documents.lock().await;
        if let Entry::Occupied(mut entry) = docs.entry(uri) {
            if entry.get().document.is_none() {
                let test_yaml = Arc::make_mut(entry.get_mut());
                let mut diagnostics = Diagnostics::default();
                test_yaml.document = match DocumentTests::parse(&test_yaml.source, &mut diagnostics)
                {
                    Some(result) => Some(Document::Parsed((result, diagnostics))),
                    None => Some(Document::Failed(diagnostics)),
                };
            }

            return Ok(Some(Arc::clone(entry.get())));
        }

        Ok(None)
    }
}

/// Check if a directory is a valid Sprocket test directory.
///
/// A Sprocket test directory is valid if:
///
/// 1. Its name is `test`.
/// 2. Its parent contains at least one `.wdl` file.
fn is_sprocket_test_dir(path: &std::path::Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    if path.file_name().and_then(|s| s.to_str()) != Some("test") {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.flatten() {
            if let Ok(file_type) = entry.file_type()
                && file_type.is_file()
                && entry.path().extension().and_then(|s| s.to_str()) == Some("wdl")
            {
                return true;
            }
        }
    }
    false
}

/// Check if a file is a valid Sprocket test definition file.
///
/// A Sprocket test definition file is valid if:
///
/// 1. Its extension is `yaml` or `yml`.
/// 2. Either its parent is a valid Sprocket test directory, OR there is an
///    accompanying `.wdl` file of the same name in the same directory.
pub fn is_sprocket_test_file(uri: &Url) -> bool {
    let Some(path) = uri.to_file_path().ok() else {
        return false;
    };

    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    if ext != "yaml" && ext != "yml" {
        return false;
    }

    let Some(parent) = path.parent() else {
        return false;
    };

    if is_sprocket_test_dir(parent) {
        return true;
    }

    let Some(base_name) = path.file_name() else {
        return false;
    };

    let wdl_sibling = parent.join(base_name).with_extension("wdl");
    wdl_sibling.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cache_preserves_invalid_test_name_diagnostic() {
        let source = "main:\n  - name: \"../escape\"\n";
        let uri =
            Url::from_file_path(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test-name.yml"))
                .unwrap();
        let cache = SprocketTestCache::default();
        cache.open(uri.clone(), source.into()).await.unwrap();
        let document = cache.ensure_parsed(uri).await.unwrap().unwrap();
        let Some(Document::Parsed((tests, diagnostics))) = &document.document else {
            panic!("test document should be parsed");
        };
        assert!(tests.targets.values().all(Vec::is_empty));
        assert!(diagnostics.has_errors());
        let diagnostic = diagnostics.iter().next().unwrap();
        assert!(diagnostic.severity().is_error());
        assert_eq!(diagnostic.message(), "invalid test name");
        assert_eq!(
            diagnostic.labels().next().unwrap().span(),
            wdl_ast::Span::new(source.find("\"../escape\"").unwrap(), "\"../escape\"".len()),
        );
    }
}
