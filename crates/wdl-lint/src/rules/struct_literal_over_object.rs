//! A lint rule for encouraging struct literals over `object` literals.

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
use wdl_ast::v1::ObjectKeyword;
use wdl_ast::v1::Type;
use wdl_ast::version::V1;

use crate::Config;
use crate::Rule;
use crate::Tag;
use crate::TagSet;

/// The identifier for the struct-literal-over-object rule.
const ID: &str = "StructLiteralOverObject";

/// Creates a diagnostic for an `object` literal bound to a struct declaration.
fn prefer_struct_literal(severity: Severity, name: &str, span: Span) -> Diagnostic {
    Diagnostic::new(
        severity,
        format!("`object` literal bound to a declaration of type `{name}`"),
    )
    .with_rule(ID)
    .with_highlight(span)
    .with_help(format!(
        "replace the `object` literal with a `{name}` literal"
    ))
}

/// A lint rule for encouraging struct literals over `object` literals.
#[derive(Clone, Copy, Debug)]
pub struct StructLiteralOverObject {
    /// The severity of the rule's diagnostics.
    severity: Severity,
    /// The version of the current document.
    version: Option<SupportedVersion>,
}

impl StructLiteralOverObject {
    /// Creates a new instance of the rule.
    pub fn new(config: &Config) -> Self {
        Self {
            severity: config.struct_literal_over_object.diagnostic_severity(),
            version: None,
        }
    }
}

impl Rule for StructLiteralOverObject {
    fn id(&self) -> &'static str {
        ID
    }

    fn description(&self) -> &'static str {
        "Checks for `object` literals bound to struct declarations."
    }

    fn explanation(&self) -> &'static str {
        "WDL coerces an `object` literal to a struct when it is bound to a declaration of that \
         struct type, but the literal itself carries no type information. Writing the struct \
         literal directly names the type at the point of construction, which lets static analysis \
         check the members and keeps the deprecated `object` type out of the document.\n\nSee the \
         `DeprecatedObject` rule, which covers declarations whose type is `Object` rather than a \
         struct."
    }

    fn examples(&self) -> &'static [Example] {
        &[Example {
            negative: LabeledSnippet {
                label: None,
                snippet: r#"version 1.4

struct Person {
    String name
    Int age
}

workflow example {
    Person person = object {
        name: "Jimmy",
        age: 55,
    }
}
"#,
            },
            revised: Some(LabeledSnippet {
                label: Some("Name the struct in the literal itself"),
                snippet: r#"version 1.4

struct Person {
    String name
    Int age
}

workflow example {
    Person person = Person {
        name: "Jimmy",
        age: 55,
    }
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
        ])
    }

    fn related_rules(&self) -> &'static [&'static str] {
        &["DeprecatedObject"]
    }
}

impl Visitor for StructLiteralOverObject {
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

    fn bound_decl(&mut self, diagnostics: &mut Diagnostics, reason: VisitReason, decl: &BoundDecl) {
        if reason != VisitReason::Enter
            || self
                .version
                .is_some_and(|v| v < SupportedVersion::V1(V1::One))
        {
            return;
        }

        // A struct type is written as a reference to a custom type; an unbound
        // declaration has no expression to check, so only bound declarations
        // are visited.
        let Type::Ref(ty) = decl.ty() else {
            return;
        };

        // `Person p = Person { .. }` parses as a struct literal rather than an
        // object literal, so naming the struct is already excluded here.
        let Expr::Literal(LiteralExpr::Object(object)) = decl.expr() else {
            return;
        };

        // Highlight only the `object` keyword rather than the whole literal,
        // which may span many lines.
        let span = object
            .token::<ObjectKeyword>()
            .map(|t| t.span())
            .unwrap_or_else(|| object.span());

        diagnostics.exceptable_add(
            prefer_struct_literal(self.severity, ty.name().text(), span),
            decl.inner(),
            &self.exceptable_nodes(),
        );
    }
}
