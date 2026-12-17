//! JSON diagnostic report data for `check` and `lint`.

use serde::Serialize;
use url::Url;
use wdl::analysis::Document;
use wdl::ast::AstNode as _;
use wdl::ast::Diagnostic;

/// Identifies the JSON output format independently of the Sprocket release.
/// Incompatible structural or semantic changes require considering an
/// increment; this does not override COMPATIBILITY.md.
pub(crate) const JSON_SCHEMA_VERSION: u32 = 1;

/// A report containing the files selected by the caller.
#[derive(Debug, Serialize)]
pub(crate) struct JsonReport {
    /// Version of the schema used to serialize this report.
    schema_version: u32,
    /// Reported files in insertion order.
    files: Vec<FileReport>,
}

impl Default for JsonReport {
    fn default() -> Self {
        Self {
            schema_version: JSON_SCHEMA_VERSION,
            files: Vec::new(),
        }
    }
}

impl JsonReport {
    /// Adds a document and only the diagnostics selected by the caller.
    pub(crate) fn push_file<'a>(
        &mut self,
        document: &Document,
        diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
    ) {
        let uri = document.uri();
        let source_text = document.root().text().to_string();
        self.files
            .push(FileReport::from_source(&uri, &source_text, diagnostics));
    }
}

/// A file and its selected diagnostics.
#[derive(Debug, Serialize)]
struct FileReport {
    /// Absolute UTF-8 local path, or the original URI if conversion fails or is
    /// remote.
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
    ) -> Self {
        let source = if uri.scheme() == "file" {
            uri.to_file_path()
                .ok()
                .filter(|path| path.is_absolute())
                .and_then(|path| path.to_str().map(str::to_owned))
                .unwrap_or_else(|| uri.as_str().to_owned())
        } else {
            uri.as_str().to_owned()
        };

        Self {
            source,
            hash: SourceHash {
                algorithm: "blake3",
                value: blake3::hash(source_text.as_bytes()).to_hex().to_string(),
            },
            diagnostics: diagnostics
                .into_iter()
                .map(DiagnosticReport::from)
                .collect(),
        }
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

/// Data extracted from one diagnostic.
#[derive(Debug, Serialize)]
struct DiagnosticReport {
    /// Rule identifier, or null if the diagnostic has no rule.
    rule: Option<String>,
    /// Lowercase diagnostic severity.
    severity: String,
    /// Diagnostic message.
    message: String,
    /// Optional diagnostic help text.
    help: Option<String>,
    /// Optional diagnostic fix text.
    fix: Option<String>,
    /// Actual labels in their original order.
    labels: Vec<LabelReport>,
}

impl From<&Diagnostic> for DiagnosticReport {
    fn from(diagnostic: &Diagnostic) -> Self {
        Self {
            rule: diagnostic.rule().map(str::to_owned),
            severity: diagnostic.severity().to_string(),
            message: diagnostic.message().to_owned(),
            help: diagnostic.help().map(str::to_owned),
            fix: diagnostic.fix().map(str::to_owned),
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
    use super::JSON_SCHEMA_VERSION;
    use super::JsonReport;

    fn file_value(uri: &Url, text: &str, diagnostics: &[Diagnostic]) -> Value {
        serde_json::to_value(FileReport::from_source(uri, text, diagnostics)).unwrap()
    }

    #[test]
    fn empty_report_and_clean_files() {
        let empty = serde_json::to_value(JsonReport::default()).unwrap();
        assert_eq!(empty["schema_version"].as_u64(), Some(1));
        assert_eq!(empty, json!({ "schema_version": 1, "files": [] }));

        let uri = Url::parse("https://example.org/clean.wdl").unwrap();
        let mut report = JsonReport::default();
        report.files.push(FileReport::from_source(&uri, "", &[]));
        report
            .files
            .push(FileReport::from_source(&uri, "version 1.0\n", &[]));
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(
            value["schema_version"].as_u64(),
            Some(u64::from(JSON_SCHEMA_VERSION))
        );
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
            Diagnostic::warning("expected \"quoted\"\nUnicode: \u{03bb}")
                .with_rule("ExampleRule")
                .with_help("help prose")
                .with_fix("fix prose")
                .with_label("label prose", Span::new(start, "é".len()))
                .with_label("secondary prose", Span::new(start + "é".len(), 1)),
            Diagnostic::error("unlabeled prose"),
            Diagnostic::note("note prose").with_highlight(Span::new(0, 1)),
        ];
        let uri = Url::parse("https://example.org/analysis.wdl").unwrap();
        let file = FileReport::from_source(&uri, text, &diagnostics);
        let value: Value = serde_json::from_slice(&serde_json::to_vec(&file).unwrap()).unwrap();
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
                        "message": diagnostics[0].message(),
                        "help": diagnostics[0].help(),
                        "fix": diagnostics[0].fix(),
                        "labels": [
                            { "primary": true, "start": 14, "end": 16 },
                            { "primary": false, "start": 16, "end": 17 }
                        ]
                    },
                    { "rule": null, "severity": "error", "message": diagnostics[1].message(),
                      "help": null, "fix": null, "labels": [] },
                    {
                        "rule": null,
                        "severity": "note",
                        "message": diagnostics[2].message(),
                        "help": null,
                        "fix": null,
                        "labels": [{ "primary": true, "start": 0, "end": 1 }]
                    }
                ]
            })
        );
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
    fn unconvertible_file_uri_preserves_source_identity() {
        let remote_host = Url::parse("file://example.org/workflow.wdl").unwrap();
        assert!(remote_host.to_file_path().is_err());
        assert_eq!(
            file_value(&remote_host, "", &[])["source"],
            remote_host.as_str()
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_local_filename_keeps_hash_diagnostics_and_other_files() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt as _;

        let directory = tempfile::TempDir::new().unwrap();
        let ordinary_path = directory.path().join("ordinary.wdl");
        let unusual_path = directory
            .path()
            .join(OsString::from_vec(b"workflow-\xff.wdl".to_vec()));
        let text = "version 1.1\n";
        std::fs::write(&ordinary_path, text).unwrap();
        std::fs::write(&unusual_path, text).unwrap();
        let ordinary_uri = Url::from_file_path(&ordinary_path).unwrap();
        let unusual_uri = Url::from_file_path(&unusual_path).unwrap();
        assert!(unusual_uri.to_file_path().unwrap().to_str().is_none());

        let diagnostic = Diagnostic::warning("selected").with_rule("ExampleRule");
        let mut report = JsonReport::default();
        report
            .files
            .push(FileReport::from_source(&ordinary_uri, text, &[]));
        report.files.push(FileReport::from_source(
            &unusual_uri,
            text,
            std::slice::from_ref(&diagnostic),
        ));

        let serialized = serde_json::to_string(&report).unwrap();
        let value: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        let files = value["files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["source"], ordinary_path.to_str().unwrap());
        assert_eq!(files[1]["source"], unusual_uri.as_str());
        assert_eq!(
            files[1]["hash"],
            json!({
                "algorithm": "blake3",
                "value": blake3::hash(text.as_bytes()).to_hex().to_string()
            })
        );
        assert_eq!(
            files[1]["diagnostics"],
            json!([{ "rule": "ExampleRule", "severity": "warning", "message": diagnostic.message(),
                     "help": null, "fix": null, "labels": [] }])
        );
    }

    #[cfg(windows)]
    #[test]
    fn invalid_windows_file_uri_preserves_source_identity() {
        let invalid_drive = Url::parse("file:///not-a-drive/workflow.wdl").unwrap();
        assert!(invalid_drive.to_file_path().is_err());
        assert_eq!(
            file_value(&invalid_drive, "", &[])["source"],
            invalid_drive.as_str()
        );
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
        let diagnostic = diagnostics[0];
        report.push_file(document, diagnostics);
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
                "message": diagnostic.message(),
                "help": diagnostic.help(),
                "fix": diagnostic.fix(),
                "labels": [{ "primary": true, "start": start, "end": end }]
            }])
        );
    }
}
