//! Handlers for `goto definition` requests.
//!
//! This module implements the LSP "textDocument/definition" functionality for
//! WDL files. It handles various types of symbol resolution including:
//!
//! - Local variables and declarations within scopes
//! - Type references to struct definitions
//! - Call targets (tasks and workflows)
//! - Import namespace identifiers
//! - Access expressions for struct members and call outputs
//! - Global symbols (structs, tasks, workflows) across documents
//!
//! See: [LSP Specification](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocument_definition)

use std::sync::Arc;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use line_index::LineIndex;
use lsp_types::Location;
use url::Url;
use wdl_ast::AstNode;
use wdl_ast::AstToken;
use wdl_ast::Span;
use wdl_ast::SyntaxKind;
use wdl_ast::SyntaxNode;
use wdl_ast::SyntaxToken;
use wdl_ast::TreeNode;
use wdl_ast::TreeToken;
use wdl_ast::v1;

use crate::SourcePosition;
use crate::SourcePositionEncoding;
use crate::document::Callable;
use crate::document::Document;
use crate::document::EnumRef;
use crate::document::StructRef;
use crate::graph::DocumentGraph;
use crate::handlers::TypeEvalContext;
use crate::handlers::common::ensure_analyzed;
use crate::handlers::common::find_identifier_token_at_offset;
use crate::handlers::common::get_imported_doc_context;
use crate::handlers::common::location_from_span;
use crate::handlers::common::position_to_offset;
use crate::handlers::type_definition::resolve_defining_enum;
use crate::handlers::type_definition::resolve_defining_struct;
use crate::handlers::type_definition::resolve_type_location;
use crate::types::CustomType;
use crate::types::Type;
use crate::types::v1::ExprTypeEvaluator;

/// Finds the definition location for an identifier at the given position.
///
/// Searches the document and its imports for the definition of the
/// identifier at the specified position, returning the location if
/// found.
///
/// * If a definition is found for the identifier then a [`Location`] containing
///   the URI and range is returned wrapped in [`Some`].
///
/// * Else, [`None`] is returned.
pub fn goto_definition(
    graph: &DocumentGraph,
    document_uri: &Url,
    position: SourcePosition,
    encoding: SourcePositionEncoding,
) -> Result<Option<Location>> {
    let (_, root, lines, document) = ensure_analyzed(graph, document_uri)?;

    let offset = position_to_offset(&lines, position, encoding)?;
    let Some(token) = find_identifier_token_at_offset(&root, offset) else {
        return Ok(None);
    };

    let ident_text = token.text();
    let parent_node = token.parent().expect("identifier has not parent");

    // Context based resolution
    match resolve_by_context(&parent_node, &token, document, &lines, graph)? {
        Some(Resolution::Resolved(location)) => return Ok(Some(location)),
        None => return Ok(None),
        Some(Resolution::Undetermined) => {}
    }

    // Scope based resolution
    if let Some(scope_ref) = document.find_scope_by_position(token.span().start())
        && let Some(name_def) = scope_ref.lookup(ident_text)
    {
        if let Type::Call(_) = name_def.ty() {
            let def_offset = name_def.span().start().try_into()?;
            let def_token = root
                .token_at_offset(def_offset)
                .find(|t| t.span() == name_def.span() && t.kind() == SyntaxKind::Ident);

            if let Some(def_token) = def_token
                && let Some(call_stmt) = def_token
                    .parent_ancestors()
                    .find_map(v1::CallStatement::cast)
                && call_stmt.alias().is_none()
            {
                // NOTE: implicit alias found, resolving call target instead of
                // the alias
                let target = call_stmt.target();
                let callee_name = target.names().last().expect("call target must have a name");
                return resolve_call_target(
                    target.inner(),
                    callee_name.inner(),
                    document,
                    &lines,
                    graph,
                );
            }
        }

        return Ok(Some(location_from_span(
            document_uri,
            name_def.span(),
            &lines,
        )?));
    }

    // Global resolution
    resolve_global_identifier(document, ident_text, document_uri, &lines, graph)
}

/// Result of attempting to resolve an identifier by its parent context.
enum Resolution {
    /// A location was determined.
    Resolved(Location),
    /// The node refers to a symbol indirectly, and will fallback to
    /// scope/global lookup.
    Undetermined,
}

