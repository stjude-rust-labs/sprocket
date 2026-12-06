//! JSON diagnostic report data for `check` and `lint`.

use anyhow::Result;
use anyhow::anyhow;
use serde::Serialize;
use url::Url;
use wdl::analysis::Document;
use wdl::ast::AstNode as _;
use wdl::ast::Diagnostic;

/// A report containing the files selected by the caller.
#[derive(Debug, Default, Serialize)]
pub(crate) struct JsonReport {
    /// Reported files in insertion order.
    files: Vec<FileReport>,
}

impl JsonReport {
    /// Adds a document and only the diagnostics selected by the caller.
    pub(crate) fn push_file<'a>(
        &mut self,
        document: &Document,
        diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
    ) -> Result<()> {
        let uri = document.uri();
        let source_text = document.root().text().to_string();
        self.files
            .push(FileReport::from_source(&uri, &source_text, diagnostics)?);
        Ok(())
    }
}

/// A file and its selected diagnostics.
#[derive(Debug, Serialize)]
struct FileReport {
    /// Absolute local path or unchanged remote URI.
    source: String,
    /// Hash of the full analyzed UTF-8 source text.
    hash: SourceHash,
    /// Selected diagnostics in caller order.
    diagnostics: Vec<DiagnosticReport>,
}

impl FileReport {
    /// Builds a file entry from the parsed source text and selected
    /// diagnostics.
    fn from_source<'a>(
        uri: &Url,
        source_text: &str,
        diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
    ) -> Result<Self> {
        let source = if uri.scheme() == "file" {
            let path = uri
                .to_file_path()
                .map_err(|()| anyhow!("cannot convert file URI `{uri}` to a filesystem path"))?;
            if !path.is_absolute() {
                return Err(anyhow!("file URI `{uri}` did not produce an absolute path"));
            }
            path.into_os_string()
                .into_string()
                .map_err(|_| anyhow!("file URI `{uri}` has a non-UTF-8 filesystem path"))?
        } else {
            uri.as_str().to_owned()
        };

        Ok(Self {
            source,
            hash: SourceHash {
                algorithm: "blake3",
                value: blake3::hash(source_text.as_bytes()).to_hex().to_string(),
            },
            diagnostics: diagnostics
                .into_iter()
                .map(DiagnosticReport::from)
                .collect(),
        })
    }
}

/// The algorithm and lowercase hexadecimal digest of a source.
#[derive(Debug, Serialize)]
struct SourceHash {
    /// Digest algorithm name.
    algorithm: &'static str,
    /// Digest bytes encoded as lowercase hexadecimal.
    value: String,
}

/// Stable data extracted from one diagnostic.
#[derive(Debug, Serialize)]
struct DiagnosticReport {
    /// Rule identifier, or null if the diagnostic has no rule.
    rule: Option<String>,
    /// Lowercase diagnostic severity.
    severity: String,
    /// Actual labels in their original order.
    labels: Vec<LabelReport>,
}

impl From<&Diagnostic> for DiagnosticReport {
    fn from(diagnostic: &Diagnostic) -> Self {
        Self {
            rule: diagnostic.rule().map(str::to_owned),
            severity: diagnostic.severity().to_string(),
            labels: diagnostic
                .labels()
                .enumerate()
                .map(|(index, label)| {
                    let span = label.span();
                    LabelReport {
                        primary: index == 0,
                        start: span.start(),
                        end: span.end(),
                    }
                })
                .collect(),
        }
    }
}

/// One source span, with offsets measured in UTF-8 bytes.
#[derive(Debug, Serialize)]
struct LabelReport {
    /// Whether this is the first label in the diagnostic.
    primary: bool,
    /// Zero-based start byte offset.
    start: usize,
    /// Exclusive end byte offset.
    end: usize,
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use serde_json::json;
    use url::Url;
    use wdl::ast::AstNode as _;
    use wdl::ast::Diagnostic;
    use wdl::ast::Span;

    use super::FileReport;
    use super::JsonReport;

    fn file_value(uri: &Url, text: &str, diagnostics: &[Diagnostic]) -> Value {
        serde_json::to_value(FileReport::from_source(uri, text, diagnostics).unwrap()).unwrap()
    }

    #[test]
    fn empty_report_and_clean_files() {
        assert_eq!(
            serde_json::to_value(JsonReport::default()).unwrap(),
            json!({ "files": [] })
        );

        let uri = Url::parse("https://example.org/clean.wdl").unwrap();
        let mut report = JsonReport::default();
        report
            .files
            .push(FileReport::from_source(&uri, "", &[]).unwrap());
        report
            .files
            .push(FileReport::from_source(&uri, "version 1.0\n", &[]).unwrap());
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(value["files"].as_array().unwrap().len(), 2);
        assert_eq!(value["files"][0]["diagnostics"], json!([]));
        assert_eq!(value["files"][1]["diagnostics"], json!([]));
    }

