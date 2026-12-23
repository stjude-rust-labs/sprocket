//! Language server protocol handlers.

use wdl_ast::Span;
use wdl_ast::TreeNode;

use crate::DiagnosticsConfig;
use crate::Document;
use crate::Exceptable;
use crate::diagnostics;
use crate::document::ScopeRef;
use crate::types::TypeNameRef;
use crate::types::v1::EvaluationContext;

mod call_hierarchy;
mod code_actions;
mod code_lens;
mod common;
mod completions;
mod document_link;
mod document_symbol;
mod find_all_references;
mod folding_range;
mod goto_definition;
mod hover;
mod inlay_hints;
mod rename;
mod semantic_tokens;
mod signature_help;
pub(crate) mod snippets;
mod type_definition;
mod workspace_symbol;

pub use call_hierarchy::*;
pub use code_actions::*;
pub use code_lens::*;
pub use completions::*;
pub use document_link::*;
pub use document_symbol::*;
pub use find_all_references::*;
pub use folding_range::*;
pub use goto_definition::*;
pub use hover::*;
pub use inlay_hints::*;
pub use rename::*;
pub use semantic_tokens::*;
pub use signature_help::*;
pub use type_definition::*;
use wdl_grammar::Diagnostic;
use wdl_grammar::SyntaxKind;
pub use workspace_symbol::*;

/// Context for evaluating expression types during LSP operations.
///
/// This struct provides the necessary context for type evaluation when
/// processing LSP requests like completions, goto definition, and hover
/// information.
///
/// The context is specifically designed for LSP handlers where:
///
/// - We need to evaluate expression types at a specific cursor position
/// - We want to avoid collecting diagnostics (since they're handled separately)
/// - We only need read-only access to scope and document information
/// - We're typically evaluating single expressions rather than entire documents
#[derive(Debug)]
pub struct TypeEvalContext<'a> {
    /// The scope reference containing the variable and name bindings at the
    /// current position.
    scope: ScopeRef<'a>,
    /// The document being analyzed.
    document: &'a Document,
}

impl EvaluationContext for TypeEvalContext<'_> {
    fn version(&self) -> wdl_ast::SupportedVersion {
        self.document
            .version()
            .expect("document should have a version")
    }

    fn resolve_name(&mut self, name: &str, _: Span) -> Option<crate::types::Type> {
        // Check if there are any variables with this name and return if so.
        if let Some(var) = self.scope.lookup(name).map(|n| n.ty().clone()) {
            return Some(var);
        }

        if let Some(ty) = self.document.get_custom_type(name) {
            return Some(
                TypeNameRef::new(
                    name,
                    ty.as_custom()
                        .expect("type should be a custom type")
                        .clone(),
                )
                .into(),
            );
        }

        None
    }

    fn resolve_type_name(
        &mut self,
        name: &str,
        span: Span,
    ) -> std::result::Result<crate::types::Type, wdl_ast::Diagnostic> {
        if let Some(s) = self.document.struct_by_name(name)
            && let Some(ty) = s.ty()
        {
            return Ok(ty.clone());
        }

        if let Some(e) = self.document.enum_by_name(name)
            && let Some(ty) = e.ty()
        {
            return Ok(ty.clone());
        }

        Err(diagnostics::unknown_type(name, span))
    }

    /// Returns `None` because LSP type evaluation doesn't occur within a
    /// specific task context.
    ///
    /// The task-specific
    /// information is provided through the scope reference instead.
    fn task(&self) -> Option<&crate::document::Task> {
        None
    }

    /// LSP handlers typically don't need custom diagnostics configuration since
    /// they focus on providing information rather than validation.
    fn diagnostics_config(&self) -> DiagnosticsConfig {
        DiagnosticsConfig::default()
    }

    /// LSP handlers are primarily concerned with extracting type information.
    /// Diagnostics are collected and reported through separate mechanisms,
    /// so we don't need to accumulate them during expression evaluation.
    fn add_diagnostic(&mut self, _: wdl_ast::Diagnostic) {}

    /// Same as above.
    fn exceptable_add_diagnostic<N: TreeNode + Exceptable>(
        &mut self,
        _: Diagnostic,
        _: &N,
        _: &Option<&'static [SyntaxKind]>,
    ) {
    }
}
