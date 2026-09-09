//! Tests for diagnostics in the LSP.

use async_lsp::lsp_types::DeleteFilesParams;
use async_lsp::lsp_types::Diagnostic;
use async_lsp::lsp_types::DiagnosticSeverity;
use async_lsp::lsp_types::DiagnosticTag;
use async_lsp::lsp_types::DidChangeTextDocumentParams;
use async_lsp::lsp_types::DidCloseTextDocumentParams;
use async_lsp::lsp_types::DidOpenTextDocumentParams;
use async_lsp::lsp_types::DocumentDiagnosticParams;
use async_lsp::lsp_types::DocumentDiagnosticReport;
use async_lsp::lsp_types::DocumentDiagnosticReportResult;
use async_lsp::lsp_types::FileDelete;
use async_lsp::lsp_types::NumberOrString;
use async_lsp::lsp_types::Position;
use async_lsp::lsp_types::Range;
use async_lsp::lsp_types::TextDocumentContentChangeEvent;
use async_lsp::lsp_types::TextDocumentIdentifier;
use async_lsp::lsp_types::TextDocumentItem;
use async_lsp::lsp_types::VersionedTextDocumentIdentifier;
use async_lsp::lsp_types::WorkspaceDiagnosticReportResult;
use async_lsp::lsp_types::WorkspaceDocumentDiagnosticReport;
use async_lsp::lsp_types::notification::DidChangeTextDocument;
use async_lsp::lsp_types::notification::DidCloseTextDocument;
use async_lsp::lsp_types::notification::DidDeleteFiles;
use async_lsp::lsp_types::notification::DidOpenTextDocument;
use async_lsp::lsp_types::request::DocumentDiagnosticRequest;
use wdl_lint::Baseline;
use wdl_lint::BaselineEntry;
use wdl_lsp::LintOptions;
use wdl_lsp::UserOptions;

use crate::common::TestContextBuilder;

/// Extracts all diagnostics from a workspace diagnostic report.
fn diagnostics(report: &WorkspaceDiagnosticReportResult) -> Vec<Diagnostic> {
    let WorkspaceDiagnosticReportResult::Report(report) = report else {
        return Vec::new();
    };

    report
        .items
        .iter()
        .flat_map(|item| match item {
            WorkspaceDocumentDiagnosticReport::Full(full) => {
                full.full_document_diagnostic_report.items.clone()
            }
            WorkspaceDocumentDiagnosticReport::Unchanged(_) => Vec::new(),
        })
        .collect()
}