/// Resolves identifier definition based on their parent node's syntax kind.
fn resolve_by_context(
    parent_node: &SyntaxNode,
    token: &SyntaxToken,
    analysis_doc: &Document,
    lines: &Arc<LineIndex>,
    graph: &DocumentGraph,
) -> Result<Option<Resolution>> {
    match parent_node.kind() {
        SyntaxKind::TypeRefNode | SyntaxKind::LiteralStructNode => {
            resolve_type_location(analysis_doc, token.text(), lines, graph, false)
                .map(|res| res.map(Resolution::Resolved))
        }

        SyntaxKind::CallTargetNode => {
            resolve_call_target(parent_node, token, analysis_doc, lines, graph)
                .map(|res| res.map(Resolution::Resolved))
        }

        SyntaxKind::ImportStatementNode => {
            resolve_import_namespace(parent_node, token, &analysis_doc.uri(), lines)
                .map(|res| res.map(Resolution::Resolved))
        }

        SyntaxKind::ImportAliasNode => {
            resolve_import_alias_target(parent_node, token, &analysis_doc.uri(), lines)
                .map(|res| Some(res.map_or(Resolution::Undetermined, Resolution::Resolved)))
        }

        SyntaxKind::ImportMemberNode => {
            resolve_import_member(parent_node, token, analysis_doc, lines, graph)
                .map(|res| res.map(Resolution::Resolved))
        }

        SyntaxKind::AccessExprNode => {
            resolve_access_expression(parent_node, token, analysis_doc, lines, graph)
                .map(|res| res.map(Resolution::Resolved))
        }

        SyntaxKind::UnboundDeclNode => resolve_decl_definition::<v1::UnboundDecl>(
            parent_node,
            token,
            &analysis_doc.uri(),
            lines,
        )
        .map(|res| res.map(Resolution::Resolved)),

        SyntaxKind::BoundDeclNode => {
            resolve_decl_definition::<v1::BoundDecl>(parent_node, token, &analysis_doc.uri(), lines)
                .map(|res| res.map(Resolution::Resolved))
        }

        SyntaxKind::EnumChoiceNode => {
            resolve_enum_choice_definition(parent_node, token, &analysis_doc.uri(), lines)
                .map(|res| res.map(Resolution::Resolved))
        }

        SyntaxKind::LiteralStructItemNode => {
            resolve_struct_literal_item(parent_node, token, analysis_doc, lines, graph)
                .map(|res| res.map(Resolution::Resolved))
        }

        SyntaxKind::CallInputItemNode => {
            resolve_call_input_item(parent_node, token, analysis_doc, graph)
        }

        SyntaxKind::MetadataObjectItemNode => {
            let item = v1::MetadataObjectItem::cast(parent_node.clone()).expect("should cast");
            if item.name().span() != token.span() {
                return Ok(None);
            }

            let Some(param_meta) = parent_node
                .parent()
                .and_then(v1::ParameterMetadataSection::cast)
            else {
                return Ok(None);
            };

            let Some(grandparent) = param_meta.inner().parent() else {
                return Ok(None);
            };

            // Check if this `parameter_meta` belongs to a struct
            if let Some(struct_def) = v1::StructDefinition::cast(grandparent.clone()) {
                if let Some(member) = struct_def
                    .members()
                    .find(|m| m.name().text() == token.text())
                {
                    return Ok(Some(Resolution::Resolved(location_from_span(
                        &analysis_doc.uri(),
                        member.name().span(),
                        lines,
                    )?)));
                }

                return Ok(None);
            }

            // Otherwise, we're in a task/workflow
            if let Some(inputs) = v1::TaskDefinition::cast(grandparent.clone())
                .as_ref()
                .and_then(v1::TaskDefinition::input)
                .or_else(|| {
                    v1::WorkflowDefinition::cast(grandparent)
                        .as_ref()
                        .and_then(v1::WorkflowDefinition::input)
                })
            {
                let Some(decl) = inputs
                    .declarations()
                    .find(|d| d.name().text() == token.text())
                else {
                    // Some invalid `parameter_meta` entry, not significant for
                    // lookup
                    return Ok(None);
                };

                return Ok(Some(Resolution::Resolved(location_from_span(
                    &analysis_doc.uri(),
                    decl.name().span(),
                    lines,
                )?)));
            }

            Ok(None)
        }

        // Any identifiers in these node types should be ignored
        SyntaxKind::RequirementsItemNode
        | SyntaxKind::RuntimeItemNode
        | SyntaxKind::TaskHintsItemNode
        | SyntaxKind::WorkflowHintsItemNode
        | SyntaxKind::WorkflowHintsObjectItemNode
        | SyntaxKind::LiteralHintsItemNode
        | SyntaxKind::LiteralObjectItemNode
        | SyntaxKind::CallExprNode
        | SyntaxKind::PlaceholderSepOptionNode
        | SyntaxKind::PlaceholderDefaultOptionNode => Ok(None),

        // Need to try again with scope/global search.
        SyntaxKind::NameRefExprNode => Ok(Some(Resolution::Undetermined)),
        _ => Ok(Some(Resolution::Undetermined)),
    }
}

