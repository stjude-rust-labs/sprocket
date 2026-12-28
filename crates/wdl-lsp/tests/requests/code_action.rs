//! Integration tests for the `textDocument/codeAction` request.

use async_lsp::lsp_types::CodeAction;
use async_lsp::lsp_types::CodeActionContext;
use async_lsp::lsp_types::CodeActionKind;
use async_lsp::lsp_types::CodeActionOrCommand;
use async_lsp::lsp_types::CodeActionParams;
use async_lsp::lsp_types::Diagnostic;
use async_lsp::lsp_types::DidChangeTextDocumentParams;
use async_lsp::lsp_types::DidOpenTextDocumentParams;
use async_lsp::lsp_types::DocumentChanges;
use async_lsp::lsp_types::NumberOrString;
use async_lsp::lsp_types::OneOf;
use async_lsp::lsp_types::Position;
use async_lsp::lsp_types::Range;
use async_lsp::lsp_types::TextDocumentContentChangeEvent;
use async_lsp::lsp_types::TextDocumentIdentifier;
use async_lsp::lsp_types::TextEdit;
use async_lsp::lsp_types::VersionedTextDocumentIdentifier;
use async_lsp::lsp_types::WorkspaceDiagnosticReportResult;
use async_lsp::lsp_types::WorkspaceDocumentDiagnosticReport;
use async_lsp::lsp_types::WorkspaceEditClientCapabilities;
use async_lsp::lsp_types::notification::DidChangeTextDocument;
use async_lsp::lsp_types::notification::DidOpenTextDocument;
use async_lsp::lsp_types::request::CodeActionRequest;
use wdl_lsp::LintOptions;
use wdl_lsp::UserOptions;

use crate::common::TestContext;
use crate::common::TestContextBuilder;

/// The client's version of the document when it is opened.
const VERSION: i32 = 7;

async fn setup() -> TestContext {
    setup_with(true, "\n").await
}

