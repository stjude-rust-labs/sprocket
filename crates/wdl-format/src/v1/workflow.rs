//! Formatting for workflows.

pub mod call;

use wdl_ast::SyntaxKind;
use wdl_ast::Token;

use crate::Config;
use crate::PreToken;
use crate::TokenStream;
use crate::Trivia;
use crate::Writable as _;
use crate::element::FormatElement;
use crate::v1::write_comma_separated_items;
use crate::v1::write_sections;

/// Formats a [`ConditionalStatement`](wdl_ast::v1::ConditionalStatement).
///
/// # Panics
///
/// This will panic if the element does not have the expected children.
pub fn format_conditional_statement(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    for child in element.children().expect("conditional statement children") {
        (&child).write(stream, config);
    }
    stream.end_line();
}

/// Formats a [`ConditionalStatementClause`](wdl_ast::v1::ConditionalStatementClause).
pub fn format_conditional_statement_clause(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element
        .children()
        .expect("conditional statement clause children")
        .peekable();

    let mut has_condition = false;

    while let Some(el) = children.peek() {
        // If the format element doesn't contain a token, it's not a keyword, so
        // break.
        let Some(token) = el.element().as_token() else {
            break;
        };

        // Write the token if it's an `if` or an `else`.
        match token {
            Token::IfKeyword(_) => {
                has_condition = true;
            }
            Token::ElseKeyword(_) => {}
            _ => break,
        }

        el.write(stream, config);
        stream.end_word();

        // Take the child token we just processed.
        children.next();
    }

    // If the ConditionalStatementClause contains a condition, we need to
    // process the parens and all elements inside!
    if has_condition {
        let open_paren = children.next().expect("open paren");
        assert_eq!(open_paren.element().kind(), SyntaxKind::OpenParen);
        (&open_paren).write(stream, config);

        for child in children.by_ref() {
            (&child).write(stream, config);
            if child.element().kind() == SyntaxKind::CloseParen {
                stream.end_word();
                break;
            }
        }
    }

    let open_brace = children.next().expect("open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    for child in children {
        if child.element().kind() == SyntaxKind::CloseBrace {
            stream.decrement_indent();
            stream.end_line();
        }
        (&child).write(stream, config);
    }
    stream.end_word();
}