/// Resolves call targets to their definition locations.
///
/// Handles both local and namespaced function calls, resolving them to task
/// and workflow definition in the current document or imported
/// namespaces.
fn resolve_call_target(
    parent_node: &SyntaxNode,
    token: &SyntaxToken,
    analysis_doc: &Document,
    lines: &Arc<LineIndex>,
    graph: &DocumentGraph,
) -> Result<Option<Location>> {
    let target = wdl_ast::v1::CallTarget::cast(parent_node.clone()).unwrap();
    let target_names: Vec<_> = target.names().collect();
    let is_callee_name_clicked = target_names
        .last()
        .is_some_and(|n| n.span() == token.span());

    if !is_callee_name_clicked {
        if let Some(ns_info) = analysis_doc.namespace(token.text()) {
            return Ok(Some(location_from_span(
                &analysis_doc.uri(),
                ns_info.span(),
                lines,
            )?));
        }

        return Ok(None);
    }

    if target_names.len() > 2 {
        // More than 2 names (e.g. foo.bar.baz) - invalid expression.
        return Ok(None);
    }

    let callee_name_str = token.text();

    let (target_doc, target_lines) = if target_names.len() == 2 {
        // NOTE: Namespaced (foo.bar)
        let namespaced_name_str = target_names.first().unwrap().text();
        let Some(ns) = analysis_doc.namespace(namespaced_name_str) else {
            return Ok(None);
        };

        let Some(node) = graph.get_index(&ns.source()).map(|index| graph.get(index)) else {
            return Ok(None);
        };

        let Some(imported_doc) = node.document() else {
            return Ok(None);
        };
        let Some(imported_lines) = node.parse_state().lines() else {
            return Ok(None);
        };

        (imported_doc, imported_lines)
    } else {
        // NOTE: Local or unqualified imported calls
        (analysis_doc, lines)
    };

    let Some(callable) = target_doc.callable_by_name(callee_name_str) else {
        return Ok(None);
    };

    if !callable.is_imported() || callable.name() != callable.source_name() {
        // Either locally defined or aliased
        return Ok(Some(location_from_span(
            &target_doc.uri(),
            callable.name_span(),
            target_lines,
        )?));
    }

    // Re-exported definition, need to find the actual source...
    let Some(source_doc) = callable.source_document() else {
        return Ok(None);
    };

    let Some(source_callable) = source_doc.local_callable_by_name(callable.source_name()) else {
        return Ok(None);
    };

    let source_uri = source_doc.uri();
    let Some(ctx) = get_imported_doc_context(&source_uri, graph) else {
        return Ok(None);
    };

    Ok(Some(location_from_span(
        ctx.uri,
        source_callable.name_span(),
        ctx.lines,
    )?))
}

/// Resolves import namespace identifier to their definition locations.
fn resolve_import_namespace(
    parent_node: &SyntaxNode,
    token: &SyntaxToken,
    document_uri: &Url,
    lines: &Arc<LineIndex>,
) -> Result<Option<Location>> {
    let stmt = v1::ImportStatement::cast(parent_node.clone());

    if let Some(stmt) = stmt
        && stmt
            .explicit_namespace()
            .is_some_and(|ns_ident| ns_ident.text() == token.text())
    {
        return Ok(Some(location_from_span(document_uri, token.span(), lines)?));
    }

    Ok(None)
}

/// Resolves the target name of an import alias (e.g. `Human` in
/// `alias Person as Human`) to itself.
///
/// The source name of the alias is resolved through global resolution.
fn resolve_import_alias_target(
    parent_node: &SyntaxNode,
    token: &SyntaxToken,
    document_uri: &Url,
    lines: &Arc<LineIndex>,
) -> Result<Option<Location>> {
    if let Some(alias) = wdl_ast::v1::ImportAlias::cast(parent_node.clone())
        && alias.names().1.span() == token.span()
    {
        return Ok(Some(location_from_span(document_uri, token.span(), lines)?));
    }

    Ok(None)
}

/// Resolves an import member identifier (e.g. `say_hello` or `alias` in
/// `import { say_hello as alias } from "foo.wdl"`).
///
/// In that example case, `say_hello` would resolve to the definition in
/// `foo.wdl`, while `alias` would resolve to itself in the current document.
fn resolve_import_member(
    parent_node: &SyntaxNode,
    token: &SyntaxToken,
    analysis_doc: &Document,
    lines: &Arc<LineIndex>,
    graph: &DocumentGraph,
) -> Result<Option<Location>> {
    let member = v1::ImportMember::cast(parent_node.clone()).expect("should cast");

    if member
        .alias()
        .is_some_and(|alias| alias.span() == token.span())
    {
        return Ok(Some(location_from_span(
            &analysis_doc.uri(),
            token.span(),
            lines,
        )?));
    }

    if member.name().span() != token.span() {
        return Ok(None);
    }

    let local_name = member.alias().unwrap_or_else(|| member.name());
    find_global_definition_in_doc(
        analysis_doc,
        local_name.text(),
        &analysis_doc.uri(),
        lines,
        graph,
        true,
    )
}