/// Opens the document with the given line endings in a client that may support
/// versioned document changes.
async fn setup_with(document_changes: bool, newline: &str) -> TestContext {
    let mut ctx = TestContextBuilder::new("code_action")
        .user_options(UserOptions {
            lint: LintOptions {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        })
        .build();
    ctx.initialize_with_capabilities_fn(|capabilities| {
        let workspace = capabilities.workspace.get_or_insert_default();
        workspace.workspace_edit = Some(WorkspaceEditClientCapabilities {
            document_changes: Some(document_changes),
            ..Default::default()
        });
    })
    .await;

    let mut text_document = ctx.text_document("source.wdl", "wdl");
    text_document.version = VERSION;
    text_document.text = text_document.text.replace('\n', newline);
    ctx.notify::<DidOpenTextDocument>(DidOpenTextDocumentParams { text_document })
        .unwrap();
    ctx
}

/// Pulls the current diagnostics for one rule from the open document.
async fn diagnostics(ctx: &mut TestContext, rule: &str) -> Vec<Diagnostic> {
    let WorkspaceDiagnosticReportResult::Report(report) = ctx.workspace_diagnostic().await else {
        panic!("expected a full report");
    };
    let [WorkspaceDocumentDiagnosticReport::Full(full)] = report.items.as_slice() else {
        panic!("expected a single document");
    };

    let code = Some(NumberOrString::String(rule.to_string()));
    full.full_document_diagnostic_report
        .items
        .iter()
        .filter(|d| d.code == code)
        .cloned()
        .collect()
}

async fn actions(ctx: &TestContext, diagnostics: Vec<Diagnostic>) -> Vec<CodeAction> {
    ctx.request::<CodeActionRequest>(CodeActionParams {
        text_document: TextDocumentIdentifier {
            uri: ctx.doc_uri("source.wdl"),
        },
        range: diagnostics[0].range,
        context: CodeActionContext {
            diagnostics,
            ..Default::default()
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    })
    .await
    .expect("request should succeed")
    .unwrap_or_default()
    .into_iter()
    .map(|a| match a {
        CodeActionOrCommand::CodeAction(a) => a,
        CodeActionOrCommand::Command(_) => panic!("expected a code action"),
    })
    .collect()
}

/// Gets the single edit of an action, which must target the opened version.
fn versioned_edit(ctx: &TestContext, action: &CodeAction) -> TextEdit {
    let edit = action.edit.as_ref().unwrap();
    assert_eq!(edit.changes, None);
    let Some(DocumentChanges::Edits(documents)) = &edit.document_changes else {
        panic!("expected document edits");
    };
    let [document] = documents.as_slice() else {
        panic!("expected a single document");
    };
    assert_eq!(document.text_document.uri, ctx.doc_uri("source.wdl"));
    assert_eq!(document.text_document.version, Some(VERSION));
    let [OneOf::Left(edit)] = document.edits.as_slice() else {
        panic!("expected a single edit");
    };
    edit.clone()
}

/// Applies the returned UTF-16 edit through the server's incremental sync.
async fn apply(
    ctx: &TestContext,
    diagnostic: Diagnostic,
    title: &str,
    position: Position,
    text: &str,
) {
    let actions = actions(ctx, vec![diagnostic]).await;
    let action = actions
        .iter()
        .find(|a| a.title == title)
        .unwrap_or_else(|| panic!("expected action `{title}`; got {actions:#?}"));
    assert_eq!(action.kind, Some(CodeActionKind::QUICKFIX));
    let edit = versioned_edit(ctx, action);
    assert_eq!(edit.range, Range::new(position, position));
    assert_eq!(edit.new_text, text);

    ctx.notify::<DidChangeTextDocument>(DidChangeTextDocumentParams {
        text_document: VersionedTextDocumentIdentifier {
            uri: ctx.doc_uri("source.wdl"),
            version: VERSION + 1,
        },
        content_changes: vec![TextDocumentContentChangeEvent {
            range: Some(edit.range),
            range_length: None,
            text: edit.new_text,
        }],
    })
    .unwrap();
}

#[tokio::test]
async fn should_insert_local_exception() {
    let mut ctx = setup().await;
    let mut warnings = diagnostics(&mut ctx, "BashSetSyntax").await;
    assert_eq!(warnings.len(), 2);
    apply(
        &ctx,
        warnings.remove(0),
        "Suppress `BashSetSyntax` for this command section",
        Position::new(3, 4),
        "#@ except: BashSetSyntax\n    ",
    )
    .await;
    let remaining = diagnostics(&mut ctx, "BashSetSyntax").await;
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        remaining[0].range.start.line,
        warnings[0].range.start.line + 1
    );
}

#[tokio::test]
async fn should_insert_document_exception() {
    let mut ctx = setup().await;
    let mut warnings = diagnostics(&mut ctx, "MetaSections").await;
    assert_eq!(warnings.len(), 2);
    apply(
        &ctx,
        warnings.remove(0),
        "Suppress `MetaSections` for this document",
        Position::new(0, 0),
        "#@ except: MetaSections\n",
    )
    .await;
    assert!(diagnostics(&mut ctx, "MetaSections").await.is_empty());
}

#[tokio::test]
async fn should_append_to_existing_exception() {
    let mut ctx = setup().await;
    let mut warnings = diagnostics(&mut ctx, "MetaSections").await;
    let warning = warnings.remove(1);
    apply(
        &ctx,
        warning.clone(),
        "Suppress `MetaSections` for this task definition",
        Position::new(8, 30),
        ", MetaSections",
    )
    .await;
    assert_eq!(diagnostics(&mut ctx, "MetaSections").await, warnings);
    assert_eq!(diagnostics(&mut ctx, "RequirementsSection").await.len(), 1);

    // The old range still points to task b, but its warning is gone.
    assert!(actions(&ctx, vec![warning]).await.is_empty());
}

#[tokio::test]
async fn should_link_every_diagnostic_an_action_fixes() {
    let mut ctx = setup().await;
    let warnings = diagnostics(&mut ctx, "MetaSections").await;
    assert_eq!(warnings.len(), 2);

    let fixes = actions(&ctx, warnings.clone()).await;
    assert_eq!(fixes.len(), 3);
    for fix in fixes {
        // The local fixes are for separate tasks, but the document fix covers
        // both.
        let expected = match versioned_edit(&ctx, &fix).range.start.line {
            0 => &warnings[..],
            2 => &warnings[..1],
            _ => &warnings[1..],
        };
        assert_eq!(fix.diagnostics.as_deref(), Some(expected), "{}", fix.title);
    }
}

#[tokio::test]
async fn should_preserve_crlf_line_endings() {
    let mut ctx = setup_with(true, "\r\n").await;
    let warning = diagnostics(&mut ctx, "BashSetSyntax").await.remove(0);
    let fixes = actions(&ctx, vec![warning]).await;
    assert_eq!(
        versioned_edit(&ctx, &fixes[0]).new_text,
        "#@ except: BashSetSyntax\r\n    "
    );
}

#[tokio::test]
async fn should_fall_back_to_unversioned_changes() {
    let mut ctx = setup_with(false, "\n").await;
    let warning = diagnostics(&mut ctx, "MetaSections").await.remove(0);
    for fix in actions(&ctx, vec![warning]).await {
        let edit = fix.edit.unwrap();
        assert_eq!(edit.document_changes, None);
        assert_eq!(edit.changes.unwrap()[&ctx.doc_uri("source.wdl")].len(), 1);
    }
}

#[tokio::test]
async fn should_ignore_analysis_rules() {
    let mut ctx = setup().await;
    for rule in [
        "DeprecatedPlaceholder",
        "UnusedInput",
        "MeaninglessLintDirective",
    ] {
        let warnings = diagnostics(&mut ctx, rule).await;
        assert!(!warnings.is_empty(), "expected a `{rule}` diagnostic");
        assert!(actions(&ctx, warnings).await.is_empty(), "{rule}");
    }
}

#[tokio::test]
async fn should_skip_stale_ranges_and_keep_valid_actions() {
    let mut ctx = setup().await;
    let valid = diagnostics(&mut ctx, "FlaggedComment").await.remove(0);
    assert_eq!(valid.range.start, Position::new(16, 9));

    // The rocket is two UTF-16 units but four bytes, so byte columns are off by
    // two and must not match.
    let mut bytes = valid.clone();
    bytes.range.start.character += 2;
    bytes.range.end.character += 2;
    assert!(actions(&ctx, vec![bytes]).await.is_empty());

    let stale = diagnostics(&mut ctx, "MetaSections").await.remove(0);
    let mut batch = vec![valid.clone()];
    // Ranges that no current `MetaSections` diagnostic has. They aren't handled
    // individually; they match nothing, so they're all ignored the same way.
    for (line, start, end) in [
        (16, 9, 13),      // Current range, but of a `FlaggedComment` diagnostic
        (22, 0, 99),      // Past the end of the document
        (99, 0, 1),       // Missing line
        (2, 6, 5),        // Reversed
        (2, 5, 15),       // Spills into the next line
        (16, 6, 7),       // Inside the rocket's UTF-16 surrogate pair
        (2, 5, u32::MAX), // Would overflow a byte offset
    ] {
        batch.push(Diagnostic {
            range: Range::new(Position::new(line, start), Position::new(line, end)),
            ..stale.clone()
        });
    }

    let mut fixes = actions(&ctx, batch).await;
    fixes.sort_unstable_by(|a, b| a.title.cmp(&b.title));
    let expected = [
        (
            "Suppress `FlaggedComment` for this document",
            Position::new(0, 0),
            "#@ except: FlaggedComment\n",
        ),
        (
            "Suppress `FlaggedComment` for this task definition",
            Position::new(8, 30),
            ", FlaggedComment",
        ),
    ];
    assert_eq!(fixes.len(), expected.len());
    for (fix, (title, position, text)) in fixes.iter().zip(expected) {
        assert_eq!(fix.title, title);
        assert_eq!(
            fix.diagnostics.as_deref(),
            Some(std::slice::from_ref(&valid))
        );
        let edit = versioned_edit(&ctx, fix);
        assert_eq!(edit.range, Range::new(position, position));
        assert_eq!(edit.new_text, text);
    }

    // Code action requests must not change the document or its diagnostics.
    assert_eq!(diagnostics(&mut ctx, "MetaSections").await.len(), 2);
}
