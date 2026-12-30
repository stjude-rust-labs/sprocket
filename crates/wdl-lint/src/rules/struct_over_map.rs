//! A lint rule for encouraging the use of `struct`s over `Map`s.

use wdl_analysis::Diagnostics;
use wdl_analysis::Document;
use wdl_analysis::Example;
use wdl_analysis::LabeledSnippet;
use wdl_analysis::VisitReason;
use wdl_analysis::Visitor;
use wdl_ast::AstNode;
use wdl_ast::AstToken;
use wdl_ast::Diagnostic;
use wdl_ast::Severity;
use wdl_ast::Span;
use wdl_ast::SupportedVersion;
use wdl_ast::SyntaxKind;
use wdl_ast::v1::BoundDecl;
use wdl_ast::v1::Expr;
use wdl_ast::v1::LiteralExpr;
use wdl_ast::v1::OpenBrace;
use wdl_ast::v1::PrimitiveTypeKind;
use wdl_ast::v1::Type;
use wdl_ast::v1::UnboundDecl;
use wdl_ast::version::V1;

use crate::Config;
use crate::Rule;
use crate::Tag;
use crate::TagSet;

/// The identifier for the struct-over-map rule.
const ID: &str = "StructOverMap";

/// Creates a diagnostic for a `Map[String, ...]` type.
fn prefer_struct(severity: Severity, value_type: Type, span: Span) -> Diagnostic {
    Diagnostic::new(
        severity,
        format!("usage of `Map[String, {}]`", value_type.inner().text()),
    )
    .with_rule(ID)
    .with_highlight(span)
    .with_help(format!(
        "consider using a `struct` instead of a `Map[String, {}]`",
        value_type.inner().text()
    ))
}

/// Creates a diagnostic for a `Map` literal bound to a struct declaration.
fn prefer_struct_literal(severity: Severity, name: &str, span: Span) -> Diagnostic {
    Diagnostic::new(
        severity,
        format!("`Map` literal coerced into struct `{name}`"),
    )
    .with_rule(ID)
    .with_highlight(span)
    .with_help(format!(
        "consider replacing the `Map` literal with a `{name}` literal"
    ))
}

/// A lint rule for encouraging the use of `struct`s over `Map`s.
#[derive(Clone, Copy, Debug)]
pub struct StructOverMap {
    /// The severity of the rule's diagnostics.
    severity: Severity,
    /// The version of the current document.
    version: Option<SupportedVersion>,
}

impl StructOverMap {
    /// Creates a new instance of the rule.
    pub fn new(config: &Config) -> Self {
        Self {
            severity: config.struct_over_map.diagnostic_severity(),
            version: None,
        }
    }
}

impl Rule for StructOverMap {
    fn id(&self) -> &'static str {
        ID
    }

    fn description(&self) -> &'static str {
        "Checks for usage of `Map[String, ...]` types."
    }

    fn explanation(&self) -> &'static str {
        "In cases where arbitrary key-value storage isn't necessary, `struct`s can be leveraged to \
         provide clearer semantics and better validation.\n\nOf course, there are many valid use \
         cases for `Map[String, ...]` (e.g. environment variables or indexing on dynamic values)."
    }

    fn examples(&self) -> &'static [Example] {
        &[Example {
            negative: LabeledSnippet {
                label: None,
                snippet: r#"version 1.4

task example {
    Map[String, Boolean] config = {
        "verbose": false,
        "dry_run": true,
    }

    command <<<
        cmd ~{if (config["verbose"]) then "--verbose" else ""} ~{if (config["dry_run"])
            then "--dry-run"
            else ""}
    >>>
}
"#,
            },
            revised: Some(LabeledSnippet {
                label: Some("If possible, consider switching to a `struct`"),
                snippet: r#"version 1.4

struct Config {
    Boolean verbose
    Boolean dry_run
}

task example {
    Config config = Config {
        verbose: false,
        dry_run: true,
    }

    command <<<
        cmd ~{if (config.verbose) then "--verbose" else ""} ~{if (config.dry_run)
            then "--dry-run"
            else ""}
    >>>
}
"#,
            }),
        }]
    }

    fn tags(&self) -> TagSet {
        TagSet::new(&[Tag::Clarity])
    }

    fn exceptable_nodes(&self) -> Option<&'static [SyntaxKind]> {
        Some(&[
            SyntaxKind::VersionStatementNode,
            SyntaxKind::StructDefinitionNode,
            SyntaxKind::TaskDefinitionNode,
            SyntaxKind::WorkflowDefinitionNode,
            SyntaxKind::BoundDeclNode,
            SyntaxKind::UnboundDeclNode,
        ])
    }

    fn related_rules(&self) -> &'static [&'static str] {
        &[]
    }
}