/// Searches for global definitions (structs, enums, tasks, workflows) in the
/// current document and all imported namespaces.
fn resolve_global_identifier(
    analysis_doc: &Document,
    ident_text: &str,
    document_uri: &Url,
    lines: &Arc<LineIndex>,
    graph: &DocumentGraph,
) -> Result<Option<Location>> {
    if let Some(location) =
        find_global_definition_in_doc(analysis_doc, ident_text, document_uri, lines, graph, false)?
    {
        return Ok(Some(location));
    }

    for ns in analysis_doc.namespaces() {
        // SAFETY: we know `get_index` will return `Some` as `ns.source` comes
        // from `analysis_doc.namespaces` which only contains namespaces
        // for documents that are guaranteed to be present in the graph.
        let node = graph.get(graph.get_index(&ns.source()).unwrap());
        let Some(imported_doc) = node.document() else {
            continue;
        };

        // SAFETY: we know `lines` will return Some as we only reach here when
        // `node.document` is fully parsed.
        let imported_lines = node.parse_state().lines().unwrap();

        if let Some(location) = find_global_definition_in_doc(
            imported_doc,
            ident_text,
            ns.source().as_ref(),
            imported_lines,
            graph,
            false,
        )? {
            return Ok(Some(location));
        }
    }

    Ok(None)
}

