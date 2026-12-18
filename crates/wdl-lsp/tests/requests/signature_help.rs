//! Integration tests for the `textDocument/signatureHelp` request.

use async_lsp::lsp_types::DidChangeTextDocumentParams;
use async_lsp::lsp_types::Documentation;
use async_lsp::lsp_types::MarkupKind;
use async_lsp::lsp_types::ParameterLabel;
use async_lsp::lsp_types::Position;
use async_lsp::lsp_types::SignatureHelp;
use async_lsp::lsp_types::SignatureHelpParams;
use async_lsp::lsp_types::SignatureHelpTriggerKind;
use async_lsp::lsp_types::TextDocumentContentChangeEvent;
use async_lsp::lsp_types::TextDocumentIdentifier;
use async_lsp::lsp_types::TextDocumentPositionParams;
use async_lsp::lsp_types::VersionedTextDocumentIdentifier;
use async_lsp::lsp_types::notification::DidChangeTextDocument;
use async_lsp::lsp_types::request::SignatureHelpRequest;
use pretty_assertions::assert_eq;

use crate::common::TestContext;
use crate::common::TestContextBuilder;

async fn signature_help_request(
    ctx: &mut TestContext,
    path: &str,
    position: Position,
) -> async_lsp::Result<Option<SignatureHelp>> {
    ctx.request::<SignatureHelpRequest>(SignatureHelpParams {
        text_document_position_params: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri(path),
            },
            position,
        },
        work_done_progress_params: Default::default(),
        context: Some(async_lsp::lsp_types::SignatureHelpContext {
            trigger_kind: SignatureHelpTriggerKind::INVOKED,
            trigger_character: Some("(".to_string()),
            is_retrigger: false,
            active_signature_help: None,
        }),
    })
    .await
}

async fn setup() -> TestContext {
    let mut ctx = TestContextBuilder::new("signature_help").build();
    ctx.initialize().await;
    ctx
}

fn assert_documentation(docs: &Documentation, s: &str) {
    let Documentation::MarkupContent(markup) = docs else {
        panic!("should only ever return markup content");
    };

    assert_eq!(markup.kind, MarkupKind::Markdown);
    assert!(markup.value.contains(s), "{}", markup.value);
}

#[tokio::test]
async fn should_provide_signature_help_for_stdlib_function() {
    let mut ctx = setup().await;

    // Position right after opening parenthesis: read_string(|)
    let response = signature_help_request(&mut ctx, "source.wdl", Position::new(12, 31))
        .await
        .expect("request should succeed");
    let help = response.expect("should have a signature help response");

    assert_eq!(help.signatures.len(), 1);
    assert_eq!(help.active_signature, Some(0));
    assert_eq!(help.active_parameter, Some(0));

    let sig_info = &help.signatures[0];
    assert_eq!(sig_info.label, "read_string(file: File) -> String");
    // assert!(sig_info.documentation.is_some());
    assert_eq!(sig_info.parameters.as_ref().unwrap().len(), 1);

    let param_info = &sig_info.parameters.as_ref().unwrap()[0];
    assert_eq!(param_info.label, ParameterLabel::LabelOffsets([12, 22]));
}

#[tokio::test]
async fn should_highlight_active_parameter() {
    let mut ctx = setup().await;

    // Position after the second comma: sub("a", "b", |)
    let response = signature_help_request(&mut ctx, "source.wdl", Position::new(13, 35))
        .await
        .expect("request should succeed");
    let help = response.expect("should have a signature help response");

    assert_eq!(help.signatures.len(), 1);
    assert_eq!(help.active_signature, Some(0));
    assert_eq!(help.active_parameter, Some(2));

    let sig_info = &help.signatures[0];
    assert_eq!(
        sig_info.label,
        "sub(input: String, pattern: String, replace: String) -> String"
    );
    assert_eq!(sig_info.parameters.as_ref().unwrap().len(), 3);
    let params = sig_info.parameters.as_ref().unwrap();
    assert_eq!(params[0].label, ParameterLabel::LabelOffsets([4, 17]));
    assert_eq!(params[1].label, ParameterLabel::LabelOffsets([19, 34]));
    assert_eq!(params[2].label, ParameterLabel::LabelOffsets([36, 51]));
}

#[tokio::test]
async fn should_provide_signature_help_for_polymorphic_function() {
    let mut ctx = setup().await;

    // Position right after opening parenthesis: size(|)
    let response = signature_help_request(&mut ctx, "source.wdl", Position::new(14, 24))
        .await
        .expect("request should succeed");
    let help = response.expect("should have a signature help response");

    assert!(help.signatures.len() > 1);
    assert_eq!(help.active_signature, Some(0));
    assert_eq!(help.active_parameter, Some(0));

    let sig_info = &help.signatures[1];
    assert_eq!(
        sig_info.label,
        "size(value: File?, <unit: String>) -> Float"
    );
    // assert!(sig_info.documentation.is_some());
    assert_eq!(sig_info.parameters.as_ref().unwrap().len(), 2);

    let param_info = &sig_info.parameters.as_ref().unwrap();
    assert_eq!(param_info[0].label, ParameterLabel::LabelOffsets([5, 17]));
    assert_eq!(param_info[1].label, ParameterLabel::LabelOffsets([20, 32]));
}