/// Extracts all diagnostic rule codes from a workspace diagnostic report.
fn diagnostic_codes(report: &WorkspaceDiagnosticReportResult) -> Vec<String> {
    diagnostics(report)
        .into_iter()
        .filter_map(|d| match d.code {
            Some(async_lsp::lsp_types::NumberOrString::String(s)) => Some(s),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn baseline_suppresses_matching_diagnostics() {
    let mut ctx = TestContextBuilder::new("baseline")
        .user_options(UserOptions {
            lint: LintOptions {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        })
        .build_with_options_fn(|workspace, server_options, _| {
            let hash = blake3::hash(b"x").to_hex();
            let baseline = Baseline::new(vec![
                BaselineEntry::new("InputName", "source.wdl", hash),
                BaselineEntry::new("UnusedInput", "source.wdl", hash),
            ])
            .with_base_dir(workspace.to_path_buf());

            server_options.baseline = Some(baseline);
        });
    ctx.initialize().await;
    let report = ctx.workspace_diagnostic().await;
    let codes = diagnostic_codes(&report);

    assert!(
        codes.contains(&"MetaSections".to_string()),
        "`MetaSections` should not be suppressed; got: {codes:?}"
    );
    assert!(
        !codes.contains(&"InputName".to_string()),
        "`InputName` should be suppressed; got: {codes:?}"
    );
    assert!(
        !codes.contains(&"UnusedInput".to_string()),
        "`UnusedInput` should be suppressed; got: {codes:?}"
    );
}

#[tokio::test]
async fn no_baseline_reports_all_diagnostics() {
    let mut ctx = TestContextBuilder::new("baseline")
        .user_options(UserOptions {
            lint: LintOptions {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        })
        .build();
    ctx.initialize().await;
    let report = ctx.workspace_diagnostic().await;
    let codes = diagnostic_codes(&report);

    assert!(
        codes.contains(&"MetaSections".to_string()),
        "`MetaSections` should be reported; got: {codes:?}"
    );
    assert!(
        codes.contains(&"InputName".to_string()),
        "`InputName` should be reported; got: {codes:?}"
    );
    assert!(
        codes.contains(&"UnusedInput".to_string()),
        "`UnusedInput` should be reported; got: {codes:?}"
    );
}

#[tokio::test]
async fn baseline_still_suppresses_after_repeated_pulls() {
    let mut ctx = TestContextBuilder::new("baseline")
        .user_options(UserOptions {
            lint: LintOptions {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        })
        .build_with_options_fn(|workspace, server_options, _| {
            let hash = blake3::hash(b"x").to_hex();
            let baseline = Baseline::new(vec![
                BaselineEntry::new("InputName", "source.wdl", hash),
                BaselineEntry::new("UnusedInput", "source.wdl", hash),
            ])
            .with_base_dir(workspace.to_path_buf());

            server_options.baseline = Some(baseline);
        });

    ctx.initialize().await;
    let first = ctx.workspace_diagnostic().await;
    let codes = diagnostic_codes(&first);
    assert!(
        !codes.contains(&"InputName".to_string()),
        "`InputName` should be suppressed on first pull; got: {codes:?}"
    );
    assert!(
        !codes.contains(&"UnusedInput".to_string()),
        "`UnusedInput` should be suppressed on first pull; got: {codes:?}"
    );

    for pull in 2..=3 {
        let report = ctx.workspace_diagnostic().await;
        let codes = diagnostic_codes(&report);
        assert!(
            !codes.contains(&"InputName".to_string()),
            "`InputName` should still be suppressed on pull {pull}; got: {codes:?}"
        );
        assert!(
            !codes.contains(&"UnusedInput".to_string()),
            "`UnusedInput` should still be suppressed on pull {pull}; got: {codes:?}"
        );
    }
}

#[tokio::test]
async fn diagnostic_tags_are_emitted() {
    let mut ctx = TestContextBuilder::new("tagged-diagnostics")
        .user_options(UserOptions {
            lint: LintOptions {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        })
        .build();

    ctx.initialize().await;
    let report = ctx.workspace_diagnostic().await;

    let mut found_unused = false;
    let mut found_deprecated = false;
    for diagnostic in diagnostics(&report) {
        let Some(NumberOrString::String(id)) = diagnostic.code else {
            continue;
        };

        match &*id {
            "UnusedInput" => {
                if diagnostic
                    .tags
                    .is_none_or(|tags| !tags.contains(&DiagnosticTag::UNNECESSARY))
                {
                    panic!("expected `UnusedInput` to be tagged with `unnecessary`")
                }

                found_unused = true;
            }
            "DeprecatedRuntimeSection" => {
                if diagnostic
                    .tags
                    .is_none_or(|tags| !tags.contains(&DiagnosticTag::DEPRECATED))
                {
                    panic!("expected `DeprecatedRuntimeSection` to be tagged with `deprecated`")
                }

                found_deprecated = true;
            }
            _ => {}
        }
    }

    assert!(found_unused, "expected `UnusedInput` diagnostic");
    assert!(
        found_deprecated,
        "expected `DeprecatedRuntimeSection` diagnostic"
    );
}

fn assert_diagnostics(response: Vec<Diagnostic>, mut expected: Vec<Diagnostic>) {
    for actual in response {
        let matched = expected.iter().position(|expected| {
            expected.range == actual.range
                && expected.severity == actual.severity
                && actual.message.starts_with(expected.message.as_str())
        });

        if let Some(index) = matched {
            expected.remove(index);
        } else {
            panic!("unexpected diagnostic returned: {actual:?}");
        }
    }

    assert!(
        expected.is_empty(),
        "some expected items were not returned: {expected:?}"
    );
}

#[tokio::test]
async fn should_report_test_yaml_diagnostics() {
    let mut ctx = TestContextBuilder::new("diagnostics").build();
    ctx.initialize().await;

    let doc = ctx.text_document("source.yaml", "yaml");
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams { text_document: doc })
        .unwrap();

    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();

    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("Expected diagnostic report");
    };

    let missing_target_diagnostic = Diagnostic {
        range: Range {
            start: Position {
                line: 9,
                character: 0,
            },
            end: Position {
                line: 9,
                character: 10,
            },
        },
        severity: Some(DiagnosticSeverity::ERROR),
        message: "no target named `FakeTarget`".to_string(),
        ..Diagnostic::default()
    };
    let expected = vec![
        Diagnostic {
            range: Range {
                start: Position {
                    line: 3,
                    character: 6,
                },
                end: Position {
                    line: 3,
                    character: 18,
                },
            },
            severity: Some(DiagnosticSeverity::ERROR),
            message: "no input named `not_an_input`".to_string(),
            ..Diagnostic::default()
        },
        Diagnostic {
            range: Range {
                start: Position {
                    line: 7,
                    character: 8,
                },
                end: Position {
                    line: 7,
                    character: 21,
                },
            },
            severity: Some(DiagnosticSeverity::ERROR),
            message: "no output named `not_an_output`".to_string(),
            ..Diagnostic::default()
        },
        missing_target_diagnostic.clone(),
    ];

    assert_diagnostics(report.full_document_diagnostic_report.items, expected);

    // Pulling diagnostics again with previous_result_id set should return
    // Unchanged
    let unchanged_report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.yaml"),
            },
            identifier: None,
            previous_result_id: report.full_document_diagnostic_report.result_id.clone(),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();

    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Unchanged(unchanged)) =
        unchanged_report
    else {
        panic!("expected unchanged diagnostic report");
    };
    assert_eq!(
        Some(unchanged.unchanged_document_diagnostic_report.result_id),
        report.full_document_diagnostic_report.result_id
    );

    // Move the fake target to the top of the document
    ctx.server
        .notify::<DidChangeTextDocument>(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: ctx.doc_uri("source.yaml"),
                version: 1,
            },
            content_changes: vec![
                TextDocumentContentChangeEvent {
                    range: Some(Range {
                        start: Position {
                            line: 9,
                            character: 0,
                        },
                        end: Position {
                            line: 10,
                            character: 23,
                        },
                    }),
                    range_length: None,
                    text: "".to_string(),
                },
                TextDocumentContentChangeEvent {
                    range: Some(Range {
                        start: Position {
                            line: 0,
                            character: 0,
                        },
                        end: Position {
                            line: 0,
                            character: 0,
                        },
                    }),
                    range_length: None,
                    text: r#"FakeTarget:
  - name: broken_target
"#
                    .to_string(),
                },
            ],
        })
        .unwrap();

    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();

    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("Expected diagnostic report");
    };

    let missing_target = report
        .full_document_diagnostic_report
        .items
        .iter()
        .find(|d| d.message.starts_with("no target named `FakeTarget`"))
        .expect("should produce a missing target diagnostic");
    assert_eq!(
        missing_target.range.start.line,
        missing_target_diagnostic.range.start.line - 9
    );
    assert_eq!(
        missing_target.range.end.line,
        missing_target_diagnostic.range.start.line - 9
    );
}