/// Resolves access expressions to their member definition locations.
///
/// Evaluates the target expression's type and resolves member access to the
/// appropriate definition location.
///
/// # Supports
///
/// - Struct member access (`person.name`)
/// - Enum member access (`Person.name`)
/// - Call output access (`call_result.output`)
/// - Arrays (persons[0].name)
/// - Chained Access Expressions (documents.persons[0].address.street)
fn resolve_access_expression(
    parent_node: &SyntaxNode,
    token: &SyntaxToken,
    analysis_doc: &Document,
    lines: &Arc<LineIndex>,
    graph: &DocumentGraph,
) -> Result<Option<Location>> {
    // SAFETY: we already checked `parent_node.kind()` is
    // `SyntaxKind::AccessExprNode` in the `resolve_by_context` before
    // calling this function.
    let access_expr = wdl_ast::v1::AccessExpr::cast(parent_node.clone()).unwrap();
    let (target_expr, access_ident) = access_expr.operands();

    if access_ident.span() != token.span() {
        return Ok(None);
    }

    let scope = analysis_doc
        .find_scope_by_position(parent_node.span().start())
        .context("could not find scope for access expression")?;

    // Check if target is a namespace reference
    if let v1::Expr::NameRef(name_ref) = &target_expr {
        let name = name_ref.name();
        let name = name.text();
        if let Some(ns) = analysis_doc.namespace(name) {
            let member_name = access_ident.text();
            if analysis_doc
                .enums()
                .any(|e| e.source() == Some(ns.source()) && e.name() == member_name)
            {
                let imported_node = graph.get(graph.get_index(&ns.source()).unwrap());
                let imported_lines = imported_node.parse_state().lines().unwrap();
                let imported_doc = imported_node.document().unwrap();

                if let Some(original_enum) = imported_doc.enum_by_name(member_name) {
                    return Ok(Some(location_from_span(
                        &ns.source(),
                        original_enum.name_span(),
                        imported_lines,
                    )?));
                }
            }
        }
    }

    let mut ctx = TypeEvalContext {
        scope,
        document: analysis_doc,
    };

    let mut evaluator = ExprTypeEvaluator::new(&mut ctx);
    let target_type = evaluator
        .evaluate_expr(&target_expr)
        .unwrap_or(crate::types::Type::Union);

    if let Some(struct_ty) = target_type.as_struct() {
        let original_struct_name = struct_ty.name().as_str();

        // Check for struct definition in imported namespaces.
        for ns in analysis_doc.namespaces() {
            // SAFETY: `ns.source` comes from a `analysis_doc.namespaces` which
            // only contains namespaces for documents that are guaranteed to be
            // present in the graph.
            let node = graph.get(graph.get_index(&ns.source()).unwrap());

            let Some(imported_doc) = node.document() else {
                continue;
            };

            let Some(original_struct) = imported_doc.local_struct_by_name(original_struct_name)
            else {
                // Only process structs defined in this namespace, not ones it
                // re-imported from elsewhere.
                continue;
            };

            // SAFETY: we know `lines` will return Some as we only reach here
            // when `node.document` is fully parsed and in
            // `ParsedState::Parse` state.
            let imported_lines = node.parse_state().lines().unwrap();

            let struct_node =
                v1::StructDefinition::cast(SyntaxNode::new_root(original_struct.node().clone()))
                    .expect("should cast to struct definition");

            if let Some(member) = struct_node
                .members()
                .find(|m| m.name().text() == access_ident.text())
            {
                let member_span = member.name().span();
                let span = Span::new(
                    member_span.start() + original_struct.offset(),
                    member_span.len(),
                );
                return Ok(Some(location_from_span(
                    &ns.source(),
                    span,
                    imported_lines,
                )?));
            }
        }

        // Check for struct definition in local document.
        // An aliased import is in scope under its local name rather than the
        // name of the struct type, and a local struct may shadow that name, so
        // match on the resolved type before falling back to the name.
        let struct_def = analysis_doc
            .structs()
            .find(|s| {
                s.ty()
                    .and_then(|t| t.as_struct())
                    .is_some_and(|t| t.ptr_eq(struct_ty))
            })
            .or_else(|| {
                analysis_doc
                    .structs()
                    .find(|s| s.ty().and_then(|t| t.as_struct()) == Some(struct_ty))
            })
            .or_else(|| analysis_doc.struct_by_name(struct_ty.name()))
            .ok_or_else(|| {
                anyhow!(
                    "definition not found for struct `{name}`",
                    name = struct_ty.name()
                )
            })?;

        let (uri, def_lines) = match struct_def {
            // The struct was imported, so its definition lives in the source
            // document the import resolved to.
            StructRef::Imported(s) => {
                let source = resolve_defining_struct(s.document(), s.name())
                    .map(|(doc, _)| doc.uri())
                    .unwrap_or_else(|| s.source());

                // SAFETY: `source` is the URI the import resolved to, which is
                // guaranteed to be present in the graph.
                let imported_node = graph.get(graph.get_index(&source).unwrap());

                // SAFETY: we successfully resolved the node above; it is in
                // `ParseState::Parsed`, which always has a valid lines field.
                let lines = imported_node.parse_state().lines().unwrap();
                (source, lines)
            }
            StructRef::Local(_) => (analysis_doc.uri(), lines),
        };

        let struct_node = struct_def.definition();

        let Some(member) = struct_node
            .members()
            .find(|m| m.name().text() == access_ident.text())
        else {
            return Ok(None);
        };

        let member_span = member.name().span();
        let span = Span::new(member_span.start() + struct_def.offset(), member_span.len());
        // Returns found struct member definition location.
        return Ok(Some(location_from_span(&uri, span, def_lines)?));
    }

    if let Type::TypeNameRef(ty) = target_type {
        let enum_ty = match ty.ty() {
            CustomType::Struct(_) => {
                // `Struct.member` is not currently valid in WDL.
                return Ok(None);
            }
            CustomType::Enum(ty) => ty,
        };

        let original_enum_name = enum_ty.name();

        // Check for enum definition in imported namespaces.
        for ns in analysis_doc.namespaces() {
            // SAFETY: `ns.source` comes from a `analysis_doc.namespaces` which
            // only contains namespaces for documents that are guaranteed to be
            // present in the graph.
            let node = graph.get(graph.get_index(&ns.source()).unwrap());

            let Some(imported_doc) = node.document() else {
                continue;
            };

            let Some(original_enum) = imported_doc.local_enum_by_name(original_enum_name) else {
                // Only process enums defined in this namespace, not ones it
                // re-imported from elsewhere.
                continue;
            };

            // SAFETY: we know `lines` will return `Some` as we only reach here
            // when `node.document` is fully parsed and in `ParsedState::Parse`
            // state.
            let imported_lines = node.parse_state().lines().unwrap();

            let enum_node =
                v1::EnumDefinition::cast(SyntaxNode::new_root(original_enum.node().clone()))
                    .expect("should cast to enum definition");

            if let Some(choice) = enum_node
                .choices()
                .find(|v| v.name().text() == access_ident.text())
            {
                let choice_span = choice.name().span();
                let span = Span::new(
                    choice_span.start() + original_enum.offset(),
                    choice_span.len(),
                );
                return Ok(Some(location_from_span(
                    &ns.source(),
                    span,
                    imported_lines,
                )?));
            }
        }

        // Check for enum definition in local document.
        // The type name reference holds the local (possibly aliased) name.
        let enum_def = analysis_doc
            .enum_by_name(ty.name())
            .or_else(|| analysis_doc.enum_by_name(enum_ty.name()))
            .ok_or_else(|| {
                anyhow!(
                    "definition not found for enum `{name}`",
                    name = enum_ty.name()
                )
            })?;

        let (uri, def_lines) = match enum_def {
            // The enum was imported, so its definition lives in the source
            // document the import resolved to.
            EnumRef::Imported(e) => {
                let source = resolve_defining_enum(e.document(), e.name())
                    .map(|(doc, _)| doc.uri())
                    .unwrap_or_else(|| e.source());

                // SAFETY: `source` is the URI the import resolved to, which is
                // guaranteed to be present in the graph.
                let imported_node = graph.get(graph.get_index(&source).unwrap());

                // SAFETY: we successfully resolved the node above; it is in
                // `ParseState::Parsed`, which always has a valid lines field.
                let lines = imported_node.parse_state().lines().unwrap();
                (source, lines)
            }
            EnumRef::Local(_) => (analysis_doc.uri(), lines),
        };

        let enum_node = enum_def.definition();

        let Some(choice) = enum_node
            .choices()
            .find(|v| v.name().text() == access_ident.text())
        else {
            return Ok(None);
        };

        let choice_span = choice.name().span();
        let span = Span::new(choice_span.start() + enum_def.offset(), choice_span.len());
        // Returns found enum choice definition location.
        return Ok(Some(location_from_span(&uri, span, def_lines)?));
    }

    if let Some(call_ty) = target_type.as_call() {
        let Some(output) = call_ty.outputs().get(access_ident.text()) else {
            // Call output not found for the requested member.
            return Ok(None);
        };

        let target_doc = match call_ty.namespace() {
            Some(ns_name) => {
                // SAFETY: `namespace` returns `Some` only when the call target
                // was imported from a namespace that exists in the document.
                let ns = analysis_doc.namespace(ns_name).unwrap();

                // SAFETY: `ns.source` comes from a valid namespace entry which
                // guarantees the document is present in the graph.
                let imported_node = graph.get(graph.get_index(&ns.source()).unwrap());
                let Some(imported_doc) = imported_node.document() else {
                    return Ok(None);
                };

                imported_doc
            }
            None => analysis_doc,
        };

        let Some((_, doc, callee_lines)) =
            callable_source_doc_and_lines(graph, target_doc, call_ty.name())
        else {
            return Ok(None);
        };

        // Returns found call output definition location.
        return Ok(Some(location_from_span(
            &doc.uri(),
            output.name_span(),
            &callee_lines,
        )?));
    }

    if let Some(enum_ty) = target_type.as_enum() {
        // Check for enum definition in local document.
        // An aliased import is in scope under its local name rather than the
        // name of the enum type, and a local enum may shadow that name, so
        // match on the resolved type before falling back to the name.
        let enum_def = analysis_doc
            .enums()
            .find(|e| {
                e.ty()
                    .and_then(|t| t.as_enum())
                    .is_some_and(|t| t.ptr_eq(enum_ty))
            })
            .or_else(|| {
                analysis_doc
                    .enums()
                    .find(|e| e.ty().and_then(|t| t.as_enum()) == Some(enum_ty))
            })
            .or_else(|| analysis_doc.enum_by_name(enum_ty.name()))
            .ok_or_else(|| {
                anyhow!(
                    "definition not found for enum `{name}`",
                    name = enum_ty.name()
                )
            })?;

        let (uri, def_lines) = match enum_def {
            // The enum was imported, so its definition lives in the source
            // document the import resolved to.
            EnumRef::Imported(e) => {
                let source = resolve_defining_enum(e.document(), e.name())
                    .map(|(doc, _)| doc.uri())
                    .unwrap_or_else(|| e.source());

                // SAFETY: `source` is the URI the import resolved to, which is
                // guaranteed to be present in the graph.
                let imported_node = graph.get(graph.get_index(&source).unwrap());

                // SAFETY: we successfully resolved the node above; it is in
                // `ParseState::Parsed`, which always has a valid lines field.
                let lines = imported_node.parse_state().lines().unwrap();
                (source, lines)
            }
            EnumRef::Local(_) => (analysis_doc.uri(), lines),
        };

        let enum_node = enum_def.definition();

        let Some(choice) = enum_node
            .choices()
            .find(|v| v.name().text() == access_ident.text())
        else {
            return Ok(None);
        };

        let choice_span = choice.name().span();
        let span = Span::new(choice_span.start() + enum_def.offset(), choice_span.len());
        // Returns found enum choice definition location.
        return Ok(Some(location_from_span(&uri, span, def_lines)?));
    }

    Ok(None)
}