#[tokio::test]
async fn should_filter_signature_help_by_version() {
    let mut ctx = setup().await;

    let response = signature_help_request(&mut ctx, "source_v1_0.wdl", Position::new(7, 24))
        .await
        .expect("request should succeed");
    let help = response.expect("should have a signature help response");

    assert_eq!(help.signatures.len(), 2);
    assert!(
        help.signatures
            .iter()
            .all(|signature| !signature.label.contains("Directory"))
    );
    assert!(help.signatures.iter().all(|signature| {
        let Some(async_lsp::lsp_types::Documentation::MarkupContent(documentation)) =
            &signature.documentation
        else {
            return false;
        };
        documentation.value.contains("version 1.0")
            && !documentation.value.contains("files/directories")
    }));

    let response = signature_help_request(&mut ctx, "source_v1_0.wdl", Position::new(8, 36))
        .await
        .expect("request should succeed");
    assert!(response.is_none());
}

#[tokio::test]
async fn should_provide_signature_help_during_incremental_change() {
    let mut ctx = setup().await;
    let path = "source.wdl";
    let mut text = std::fs::read_to_string(ctx.doc_path(path)).expect("source should be readable");
    text.push('\n');

    ctx.notify::<DidChangeTextDocument>(DidChangeTextDocumentParams {
        text_document: VersionedTextDocumentIdentifier {
            uri: ctx.doc_uri(path),
            version: 1,
        },
        content_changes: vec![TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text,
        }],
    })
    .expect("notification should succeed");

    let response = signature_help_request(&mut ctx, path, Position::new(14, 24))
        .await
        .expect("request should succeed");
    assert!(response.is_some());
}

#[tokio::test]
async fn should_provide_signature_help_for_struct() {
    let mut ctx = setup().await;

    // Position right after opening parenthesis: Person {|}
    let response = signature_help_request(&mut ctx, "source.wdl", Position::new(15, 33))
        .await
        .expect("request should succeed");
    let help = response.expect("should have a signature help response");

    assert_eq!(help.signatures.len(), 1);
    assert_eq!(help.active_signature, Some(0));
    assert_eq!(help.active_parameter, Some(0));

    let sig_info = &help.signatures[0];
    assert_eq!(sig_info.label, "struct Person { String name, Int age }");
    assert!(sig_info.documentation.is_some());
    assert_documentation(
        sig_info.documentation.as_ref().unwrap(),
        "The docs for `Person`",
    );
    assert_eq!(sig_info.parameters.as_ref().unwrap().len(), 2);

    let param_info = &sig_info.parameters.as_ref().unwrap();
    assert_eq!(param_info[0].label, ParameterLabel::LabelOffsets([16, 27]));
    assert!(param_info[0].documentation.is_none());
    assert_eq!(param_info[1].label, ParameterLabel::LabelOffsets([29, 36]));
    assert_documentation(
        param_info[1].documentation.as_ref().unwrap(),
        "Unlike `name`, I'm documented!",
    );
}

#[tokio::test]
async fn should_provide_signature_help_while_typing_struct_literal() {
    let mut ctx = setup().await;
    let path = "source.wdl";
    let cases = [
        ("Person {", 8u32, 0u32),
        ("Person {}", 8, 0),
        ("Person { name", 13, 0),
        ("Person { name }", 13, 0),
        ("Person { name:", 14, 0),
        ("Person { name:}", 14, 0),
        ("Person { name: }", 15, 0),
        ("Person { name: \"a\",", 19, 1),
        ("Person { name: \"a\", age", 23, 1),
        ("Person { name: \"a\", age:", 24, 1),
        ("Person { name: \"a\", age: }", 25, 1),
    ];

    for (idx, (expr, col_in_expr, expected_param)) in cases.into_iter().enumerate() {
        let text = format!(
            r#"version 1.4

struct Person {{
    String name
    Int age
}}

workflow test {{
    Person p = {expr}
}}"#
        );
        ctx.notify::<DidChangeTextDocument>(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: ctx.doc_uri(path),
                version: (idx + 1) as i32,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text,
            }],
        })
        .expect("notification should succeed");

        let col = 15 + col_in_expr;
        let response = signature_help_request(&mut ctx, path, Position::new(8, col))
            .await
            .expect("request should succeed");
        let help = response
            .unwrap_or_else(|| panic!("expected signature help for `{expr}` at col {col_in_expr}"));

        assert_eq!(help.signatures.len(), 1);
        assert_eq!(
            help.signatures[0].label,
            "struct Person { String name, Int age }"
        );
        assert_eq!(help.active_parameter, Some(expected_param));
    }
}