#[tokio::test]
#[test_log::test]
async fn should_report_yaml_parse_diagnostics_without_wdl() {
    // Parse diagnostics should always show once a test YAML is recognized with
    // an associated WDL, even if the associated WDL is no longer present.

    let mut ctx = TestContextBuilder::new("orphaned_test").build();
    ctx.initialize().await;

    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: ctx.text_document("source.yaml", "yaml"),
        })
        .unwrap();

    // The first diagnostic report should be empty, we don't recognize the YAML
    // as a test definition yet
    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();

    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("Expected diagnostic report");
    };

    assert!(report.full_document_diagnostic_report.items.is_empty());

    // Opening an associated WDL marks the test YAML as recognized
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: ctx.doc_uri("source.wdl"),
                language_id: "wdl".to_string(),
                version: 0,
                text: "version 1.1\n".to_string(),
            },
        })
        .unwrap();

    // Closing and deleting the associated WDL should still leave the test YAML
    // recognized so parse diagnostics continue to be reported.
    ctx.server
        .notify::<DidCloseTextDocument>(DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.wdl"),
            },
        })
        .unwrap();
    ctx.server
        .notify::<DidDeleteFiles>(DeleteFilesParams {
            files: vec![FileDelete {
                uri: ctx.doc_uri("source.wdl").to_string(),
            }],
        })
        .unwrap();

    ctx.server
        .notify::<DidChangeTextDocument>(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: ctx.doc_uri("source.yaml"),
                version: 1,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "random_junk: [".to_string(),
            }],
        })
        .unwrap();

    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();

    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("Expected diagnostic report");
    };

    assert!(!report.full_document_diagnostic_report.items.is_empty());
}

