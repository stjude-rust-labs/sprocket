//! Handlers for code action requests.
//!
//! This module implements the LSP `textDocument/codeAction` functionality for
//! WDL files. It offers quick fixes that suppress a lint rule with an
//! `#@ except` directive, either on the nearest node the rule can
//! be excepted on or for the entire document.
//!
//! See: [LSP Specification](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocument_codeAction)

use std::collections::HashMap;
use std::collections::HashSet;

use anyhow::Result;
use line_index::LineIndex;
use lsp_types::CodeAction;
use lsp_types::CodeActionKind;
use lsp_types::CodeActionOrCommand;
use lsp_types::Diagnostic;
use lsp_types::NumberOrString;
use lsp_types::TextEdit;
use lsp_types::WorkspaceEdit;
use rowan::TextRange;
use rowan::TextSize;
use url::Url;
use wdl_ast::AstToken;
use wdl_grammar::SyntaxKind;
use wdl_grammar::SyntaxNode;

use crate::RuleMap;
use crate::except_directives;
use crate::graph::DocumentGraph;
use crate::handlers::common::ensure_analyzed;
use crate::handlers::common::position;
use crate::handlers::common::range_from_span;

/// Gets the code actions for the given diagnostics in a document.
///
/// Only offers actions for lint diagnostics still present in the document.
pub fn code_actions(
    graph: &DocumentGraph,
    document_uri: &Url,
    diagnostics: &[Diagnostic],
    lint_rules: &RuleMap,
) -> Result<Vec<CodeActionOrCommand>> {
    let (_, root, lines, document) = ensure_analyzed(graph, document_uri)?;
    // Client diagnostics can be stale. Match them against the current lint
    // results and use only the analyzer's spans for syntax tree lookups.
    let requested: HashMap<_, _> = diagnostics
        .iter()
        .filter_map(|d| {
            let NumberOrString::String(rule) = d.code.as_ref()? else {
                return None;
            };
            Some(((rule.as_str(), d.range), d))
        })
        .collect();

    let text = root.to_string();
    let version = root
        .children()
        .find(|n| n.kind() == SyntaxKind::VersionStatementNode);

    let mut seen = HashSet::new();
    let mut actions = Vec::new();
    for current in document.diagnostics() {
        let (Some(rule), Some(label)) = (current.rule(), current.labels().next()) else {
            continue;
        };
        let Some(exceptable_nodes) = lint_rules.get(rule) else {
            continue;
        };

        let span = label.span();
        if text.get(span.start()..span.end()).is_none() {
            continue;
        }
        let Some(&diagnostic) = requested.get(&(rule, range_from_span(span, &lines)?)) else {
            continue;
        };

        let exceptable =
            |kind: SyntaxKind| exceptable_nodes.is_none_or(|kinds| kinds.contains(&kind));

        // Use the nearest eligible node that starts a line. Text preceding
        // a placeholder belongs to the command or string, not a WDL comment.
        let element = root.covering_element(TextRange::try_from(span)?);
        let local = element.ancestors().find(|n| {
            !matches!(
                n.kind(),
                SyntaxKind::RootNode
                    | SyntaxKind::VersionStatementNode
                    | SyntaxKind::PlaceholderNode
            ) && exceptable(n.kind())
                && indentation(&text, n).is_some()
        });
        let global = version
            .as_ref()
            .filter(|_| exceptable(SyntaxKind::VersionStatementNode));

        for target in [local.as_ref(), global].into_iter().flatten() {
            if !seen.insert((rule, target.text_range())) {
                continue;
            }

            let Some(edit) = except_edit(&text, &lines, target, rule)? else {
                continue;
            };

            let scope = match target.kind() {
                SyntaxKind::VersionStatementNode => "document",
                kind => kind.describe(),
            };
            actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Suppress `{rule}` for this {scope}"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![diagnostic.clone()]),
                edit: Some(WorkspaceEdit {
                    changes: Some(HashMap::from([(document_uri.clone(), vec![edit])])),
                    document_changes: None,
                    change_annotations: None,
                }),
                ..Default::default()
            }));
        }
    }

    Ok(actions)
}

/// Gets the indentation of a node if it is the first thing on its line.
fn indentation<'a>(text: &'a str, node: &SyntaxNode) -> Option<&'a str> {
    let start = usize::from(node.text_range().start());
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let prefix = &text[line_start..start];
    prefix
        .chars()
        .all(|c| c == ' ' || c == '\t')
        .then_some(prefix)
}

/// Builds the edit that excepts `rule` for the `target` node.
///
/// The rule is appended to an existing `#@ except` directive preceding the node
/// if there is one; otherwise, a new directive is inserted above the node.
fn except_edit(
    text: &str,
    lines: &LineIndex,
    target: &SyntaxNode,
    rule: &str,
) -> Result<Option<TextEdit>> {
    let (offset, new_text) = if let Some((comment, _)) = except_directives(target).next() {
        let end =
            comment.inner().text_range().start() + TextSize::of(comment.inner().text().trim_end());
        (end, format!(", {rule}"))
    } else {
        let Some(indent) = indentation(text, target) else {
            return Ok(None);
        };

        (
            target.text_range().start(),
            format!("#@ except: {rule}\n{indent}"),
        )
    };

    let position = position(lines, offset)?;
    Ok(Some(TextEdit {
        range: lsp_types::Range::new(position, position),
        new_text,
    }))
}