impl Visitor for StructOverMap {
    fn reset(&mut self) {
        let Self {
            version,
            severity: _,
        } = self;

        *version = None;
    }

    fn document(
        &mut self,
        _: &mut Diagnostics,
        reason: VisitReason,
        _: &Document,
        version: SupportedVersion,
    ) {
        if reason == VisitReason::Exit {
            return;
        }

        self.version = Some(version);
    }

    fn unbound_decl(
        &mut self,
        diagnostics: &mut Diagnostics,
        reason: VisitReason,
        decl: &UnboundDecl,
    ) {
        if reason != VisitReason::Enter
            || self
                .version
                .is_some_and(|v| v < SupportedVersion::V1(V1::One))
        {
            return;
        }

        lint_struct_type(
            decl.ty(),
            self.severity,
            diagnostics,
            &self.exceptable_nodes(),
        );
    }

    fn bound_decl(&mut self, diagnostics: &mut Diagnostics, reason: VisitReason, decl: &BoundDecl) {
        if reason != VisitReason::Enter
            || self
                .version
                .is_some_and(|v| v < SupportedVersion::V1(V1::One))
        {
            return;
        }

        lint_struct_type(
            decl.ty(),
            self.severity,
            diagnostics,
            &self.exceptable_nodes(),
        );

        // A `Map[String, ...]` literal coerces into a struct, but the literal
        // names none of the struct's members, so the coercion hides member
        // mismatches from static analysis. Constructing the struct directly
        // names the type where the value is built.
        if let Type::Ref(ty) = decl.ty()
            && let Expr::Literal(LiteralExpr::Map(map)) = decl.expr()
        {
            diagnostics.exceptable_add(
                prefer_struct_literal(
                    self.severity,
                    ty.name().text(),
                    map.token::<OpenBrace>()
                        .map(|t| t.span())
                        .unwrap_or_else(|| map.span()),
                ),
                decl.inner(),
                &self.exceptable_nodes(),
            );
        }
    }
}

/// Checks if a [`Type`] contains `Map[String, ...]`.
fn lint_struct_type(
    ty: Type,
    severity: Severity,
    diagnostics: &mut Diagnostics,
    exceptable_nodes: &Option<&'static [SyntaxKind]>,
) {
    match ty {
        Type::Map(ty) => {
            let (key, value) = ty.types();
            if key.kind() == PrimitiveTypeKind::String {
                diagnostics.exceptable_add(
                    prefer_struct(severity, value.clone(), ty.span()),
                    ty.inner(),
                    exceptable_nodes,
                );
            }

            lint_struct_type(value, severity, diagnostics, exceptable_nodes);
        }
        Type::Array(ty) => {
            lint_struct_type(ty.element_type(), severity, diagnostics, exceptable_nodes)
        }
        Type::Pair(ty) => {
            let (left, right) = ty.types();
            lint_struct_type(left, severity, diagnostics, exceptable_nodes);
            lint_struct_type(right, severity, diagnostics, exceptable_nodes);
        }

        Type::Object(_) => {}
        Type::Ref(_) => {}
        Type::Primitive(_) => {}
    }
}