#[tokio::test]
async fn should_ignore_orphaned_test() {
    let mut ctx = TestContextBuilder::new("orphaned_test").build();
    ctx.initialize().await;

    let doc = ctx.text_document("source.yaml", "yaml");
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams { text_document: doc })
        .unwrap();

    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();

    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("Expected diagnostic report");
    };

    assert!(report.full_document_diagnostic_report.items.is_empty());
}

#[tokio::test]
async fn should_prioritize_sibling_wdl_over_parent() {
    // For the test `test/foo.yaml`, there are two possible associated WDLs:
    // `./foo.wdl` or `../foo.wdl`. The former should always be prioritized.

    let mut ctx = TestContextBuilder::new("duplicate_test").build();
    ctx.initialize().await;

    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: ctx.text_document("test/foo.yaml", "yaml"),
        })
        .unwrap();

    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("test/foo.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();

    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("Expected diagnostic report");
    };

    assert!(
        report.full_document_diagnostic_report.items.is_empty(),
        "sibling WDL should be chosen"
    );

    // Now edit foo.yaml to target parent_task
    ctx.server
        .notify::<DidChangeTextDocument>(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: ctx.doc_uri("test/foo.yaml"),
                version: 1,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "parent_task:\n  - name: test_parent\n".to_string(),
            }],
        })
        .unwrap();

    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("test/foo.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();

    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("Expected diagnostic report");
    };

    let has_missing_parent_target = report
        .full_document_diagnostic_report
        .items
        .iter()
        .any(|d| d.message.starts_with("no target named `parent_task`"));
    assert!(
        has_missing_parent_target,
        "sibling WDL does not have parent_task, so it should report an error"
    );
}

#[tokio::test]
async fn should_recognize_open_test_yaml_on_wdl_create() {
    let mut ctx = TestContextBuilder::new("orphaned_test").build();
    ctx.initialize().await;

    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: ctx.text_document("source.yaml", "yaml"),
        })
        .unwrap();

    // Initially unrecognized
    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();
    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("expected diagnostic report");
    };
    assert!(report.full_document_diagnostic_report.items.is_empty());

    // `source.yaml` should be recognized from a `DidCreateFiles` notification
    // alone
    ctx.create_file("source.wdl", "version 1.4").await;

    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();
    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("expected diagnostic report");
    };
    assert!(
        !report.full_document_diagnostic_report.items.is_empty(),
        "creating associated WDL should recognize already-open test YAML"
    );
}

#[tokio::test]
async fn should_recognize_open_test_yaml_on_wdl_rename() {
    let mut ctx = TestContextBuilder::new("orphaned_test").build();
    ctx.initialize().await;

    ctx.create_file("renamed.yaml", "missing_target:\n  - name: t")
        .await;
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: ctx.text_document("renamed.yaml", "yaml"),
        })
        .unwrap();

    // Renaming `temp.wdl` -> `renamed.wdl` should attach it to `renamed.yaml`
    ctx.create_file("temp.wdl", "version 1.4").await;
    ctx.rename_file("temp.wdl", "renamed.wdl").await;

    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("renamed.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();
    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("expected diagnostic report");
    };
    assert!(
        report
            .full_document_diagnostic_report
            .items
            .iter()
            .any(|d| d.message.starts_with("no target named `missing_target`")),
        "renaming a WDL into place should recognize already-open test YAML"
    );
}

