//! Tests for inlay hint support in the LSP.

use async_lsp::lsp_types::InlayHint;
use async_lsp::lsp_types::InlayHintKind;
use async_lsp::lsp_types::InlayHintLabel;
use async_lsp::lsp_types::InlayHintParams;
use async_lsp::lsp_types::Position;
use async_lsp::lsp_types::Range;
use async_lsp::lsp_types::TextDocumentIdentifier;
use async_lsp::lsp_types::request::InlayHintRequest;

use crate::common::TestContext;
use crate::common::TestContextBuilder;

/// A range covering the whole fixture.
const WHOLE_DOCUMENT: Range = Range {
    start: Position {
        line: 0,
        character: 0,
    },
    end: Position {
        line: 1000,
        character: 0,
    },
};

async fn inlay_hint_request(
    ctx: &mut TestContext,
    path: &str,
    range: Range,
) -> async_lsp::Result<Option<Vec<InlayHint>>> {
    ctx.request::<InlayHintRequest>(InlayHintParams {
        text_document: TextDocumentIdentifier {
            uri: ctx.doc_uri(path),
        },
        range,
        work_done_progress_params: Default::default(),
    })
    .await
}

/// Reduces hints to `(line, character, label)` for comparison.
fn positions(hints: &[InlayHint]) -> Vec<(u32, u32, &str)> {
    hints
        .iter()
        .map(|hint| {
            let InlayHintLabel::String(label) = &hint.label else {
                panic!("expected a string label");
            };
            (hint.position.line, hint.position.character, label.as_str())
        })
        .collect()
}

#[tokio::test]
async fn should_hint_scatter_variable_types() {
    let mut ctx = TestContextBuilder::new("inlay_hints").build();
    ctx.initialize().await;

    let hints = inlay_hint_request(&mut ctx, "source.wdl", WHOLE_DOCUMENT)
        .await
        .expect("request should succeed")
        .expect("should return hints");

    assert_eq!(
        positions(&hints),
        [
            (8, 19, ": Int"),
            (12, 21, ": String"),
            // `Array[Array[Int]]` unwraps exactly one level.
            (16, 16, ": Array[Int]"),
            (17, 21, ": Int"),
            // The type comes from an `input` declaration rather than a literal.
            (22, 17, ": File"),
            // The inner scatter shadows the outer variable's name; resolving in
            // the wrong scope would report `: Int` for it.
            (26, 21, ": Int"),
            (27, 25, ": String"),
        ]
    );

    // WDL cannot annotate a scatter variable with its type, so the hints are
    // display-only.
    for hint in &hints {
        assert_eq!(hint.kind, Some(InlayHintKind::TYPE));
        assert_eq!(hint.text_edits, None);
        assert!(hint.tooltip.is_none());
    }
}

#[tokio::test]
async fn should_only_hint_within_the_requested_range() {
    let mut ctx = TestContextBuilder::new("inlay_hints").build();
    ctx.initialize().await;

    let hints = inlay_hint_request(
        &mut ctx,
        "source.wdl",
        Range::new(Position::new(16, 0), Position::new(17, 0)),
    )
    .await
    .expect("request should succeed")
    .expect("should return hints");

    assert_eq!(positions(&hints), [(16, 16, ": Array[Int]")]);
}

#[tokio::test]
async fn should_not_hint_when_the_iterable_is_not_an_array() {
    let mut ctx = TestContextBuilder::new("inlay_hints").build();
    ctx.initialize().await;

    let hints = inlay_hint_request(&mut ctx, "not_an_array.wdl", WHOLE_DOCUMENT)
        .await
        .expect("request should succeed")
        .expect("should return hints");

    assert_eq!(positions(&hints), []);
}