/// Resolve declaration declarations to themselves.
fn resolve_decl_definition<T>(
    parent_node: &SyntaxNode,
    token: &SyntaxToken,
    document_uri: &Url,
    lines: &Arc<LineIndex>,
) -> Result<Option<Location>>
where
    T: AstNode<SyntaxNode> + 'static,
{
    let Some(decl_node) = T::cast(parent_node.clone()) else {
        return Ok(None);
    };

    let ident = v1::Decl::cast(decl_node.inner().clone())
        .expect("casting should succeed")
        .name();
    if ident.span() == token.span() {
        return Ok(Some(location_from_span(document_uri, token.span(), lines)?));
    }

    Ok(None)
}

/// Resolve enum choice declarations to themselves.
fn resolve_enum_choice_definition(
    _: &SyntaxNode,
    token: &SyntaxToken,
    document_uri: &Url,
    lines: &Arc<LineIndex>,
) -> Result<Option<Location>> {
    Ok(Some(location_from_span(document_uri, token.span(), lines)?))
}

/// Resolve struct literal item references to struct member definitions.
///
/// for example: Person p = Person { name: "..."}
///                                  ^^^^
fn resolve_struct_literal_item(
    parent_node: &SyntaxNode,
    token: &SyntaxToken,
    analysis_doc: &Document,
    lines: &Arc<LineIndex>,
    graph: &DocumentGraph,
) -> Result<Option<Location>> {
    let Some(struct_item) = wdl_ast::v1::LiteralStructItem::cast(parent_node.clone()) else {
        bail!("cannot cast to `LiteralStructItem`");
    };
    let (name, _expr) = struct_item.name_value();

    // Verify that the user clicked on the specific identifier we're trying to
    // resolve.
    //
    // e.g., in `name: some_variable`, both `name` and `some_variable` are
    // identifiers.
    if name.span() != token.span() {
        return Ok(None);
    }

    let literal_struct = parent_node
        .parent()
        .and_then(wdl_ast::v1::LiteralStruct::cast)
        .ok_or_else(|| anyhow!("struct item not inside struct literal"))?;

    let struct_name = literal_struct.name();

    if let Some(struct_info) = analysis_doc.struct_by_name(struct_name.text()) {
        let (uri, def_lines) = match struct_info {
            StructRef::Imported(s) => {
                let source = resolve_defining_struct(s.document(), s.name())
                    .map(|(doc, _)| doc.uri())
                    .unwrap_or_else(|| s.source());

                // SAFETY: `source` is the URI the import resolved to, which is
                // guaranteed to be present in the graph.
                let imported_node = graph.get(graph.get_index(&source).unwrap());

                // SAFETY: we successfully resolved the node above; it is in
                // `ParseState::Parsed`, which always has a valid lines field.
                let lines = imported_node.parse_state().lines().unwrap();
                (source, lines)
            }
            StructRef::Local(_) => (analysis_doc.uri(), lines),
        };

        let node = struct_info.definition();

        if let Some(member) = node.members().find(|m| m.name().text() == name.text()) {
            let member_span = member.name().span();
            let span = Span::new(
                member_span.start() + struct_info.offset(),
                member_span.len(),
            );
            return Ok(Some(location_from_span(&uri, span, def_lines)?));
        }
    }

    Ok(None)
}

