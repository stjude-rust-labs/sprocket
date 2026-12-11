//! Validation of imports.

use wdl_ast::AstNode;
use wdl_ast::Diagnostic;
use wdl_ast::Severity;
use wdl_ast::Span;
use wdl_ast::SupportedVersion;
use wdl_ast::v1;
use wdl_ast::v1::StringPart;
use wdl_ast::version::V1;

use crate::Diagnostics;
use crate::UnusedImportRule;
use crate::VisitReason;
use crate::Visitor;
use crate::document::Document as AnalysisDocument;

/// Creates an "empty import" diagnostic
fn empty_import(span: Span) -> Diagnostic {
    Diagnostic::error("import URI cannot be empty").with_highlight(span)
}

/// Creates a diagnostic for an empty import member list.
fn empty_import_members(span: Span) -> Diagnostic {
    Diagnostic::warning("import selects no members")
        .with_rule(UnusedImportRule::ID)
        .with_highlight(span)
        .with_fix("select at least one member or remove the import")
}

/// Creates a "placeholder in import" diagnostic
fn placeholder_in_import(span: Span) -> Diagnostic {
    Diagnostic::error("import URI cannot contain placeholders")
        .with_highlight(span)
        .with_fix("remove the placeholder")
}

/// Creates an "invalid import namespace" diagnostic
fn invalid_import_namespace(span: Span) -> Diagnostic {
    Diagnostic::error("import namespace is not a valid WDL identifier")
        .with_label("a namespace cannot be derived from this import path", span)
        .with_fix("add an `as` clause to the import to specify a namespace")
}

/// An AST visitor that ensures that imports are valid.
#[derive(Debug, Default)]
pub struct ImportsVisitor {
    /// Severity of the `UnusedImport` rule for empty member lists.
    unused_import: Option<Severity>,
}

impl Visitor for ImportsVisitor {
    fn reset(&mut self) {
        *self = Default::default();
    }

    fn document(
        &mut self,
        _diagnostics: &mut Diagnostics,
        reason: VisitReason,
        doc: &AnalysisDocument,
        version: SupportedVersion,
    ) {
        if reason == VisitReason::Enter && version >= SupportedVersion::V1(V1::Four) {
            self.unused_import = doc.config().diagnostics_config().unused_import;
        }
    }

    fn import_statement(
        &mut self,
        diagnostics: &mut Diagnostics,
        reason: VisitReason,
        stmt: &v1::ImportStatement,
    ) {
        if reason == VisitReason::Exit {
            return;
        }

        // WDL 1.4 re-exports selected members, so other documents may use them
        // even without a local reference. Only warn when the list is empty.
        if let Some(severity) = self.unused_import
            && let Some(members) = stmt.members()
            && members.members().next().is_none()
        {
            diagnostics.exceptable_add(
                empty_import_members(members.span()).with_severity(severity),
                stmt.inner(),
                &UnusedImportRule::EXCEPTABLE_NODES,
            );
        }

        let uri = match stmt.source() {
            v1::ImportSource::Uri(uri) => uri,
            // Symbolic (module-path) imports are resolved and validated through
            // the module resolver during analysis, not as plain URI imports, so
            // there is nothing for this URI-shape validation to check here.
            v1::ImportSource::ModulePath(_) => {
                return;
            }
        };

        if uri.is_empty() {
            diagnostics.add(empty_import(uri.span()));
            return;
        }

        if uri.text().is_none() {
            let span = uri
                .parts()
                .find_map(|p| match p {
                    StringPart::Text(_) => None,
                    StringPart::Placeholder(p) => Some(p.span()),
                })
                .expect("should have a placeholder span");

            diagnostics.add(placeholder_in_import(span));
            return;
        }

        // Form 1 is the only form that introduces a namespace; the wildcard
        // and member-selection forms bring items directly into scope and
        // legitimately have no namespace, so the check is skipped for them.
        if stmt.form() == v1::ImportForm::Namespace && stmt.namespace().is_none() {
            diagnostics.add(invalid_import_namespace(uri.span()));
        }
    }
}