    #[test]
    fn exact_diagnostic_shape_order_and_utf8_offsets() {
        let text = "version 1.0\n# é\n";
        let (parsed, _) = wdl::ast::Document::parse(text, None);
        assert_eq!(parsed.text().to_string(), text);
        let start = text.find('é').unwrap();
        assert_eq!(start, 14);
        let diagnostics = [
            Diagnostic::warning("diagnostic prose")
                .with_rule("ExampleRule")
                .with_help("help prose")
                .with_fix("fix prose")
                .with_label("label prose", Span::new(start, "é".len()))
                .with_label("secondary prose", Span::new(start + "é".len(), 1)),
            Diagnostic::error("unlabeled prose"),
            Diagnostic::note("note prose").with_highlight(Span::new(0, 1)),
        ];
        let uri = Url::parse("https://example.org/analysis.wdl").unwrap();
        let value = file_value(&uri, &parsed.text().to_string(), &diagnostics);
        assert_eq!(
            value,
            json!({
                "source": "https://example.org/analysis.wdl",
                "hash": {
                    "algorithm": "blake3",
                    "value": blake3::hash(text.as_bytes()).to_hex().to_string()
                },
                "diagnostics": [
                    {
                        "rule": "ExampleRule",
                        "severity": "warning",
                        "labels": [
                            { "primary": true, "start": 14, "end": 16 },
                            { "primary": false, "start": 16, "end": 17 }
                        ]
                    },
                    { "rule": null, "severity": "error", "labels": [] },
                    {
                        "rule": null,
                        "severity": "note",
                        "labels": [{ "primary": true, "start": 0, "end": 1 }]
                    }
                ]
            })
        );
        let serialized = serde_json::to_string(&value).unwrap();
        for excluded in [
            "diagnostic prose",
            "label prose",
            "help prose",
            "fix prose",
            "unlabeled prose",
            "note prose",
        ] {
            assert!(!serialized.contains(excluded));
        }
    }

    #[test]
    fn whole_source_hash_preserves_content_and_line_endings() {
        let uri = Url::parse("https://example.org/source.wdl").unwrap();
        let diagnostic = Diagnostic::warning("ignored").with_highlight(Span::new(0, 1));
        let digest = |text| {
            file_value(&uri, text, std::slice::from_ref(&diagnostic))["hash"]["value"].clone()
        };

        assert_eq!(
            file_value(&uri, "", &[])["hash"]["value"],
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
        assert_ne!(digest("a tail"), digest("a changed tail"));
        assert_ne!(digest("a\n"), digest("a\r\n"));
        for hash in [
            digest("a tail"),
            digest("a changed tail"),
            digest("a\n"),
            digest("a\r\n"),
        ] {
            let hash = hash.as_str().unwrap();
            assert_eq!(hash.len(), 64);
            assert!(
                hash.bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            );
        }
    }

    #[test]
    fn source_identity_handles_absolute_paths_spaces_and_remote_uris() {
        let directory = tempfile::TempDir::new().unwrap();
        let folder = directory.path().join("folder with spaces");
        std::fs::create_dir(&folder).unwrap();
        for filename in [
            "workflow with spaces.wdl",
            "workflow%name.wdl",
            "workflow%20name.wdl",
        ] {
            let path = folder.join(filename);
            std::fs::write(&path, "").unwrap();
            let file_uri = Url::from_file_path(&path).unwrap();
            if filename == "workflow%20name.wdl" {
                assert!(file_uri.path().contains("workflow%2520name.wdl"));
            }
            assert_eq!(
                file_value(&file_uri, "", &[])["source"],
                path.to_str().unwrap()
            );
        }

        let remote =
            Url::parse("https://example.org/folder%20with%20spaces/workflow.wdl?x=1").unwrap();
        assert_eq!(file_value(&remote, "", &[])["source"], remote.as_str());
    }

    #[cfg(unix)]
    #[test]
    fn invalid_file_uri_and_non_utf8_path_return_errors() {
        let remote_host = Url::parse("file://example.org/workflow.wdl").unwrap();
        let error = FileReport::from_source(&remote_host, "", &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("cannot convert file URI"), "{error}");

        let non_utf8 = Url::parse("file:///tmp/%FF.wdl").unwrap();
        assert!(non_utf8.to_file_path().is_ok());
        let error = FileReport::from_source(&non_utf8, "", &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("non-UTF-8 filesystem path"), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn invalid_windows_file_uri_returns_error() {
        let invalid_drive = Url::parse("file:///not-a-drive/workflow.wdl").unwrap();
        let error = FileReport::from_source(&invalid_drive, "", &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("cannot convert file URI"), "{error}");
    }

    #[tokio::test]
    async fn builder_keeps_analyzed_diagnostics_and_hash_after_file_changes() {
        use wdl::diagnostics::Mode;

        use crate::analysis::Analysis;
        use crate::analysis::Source;

        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("workflow with spaces.wdl");
        let analyzed_text =
            "version 1.1\n# é\nworkflow test {\n    input {\n        Int unused_value\n    }\n}\n";
        std::fs::write(&path, analyzed_text).unwrap();
        let uri = Url::from_file_path(&path).unwrap();
        let results = Analysis::default()
            .add_source(Source::File(uri))
            .linting(true)
            .run(Mode::Full, false)
            .await
            .unwrap();
        let document = results.as_slice()[0].document();
        assert_eq!(document.root().text().to_string(), analyzed_text);
        let diagnostics: Vec<_> = document
            .diagnostics()
            .filter(|diagnostic| diagnostic.rule() == Some("UnusedInput"))
            .collect();
        assert_eq!(diagnostics.len(), 1);
        let start = analyzed_text.find("unused_value").unwrap();
        let prefix = &analyzed_text[..start];
        assert!(prefix.len() > prefix.chars().count());
        let end = start + "unused_value".len();

        std::fs::write(&path, "version 1.0\n# changed on disk\n").unwrap();
        let mut report = JsonReport::default();
        report.push_file(document, diagnostics).unwrap();
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(value["files"][0]["source"], path.to_str().unwrap());
        assert_eq!(
            value["files"][0]["hash"]["value"],
            blake3::hash(analyzed_text.as_bytes()).to_hex().to_string()
        );
        assert_eq!(
            value["files"][0]["diagnostics"],
            json!([{
                "rule": "UnusedInput",
                "severity": "warning",
                "labels": [{ "primary": true, "start": start, "end": end }]
            }])
        );
    }
}