/// Resolves call input item identifiers.
///
/// For call input items like `i = 3` or `i = i * 2`:
///
/// - The left-hand side identifier should resolve to the target task/workflow's
///   input parameter
/// - The right-hand side expressions should be resolved through normal scope
///   resolution
///
/// For shorthand syntax like `{ i }`:
///
/// - The identifier should be resolved through scope resolution
fn resolve_call_input_item(
    parent_node: &SyntaxNode,
    token: &SyntaxToken,
    analysis_doc: &Document,
    graph: &DocumentGraph,
) -> Result<Option<Resolution>> {
    let Some(input_item) = wdl_ast::v1::CallInputItem::cast(parent_node.clone()) else {
        bail!("cannot cast to `CallInputItem`");
    };
    let ident = input_item.name();

    if input_item.is_implicit_bind() {
        return Ok(Some(Resolution::Undetermined));
    }

    if ident.span() != token.span() {
        // For RHS identifier, fall through to scope resolution
        return Ok(Some(Resolution::Undetermined));
    }

    // For LHS identifier, resolve to the target task/workflow's input
    // parameter.
    let mut current = parent_node.parent();

    // Walk up the CST to find the containing `CallStatement`.
    // This traversal is necessary because call input parameters are not part of
    // the local scope - they refer to the called task/workflow's parameter
    // definitions.
    while let Some(node) = current {
        if node.kind() == SyntaxKind::CallStatementNode {
            let Some(call_stmt) = wdl_ast::v1::CallStatement::cast(node) else {
                break;
            };

            let target = call_stmt.target();
            let mut target_names = target.names();
            let (target_name, target_namespace) = match (
                target_names.next(),
                target_names.next(),
                target_names.next(),
            ) {
                // Namespaced call
                (Some(ns), Some(name), None) => (name, Some(ns)),
                // Local or imported without a namespace call
                (Some(name), None, None) => (name, None),
                _ => return Ok(None),
            };

            let target_doc = if let Some(ns_str) = target_namespace {
                let Some(ns) = analysis_doc.namespace(ns_str.text()) else {
                    return Ok(None);
                };

                // SAFETY: `ns.source` comes from a valid namespace entry which
                // guarantees the document is present in the graph.
                let node = graph.get(graph.get_index(&ns.source()).unwrap());
                let Some(imported_doc) = node.document() else {
                    return Ok(None);
                };

                imported_doc
            } else {
                // Locally defined or imported without a namespace task/workflow
                // inputs
                analysis_doc
            };

            return find_target_input_parameter(target_doc, target_name.text(), token, graph)
                .map(|res| res.map(Resolution::Resolved));
        }
        current = node.parent();
    }

    Ok(None)
}