/// Formats a [`ScatterStatement`](wdl_ast::v1::ScatterStatement).
///
/// # Panics
///
/// This will panic if the element does not have the expected children.
pub fn format_scatter_statement(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("scatter statement children");

    let scatter_keyword = children.next().expect("scatter keyword");
    assert_eq!(scatter_keyword.element().kind(), SyntaxKind::ScatterKeyword);
    (&scatter_keyword).write(stream, config);
    stream.end_word();

    let open_paren = children.next().expect("open paren");
    assert_eq!(open_paren.element().kind(), SyntaxKind::OpenParen);
    (&open_paren).write(stream, config);

    let variable = children.next().expect("scatter variable");
    assert_eq!(variable.element().kind(), SyntaxKind::Ident);
    (&variable).write(stream, config);
    stream.end_word();

    let in_keyword = children.next().expect("in keyword");
    assert_eq!(in_keyword.element().kind(), SyntaxKind::InKeyword);
    (&in_keyword).write(stream, config);
    stream.end_word();

    for child in children.by_ref() {
        (&child).write(stream, config);
        if child.element().kind() == SyntaxKind::CloseParen {
            stream.end_word();
            break;
        }
    }

    let open_brace = children.next().expect("open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.end_line();
    stream.increment_indent();
    stream.end_line();

    for child in children {
        if child.element().kind() == SyntaxKind::CloseBrace {
            stream.decrement_indent();
            stream.end_line();
        }
        (&child).write(stream, config);
    }
    stream.end_line();
}

/// Formats a [`WorkflowDefinition`](wdl_ast::v1::WorkflowDefinition).
///
/// # Panics
///
/// This will panic if the element does not have the expected children.
pub fn format_workflow_definition(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    stream.ignore_separating_blanks();
    let mut children = element.children().expect("workflow definition children");

    let workflow_keyword = children.next().expect("workflow keyword");
    assert_eq!(
        workflow_keyword.element().kind(),
        SyntaxKind::WorkflowKeyword
    );
    (&workflow_keyword).write(stream, config);
    stream.end_word();

    let name = children.next().expect("workflow name");
    assert_eq!(name.element().kind(), SyntaxKind::Ident);
    (&name).write(stream, config);
    stream.end_word();

    let open_brace = children.next().expect("open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    if config.reorder_sections {
        let mut meta_sections = Vec::new();
        let mut parameter_meta_sections = Vec::new();
        let mut input_sections = Vec::new();
        let mut body = Vec::new();
        let mut output_sections = Vec::new();
        let mut hints_sections = Vec::new();
        let mut close_brace = None;

        for child in children {
            match child.element().kind() {
                SyntaxKind::InputSectionNode => {
                    input_sections.push(child);
                }
                SyntaxKind::MetadataSectionNode => {
                    meta_sections.push(child);
                }
                SyntaxKind::ParameterMetadataSectionNode => {
                    parameter_meta_sections.push(child);
                }
                SyntaxKind::BoundDeclNode
                | SyntaxKind::CallStatementNode
                | SyntaxKind::ConditionalStatementNode
                | SyntaxKind::ScatterStatementNode => {
                    body.push(child);
                }
                SyntaxKind::OutputSectionNode => {
                    output_sections.push(child);
                }
                SyntaxKind::WorkflowHintsSectionNode => {
                    hints_sections.push(child);
                }
                SyntaxKind::CloseBrace => {
                    close_brace = Some(child);
                }
                _ => {
                    unreachable!(
                        "unexpected child in workflow definition: {:?}",
                        child.element().kind()
                    );
                }
            }
        }

        write_sections(&meta_sections, stream, config);
        write_sections(&parameter_meta_sections, stream, config);

        if !config.sort_inputs {
            stream.allow_blank_lines();
        }
        write_sections(&input_sections, stream, config);

        stream.allow_blank_lines();
        let body_empty = body.is_empty();
        for child in body {
            child.write(stream, config);
        }
        if !body_empty {
            stream.blank_line();
        }

        write_sections(&output_sections, stream, config);
        write_sections(&hints_sections, stream, config);

        stream
            .trim_while(|t| matches!(t, PreToken::BlankLine | PreToken::Trivia(Trivia::BlankLine)));

        stream.decrement_indent();
        stream.end_line();
        stream.ignore_separating_blanks();
        close_brace
            .expect("workflow close brace")
            .write(stream, config);
        stream.end_line();
    } else {
        let mut first_written = false;
        for child in children {
            let allow_blanks = (!config.sort_inputs
                && matches!(child.element().kind(), SyntaxKind::InputSectionNode))
                || matches!(
                    child.element().kind(),
                    SyntaxKind::OutputSectionNode | SyntaxKind::WorkflowHintsSectionNode
                );
            match child.element().kind() {
                SyntaxKind::InputSectionNode
                | SyntaxKind::MetadataSectionNode
                | SyntaxKind::ParameterMetadataSectionNode
                | SyntaxKind::OutputSectionNode
                | SyntaxKind::WorkflowHintsSectionNode => {
                    if first_written {
                        stream.trim_while(|t| {
                            matches!(t, PreToken::BlankLine | PreToken::Trivia(Trivia::BlankLine))
                        });
                        stream.blank_line();
                    }
                    if allow_blanks {
                        stream.allow_blank_lines();
                    }
                    (&child).write(stream, config);
                    stream.ignore_separating_blanks();
                    stream.blank_line();
                }
                SyntaxKind::BoundDeclNode
                | SyntaxKind::CallStatementNode
                | SyntaxKind::ConditionalStatementNode
                | SyntaxKind::ScatterStatementNode => {
                    stream.allow_blank_lines();
                    (&child).write(stream, config);
                    stream.ignore_separating_blanks();
                }
                SyntaxKind::CloseBrace => {
                    stream.trim_while(|t| {
                        matches!(t, PreToken::BlankLine | PreToken::Trivia(Trivia::BlankLine))
                    });
                    stream.decrement_indent();
                    stream.end_line();
                    (&child).write(stream, config);
                    stream.end_line();
                }
                _ => {
                    unreachable!(
                        "unexpected child in workflow definition: {:?}",
                        child.element().kind()
                    );
                }
            }
            first_written = true;
        }
    }
}

/// Formats a [`WorkflowHintsArray`](wdl_ast::v1::WorkflowHintsArray).
///
/// # Panics
///
/// This will panic if the element does not have the expected children.
pub fn format_workflow_hints_array(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("workflow hints array children");

    let open_bracket = children.next().expect("open bracket");
    assert_eq!(open_bracket.element().kind(), SyntaxKind::OpenBracket);
    (&open_bracket).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    let mut items = Vec::new();
    let mut commas = Vec::new();
    let mut close_bracket = None;

    for child in children {
        match child.element().kind() {
            SyntaxKind::Comma => {
                commas.push(child.clone());
            }
            SyntaxKind::CloseBracket => {
                close_bracket = Some(child.clone());
            }
            _ => {
                items.push(child.clone());
            }
        }
    }

    write_comma_separated_items(&items, &commas, stream, config);

    stream.decrement_indent();
    stream.end_line();
    (&close_bracket.expect("workflow hints array close bracket")).write(stream, config);
}

/// Formats a [`WorkflowHintsItem`](wdl_ast::v1::WorkflowHintsItem).
///
/// # Panics
///
/// This will panic if the element does not have the expected children.
pub fn format_workflow_hints_item(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("workflow hints item children");

    let key = children.next().expect("workflow hints item key");
    assert_eq!(key.element().kind(), SyntaxKind::Ident);
    (&key).write(stream, config);

    let colon = children.next().expect("workflow hints item colon");
    assert_eq!(colon.element().kind(), SyntaxKind::Colon);
    (&colon).write(stream, config);
    stream.end_word();

    let value = children.next().expect("workflow hints item value");
    (&value).write(stream, config);

    stream.end_line();
}

/// Formats a [`WorkflowHintsObjectItem`](wdl_ast::v1::WorkflowHintsObjectItem).
///
/// # Panics
///
/// This will panic if the element does not have the expected children.
pub fn format_workflow_hints_object_item(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element
        .children()
        .expect("workflow hints object item children");

    let key = children.next().expect("workflow hints object item key");
    assert_eq!(key.element().kind(), SyntaxKind::Ident);
    (&key).write(stream, config);

    let colon = children.next().expect("workflow hints object item colon");
    assert_eq!(colon.element().kind(), SyntaxKind::Colon);
    (&colon).write(stream, config);
    stream.end_word();

    let value = children.next().expect("workflow hints object item value");
    (&value).write(stream, config);

    stream.end_line();
}

/// Formats a [`WorkflowHintsObject`](wdl_ast::v1::WorkflowHintsObject).
///
/// # Panics
///
/// This will panic if the element does not have the expected children.
pub fn format_workflow_hints_object(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("workflow hints object children");

    let open_brace = children.next().expect("open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    for child in children {
        if child.element().kind() == SyntaxKind::CloseBrace {
            stream.decrement_indent();
            stream.end_line();
        }
        (&child).write(stream, config);
        stream.end_line();
    }
}

/// Formats a [`WorkflowHintsSection`](wdl_ast::v1::WorkflowHintsSection).
///
/// # Panics
///
/// This will panic if the element does not have the expected children.
pub fn format_workflow_hints_section(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("workflow hints section children");

    let hints_keyword = children.next().expect("hints keyword");
    assert_eq!(hints_keyword.element().kind(), SyntaxKind::HintsKeyword);
    (&hints_keyword).write(stream, config);
    stream.end_word();

    let open_brace = children.next().expect("open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    for child in children {
        if child.element().kind() == SyntaxKind::CloseBrace {
            stream.decrement_indent();
            stream.end_line();
        }
        (&child).write(stream, config);
        stream.end_line();
    }
}