#[tokio::test]
async fn should_recognize_multiple_test_yamls_for_single_wdl() {
    let mut ctx = TestContextBuilder::new("orphaned_test").build();
    ctx.initialize().await;

    std::fs::create_dir_all(ctx.doc_path("test")).unwrap();

    // Open both sibling and nested test YAMLs before `source.wdl` exists
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: ctx.text_document("source.yaml", "yaml"),
        })
        .unwrap();

    ctx.create_file("test/source.yaml", "missing_nested:\n  - name: t")
        .await;
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: ctx.text_document("test/source.yaml", "yaml"),
        })
        .unwrap();

    // Opening `source.wdl` should recognize *both* test YAMLs
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: ctx.doc_uri("source.wdl"),
                language_id: "wdl".to_string(),
                version: 0,
                text: "version 1.4".to_string(),
            },
        })
        .unwrap();

    for path in ["source.yaml", "test/source.yaml"] {
        let report = ctx
            .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
                text_document: TextDocumentIdentifier {
                    uri: ctx.doc_uri(path),
                },
                identifier: None,
                previous_result_id: None,
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .unwrap();
        let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
        else {
            panic!("expected diagnostic report for {path}");
        };
        assert!(
            !report.full_document_diagnostic_report.items.is_empty(),
            "expected diagnostics for {path}"
        );
    }
}

#[tokio::test]
async fn should_prioritize_sibling_wdl_on_create() {
    let mut ctx = TestContextBuilder::new("orphaned_test").build();
    ctx.initialize().await;

    ctx.create_file("foo.wdl", "version 1.4\ntask parent_task {}")
        .await;

    std::fs::create_dir_all(ctx.doc_path("test")).unwrap();

    ctx.create_file("test/foo.yaml", "parent_task:\n  - name: t")
        .await;
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: ctx.text_document("test/foo.yaml", "yaml"),
        })
        .unwrap();

    // Initially associated with parent `foo.wdl` -> valid
    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("test/foo.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();
    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("expected diagnostic report");
    };
    assert!(report.full_document_diagnostic_report.items.is_empty());

    // Creating sibling `test/foo.wdl` should take priority over parent
    // `foo.wdl`
    ctx.create_file("test/foo.wdl", "version 1.4\ntask sibling_task {}")
        .await;

    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("test/foo.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();
    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("expected diagnostic report");
    };
    assert!(
        report
            .full_document_diagnostic_report
            .items
            .iter()
            .any(|d| d.message.starts_with("no target named `parent_task`")),
        "sibling WDL should take priority over parent WDL"
    );
}

#[tokio::test]
async fn should_fallback_to_parent_wdl_on_sibling_delete() {
    let mut ctx = TestContextBuilder::new("duplicate_test").build();
    ctx.initialize().await;

    let mut doc = ctx.text_document("test/foo.yaml", "yaml");
    doc.text = "parent_task:\n  - name: t\n".to_string();
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams { text_document: doc })
        .unwrap();

    // Initially associated with sibling `test/foo.wdl` (which will have errors)
    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("test/foo.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();
    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("expected diagnostic report");
    };
    assert!(
        report
            .full_document_diagnostic_report
            .items
            .iter()
            .any(|d| d.message.starts_with("no target named `parent_task`")),
        "initially associated with sibling WDL"
    );

    // Deleting sibling `test/foo.wdl` should fall back to parent `foo.wdl`
    ctx.delete_file("test/foo.wdl").await;

    let report = ctx
        .request::<DocumentDiagnosticRequest>(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("test/foo.yaml"),
            },
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();
    let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(report)) = report
    else {
        panic!("expected diagnostic report");
    };
    assert!(
        report.full_document_diagnostic_report.items.is_empty(),
        "deleting sibling WDL should fall back to parent WDL"
    );
}