/// Attempt to find a [`Callable`] with the given `target_name`
///
/// If the callable exists, it is returned alongside the _defining_ document and
/// its [`LineIndex`].
fn callable_source_doc_and_lines<'a>(
    graph: &DocumentGraph,
    doc: &'a Document,
    target_name: &str,
) -> Option<(Callable<'a>, &'a Document, Arc<LineIndex>)> {
    fn doc_lines(graph: &DocumentGraph, doc: &Document) -> Option<Arc<LineIndex>> {
        let node = graph.get(graph.get_index(&doc.uri())?);
        node.parse_state().lines().cloned()
    }

    let callable = doc.callable_by_name(target_name)?;

    if !callable.is_imported() {
        let lines = doc_lines(graph, doc)?;
        return Some((callable, doc, lines));
    }

    let source_doc = callable.source_document()?;
    let local_callable = source_doc.local_callable_by_name(callable.source_name())?;
    let lines = doc_lines(graph, source_doc)?;
    Some((local_callable, source_doc, lines))
}

/// Finds input parameter definitions in tasks and workflows.
fn find_target_input_parameter(
    doc: &Document,
    target_name: &str,
    token: &SyntaxToken,
    graph: &DocumentGraph,
) -> Result<Option<Location>> {
    let Some((callable, source_doc, lines)) =
        callable_source_doc_and_lines(graph, doc, target_name)
    else {
        return Ok(None);
    };

    if !callable.inputs().contains_key(token.text()) {
        return Ok(None);
    }

    let Some(scope) = callable.scope() else {
        return Ok(None);
    };

    if let Some(ident) = scope.lookup(token.text()) {
        return Ok(Some(location_from_span(
            &source_doc.uri(),
            ident.span(),
            &lines,
        )?));
    }

    Ok(None)
}

/// Resolves global struct, enum, task, and workflow names in a document to
/// their definition.
///
/// For aliased imports (e.g., `import { foo as bar } from "foo.wdl"`), if
/// `follow_aliases` is `true`, the name `bar` would be resolved through
/// to its original definition in `foo.wdl`. Otherwise, it will resolve to the
/// name `bar` in the import statement.
fn find_global_definition_in_doc(
    analysis_doc: &Document,
    ident_text: &str,
    document_uri: &Url,
    lines: &Arc<LineIndex>,
    graph: &DocumentGraph,
    follow_aliases: bool,
) -> Result<Option<Location>> {
    if let Some(struct_info) = analysis_doc.struct_by_name(ident_text) {
        match struct_info {
            StructRef::Local(s) => {
                return Ok(Some(location_from_span(
                    document_uri,
                    s.name_span(),
                    lines,
                )?));
            }
            StructRef::Imported(s) => {
                let target_name = s
                    .ty()
                    .and_then(|ty| ty.as_struct())
                    .map(|st| st.name().as_str());
                let is_aliased = target_name.is_some_and(|name| name != ident_text);

                if !follow_aliases && is_aliased {
                    return Ok(Some(location_from_span(
                        document_uri,
                        struct_info.name_span(),
                        lines,
                    )?));
                }

                if let Some((def_doc, original_struct)) =
                    resolve_defining_struct(s.document(), target_name.unwrap_or(ident_text))
                    && let Some(ctx) = get_imported_doc_context(&def_doc.uri(), graph)
                {
                    return Ok(Some(location_from_span(
                        ctx.uri,
                        original_struct.name_span(),
                        ctx.lines,
                    )?));
                }
            }
        }
    }

    if let Some(enum_info) = analysis_doc.enum_by_name(ident_text) {
        match enum_info {
            EnumRef::Local(e) => {
                return Ok(Some(location_from_span(
                    document_uri,
                    e.name_span(),
                    lines,
                )?));
            }
            EnumRef::Imported(e) => {
                let target_name = e.ty().and_then(|ty| ty.as_enum()).map(|en| en.name());
                let is_aliased = target_name.is_some_and(|name| name != ident_text);

                if !follow_aliases && is_aliased {
                    return Ok(Some(location_from_span(
                        document_uri,
                        enum_info.name_span(),
                        lines,
                    )?));
                }

                if let Some((def_doc, original_enum)) =
                    resolve_defining_enum(e.document(), target_name.unwrap_or(ident_text))
                    && let Some(ctx) = get_imported_doc_context(&def_doc.uri(), graph)
                {
                    return Ok(Some(location_from_span(
                        ctx.uri,
                        original_enum.name_span(),
                        ctx.lines,
                    )?));
                }
            }
        }
    }

    if let Some(callable) = analysis_doc.callable_by_name(ident_text) {
        if !callable.is_imported() || (!follow_aliases && callable.name() != callable.source_name())
        {
            return Ok(Some(location_from_span(
                document_uri,
                callable.name_span(),
                lines,
            )?));
        }

        if let Some(source_doc) = callable.source_document()
            && let Some(source_callable) = source_doc.local_callable_by_name(callable.source_name())
            && let Some(ctx) = get_imported_doc_context(&source_doc.uri(), graph)
        {
            return Ok(Some(location_from_span(
                ctx.uri,
                source_callable.name_span(),
                ctx.lines,
            )?));
        }
    }

    Ok(None)
}
