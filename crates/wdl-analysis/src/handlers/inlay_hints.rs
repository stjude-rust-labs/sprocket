//! Handlers for inlay hint requests.
//!
//! This module implements the LSP `textDocument/inlayHint` functionality for
//! WDL files.
//!
//! See: [LSP Specification](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocument_inlayHint)

use anyhow::Result;
use lsp_types::InlayHint;
use lsp_types::InlayHintKind;
use lsp_types::InlayHintLabel;
use lsp_types::Position;
use lsp_types::Range;
use lsp_types::TextEdit;
use rowan::TextSize;
use url::Url;
use wdl_ast::AstNode;
use wdl_ast::AstToken;
use wdl_ast::SyntaxKind;
use wdl_ast::v1::ScatterStatement;

use crate::graph::DocumentGraph;
use crate::handlers::common::ensure_analyzed;
use crate::handlers::common::position;
use crate::types::CustomType;
use crate::types::Type;

/// Checks if a position is within a given range.
fn position_in_range(pos: &Position, range: &Range) -> bool {
    (pos.line > range.start.line
        || (pos.line == range.start.line && pos.character >= range.start.character))
        && (pos.line < range.end.line
            || (pos.line == range.end.line && pos.character <= range.end.character))
}

/// Handles an inlay hint request for a document.
///
/// Returns inlay hints for the following:
///
/// - Enum definitions where the inner type was inferred rather than explicitly
///   specified.
/// - Enum choices without explicit values, showing the inferred string value.
/// - Scatter variables, showing the element type inferred from the iterable.
///
/// Only returns hints that fall within the specified range.
pub fn inlay_hints(
    graph: &DocumentGraph,
    uri: &Url,
    range: Range,
) -> Result<Option<Vec<InlayHint>>> {
    let (_, root, lines, document) = ensure_analyzed(graph, uri)?;

    let mut hints = Vec::new();

    // Find all enum definitions in the document
    for enum_entry in document.local_enums() {
        let definition = enum_entry.definition();

        // Calculate the enum name end position (where the type hint would
        // appear)
        let name_span = definition.name().span();
        let absolute_end = enum_entry.offset() + name_span.end();
        let enum_name_end_pos = position(&lines, TextSize::try_from(absolute_end)?)?;

        // Skip if the enum name end is not within the requested range
        if !position_in_range(&enum_name_end_pos, &range) {
            continue;
        }

        // Check if the enum has an explicit type parameter
        if definition.type_parameter().is_none() {
            // Get the inferred type from the enum
            let Some(enum_type) = enum_entry.ty() else {
                continue;
            };

            let CustomType::Enum(enum_type) = enum_type.as_custom().unwrap() else {
                continue;
            };

            let inner_type = enum_type.inner_value_type();

            // Create an inlay hint showing the inferred type
            if !matches!(inner_type, Type::Union) {
                hints.push(InlayHint {
                    position: Position {
                        line: enum_name_end_pos.line,
                        character: enum_name_end_pos.character,
                    },
                    label: InlayHintLabel::String(format!("[{}]", inner_type)),
                    kind: Some(InlayHintKind::TYPE),
                    text_edits: Some(vec![TextEdit {
                        range: Range {
                            start: enum_name_end_pos,
                            end: enum_name_end_pos,
                        },
                        new_text: format!("[{}]", inner_type),
                    }]),
                    tooltip: Some(lsp_types::InlayHintTooltip::String(
                        "Click to insert type parameter".to_string(),
                    )),
                    padding_left: None,
                    padding_right: None,
                    data: None,
                });
            }
        }

        // Add hints for choices without explicit values
        for choice in definition.choices() {
            // Skip choices that have an explicit value
            if choice.value().is_some() {
                continue;
            }

            let choice_name = choice.name().text().to_string();
            let choice_span = choice.name().span();
            let absolute_end = enum_entry.offset() + choice_span.end();
            let choice_end_pos = position(&lines, TextSize::try_from(absolute_end)?)?;

            // Skip if the choice position is not within the requested range
            if !position_in_range(&choice_end_pos, &range) {
                continue;
            }

            hints.push(InlayHint {
                position: Position {
                    line: choice_end_pos.line,
                    character: choice_end_pos.character,
                },
                label: InlayHintLabel::String(format!(" = \"{}\"", choice_name)),
                kind: Some(InlayHintKind::PARAMETER),
                text_edits: Some(vec![TextEdit {
                    range: Range {
                        start: choice_end_pos,
                        end: choice_end_pos,
                    },
                    new_text: format!(" = \"{}\"", choice_name),
                }]),
                tooltip: Some(lsp_types::InlayHintTooltip::String(
                    "Click to insert choice value".to_string(),
                )),
                padding_left: None,
                padding_right: None,
                data: None,
            });
        }
    }

    // Add hints for scatter variables
    for node in root.descendants() {
        if node.kind() != SyntaxKind::ScatterStatementNode {
            continue;
        }

        let Some(statement) = ScatterStatement::cast(node) else {
            continue;
        };

        let variable = statement.variable();
        let variable_end_pos = position(&lines, TextSize::try_from(variable.span().end())?)?;

        // Skip if the variable name end is not within the requested range
        if !position_in_range(&variable_end_pos, &range) {
            continue;
        }

        // The variable is written outside the braces, but analysis introduces
        // it into the scatter's own scope, so resolve it from inside that
        // scope.
        let Some(scope_span) = statement.braced_scope_span(false) else {
            continue;
        };

        let Some(scope) = document.find_scope_by_position(scope_span.start()) else {
            continue;
        };

        // `local` rather than `lookup`: the variable is inserted directly into
        // the scatter scope, and looking through parent scopes would report an
        // outer variable's type for a nested scatter that shadows its name.
        let Some(name) = scope.local(variable.text()) else {
            continue;
        };

        let ty = name.ty();
        if matches!(ty, Type::Union) {
            continue;
        }

        hints.push(InlayHint {
            position: variable_end_pos,
            label: InlayHintLabel::String(format!(": {ty}")),
            kind: Some(InlayHintKind::TYPE),
            // WDL has no syntax for annotating a scatter variable with its
            // type, so this hint is display-only.
            text_edits: None,
            tooltip: None,
            padding_left: None,
            padding_right: None,
            data: None,
        });
    }

    Ok(Some(hints))
}
