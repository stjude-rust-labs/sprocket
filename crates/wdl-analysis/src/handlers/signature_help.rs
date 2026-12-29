//! Handlers for signature help requests.
//!
//! This module implements the LSP `textDocument/signatureHelp` functionality
//! for WDL files. It provides context-aware signature help for standard library
//! functions.
//!
//! See: [LSP Specification](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocument_signatureHelp)

use std::fmt::Write;

use anyhow::Result;
use anyhow::anyhow;
use lsp_types::Documentation;
use lsp_types::MarkupContent;
use lsp_types::MarkupKind;
use lsp_types::ParameterInformation;
use lsp_types::ParameterLabel;
use lsp_types::SignatureHelp;
use lsp_types::SignatureInformation;
use rowan::TextSize;
use url::Url;
use wdl_ast::AstNode;
use wdl_ast::AstToken;
use wdl_ast::SyntaxKind;
use wdl_ast::TreeToken;
use wdl_ast::v1::CallExpr;
use wdl_ast::v1::CloseParen;
use wdl_ast::v1::LiteralStruct;
use wdl_ast::v1::OpenParen;
use wdl_grammar::SupportedVersion;
use wdl_grammar::SyntaxNode;

use crate::Document;
use crate::SourcePosition;
use crate::SourcePositionEncoding;
use crate::graph::DocumentGraph;
use crate::handlers::common::ensure_analyzed;
use crate::handlers::common::position_to_offset;
use crate::handlers::common::struct_documentation;
use crate::handlers::common::struct_member_summary;
use crate::handlers::type_definition::resolve_defining_struct;
use crate::stdlib::Function;
use crate::stdlib::STDLIB;
use crate::stdlib::TypeParameters;

/// Handles a signature help request.
pub fn signature_help(
    graph: &DocumentGraph,
    uri: &Url,
    position: SourcePosition,
    encoding: SourcePositionEncoding,
) -> Result<Option<SignatureHelp>> {
    let (_, root, lines, document) = ensure_analyzed(graph, uri)?;
    let Some(version) = document.version() else {
        return Ok(None);
    };

    let offset = position_to_offset(&lines, position, encoding)?;
    let Some(token) = root.token_at_offset(offset).left_biased() else {
        return Ok(None);
    };

    if let Some(call_expr) = token.parent_ancestors().find_map(CallExpr::cast) {
        return call_expr_signature_help(call_expr, offset, version);
    };

    if let Some(struct_literal) = token.parent_ancestors().find_map(LiteralStruct::cast) {
        return struct_literal_signature_help(document, struct_literal, offset);
    }

    Ok(None)
}

/// Handles signature help for stdlib function calls.
fn call_expr_signature_help(
    call_expr: CallExpr,
    offset: TextSize,
    version: SupportedVersion,
) -> Result<Option<SignatureHelp>> {
    let Some(open_paren) = call_expr.token::<OpenParen>() else {
        return Ok(None);
    };

    let offset_usize = u32::from(offset) as usize;
    if offset_usize < open_paren.span().end() {
        return Ok(None);
    }

    if let Some(close_paren) = call_expr.token::<CloseParen>()
        && offset_usize > close_paren.span().start()
    {
        return Ok(None);
    }

    let Some(func) = STDLIB.function(call_expr.target().text()) else {
        return Ok(None);
    };

    let active_parameter = find_active_parameter(&call_expr, offset)?;

    let (signatures, definition) = match func {
        Function::Monomorphic(m) if m.minimum_version() <= version => {
            (vec![m.signature()], m.signature().definition())
        }
        Function::Monomorphic(_) => return Ok(None),
        Function::Polymorphic(p) => (
            p.signatures()
                .iter()
                .filter(|s| s.minimum_version() <= version)
                .collect(),
            p.definition(version),
        ),
    };

    let sig_info: Vec<_> = signatures
        .into_iter()
        .map(|s| {
            let params = TypeParameters::new(s.type_parameters());
            let label = format!("{}{}", call_expr.target().text(), s.display(&params));

            let mut curr_offset = call_expr.target().text().len() + 1; // NOTE: `func` + `(`
            let required = s.required();
            let parameters = s
                .parameters()
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    if i > 0 {
                        curr_offset += 2; // for `, `
                    }

                    if i >= required {
                        curr_offset += 1; // for `<`
                    }

                    let param_label = format!("{}: {}", p.name(), p.ty().display(&params));
                    let start = curr_offset as u32;
                    let end = start + param_label.len() as u32;

                    curr_offset += param_label.len();

                    if i >= required {
                        curr_offset += 1; // for `>`
                    }
                    ParameterInformation {
                        label: ParameterLabel::LabelOffsets([start, end]),
                        documentation: Some(Documentation::MarkupContent(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value: p.description().to_string(),
                        })),
                    }
                })
                .collect();

            SignatureInformation {
                label,
                documentation: definition.map(|def| {
                    Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: def.to_string(),
                    })
                }),
                parameters: Some(parameters),
                active_parameter: Some(active_parameter),
            }
        })
        .collect();

    if sig_info.is_empty() {
        return Ok(None);
    };

    Ok(Some(SignatureHelp {
        signatures: sig_info,
        active_signature: Some(0),
        active_parameter: Some(active_parameter),
    }))
}

/// Handles signature help for struct literals.
fn struct_literal_signature_help(
    document: &Document,
    struct_literal: LiteralStruct,
    offset: TextSize,
) -> Result<Option<SignatureHelp>> {
    let local_name = struct_literal.name();
    let Some((defining_doc, defining_struct)) =
        resolve_defining_struct(document, local_name.text())
    else {
        return Ok(None);
    };

    let Some(struct_def) = defining_doc.root().ast().as_v1().and_then(|ast| {
        ast.structs()
            .find(|s| s.name().text() == defining_struct.name())
    }) else {
        return Ok(None);
    };

    let active_parameter = find_active_parameter(&struct_literal, offset)?;

    let mut label = format!("struct {} {{ ", local_name.text());
    let mut offset = label.len();

    let mut parameters = Vec::new();
    for (idx, member) in struct_def.members().enumerate() {
        if idx > 0 {
            label.push_str(", ");
            offset = label.len();
        }

        let start = offset as u32;
        write!(&mut label, "{} {}", member.ty(), member.name().text())?;
        let end = label.len() as u32;

        parameters.push(ParameterInformation {
            label: ParameterLabel::LabelOffsets([start, end]),
            documentation: struct_member_summary(&struct_def, &member).map(|value| {
                Documentation::MarkupContent(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                })
            }),
        });

        offset = label.len();
    }

    label.push_str(" }");

    Ok(Some(SignatureHelp {
        signatures: vec![SignatureInformation {
            label,
            documentation: struct_documentation(&struct_def).map(|value| {
                Documentation::MarkupContent(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                })
            }),
            parameters: Some(parameters),
            active_parameter: Some(active_parameter),
        }],
        active_signature: Some(0),
        active_parameter: Some(active_parameter),
    }))
}

/// Attempt to find the active parameter within the expression.
fn find_active_parameter<T: AstNode<SyntaxNode>>(expr: &T, offset: TextSize) -> Result<u32> {
    expr.inner()
        .children_with_tokens()
        .filter(|t| t.kind() == SyntaxKind::Comma)
        .take_while(|t| {
            let span = match t.as_token() {
                Some(t) => t.span(),
                None => return false,
            };
            span.start() < offset.into()
        })
        .count()
        .try_into()
        .map_err(|_| anyhow!("exceeded max number of parameters for signature help."))
}
