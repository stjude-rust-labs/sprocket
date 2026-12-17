//! Formatting of WDL v1.x elements.

use std::rc::Rc;

use nonempty::NonEmpty;
use wdl_ast::AstToken as _;
use wdl_ast::SyntaxKind;
use wdl_ast::SyntaxToken;
use wdl_ast::v1::ImportSource;
use wdl_ast::v1::ImportStatement;

/// A key for sorting an `ImportStatement` alongside other imports.
///
/// Quoted imports sort before symbolic imports; within each group the sort key
/// is the URI text or the module path text.
fn import_sort_key(stmt: &ImportStatement) -> (u8, String) {
    match stmt.source() {
        ImportSource::Uri(uri) => {
            let text = uri.text().map(|t| t.text().to_string()).unwrap_or_default();
            (0, text)
        }
        ImportSource::ModulePath(path) => (1, path.text().to_string()),
    }
}

/// Writes each section of a definition's canonical slot, following each with a
/// blank line.
///
/// A slot holds more than one section only when the document is invalid (e.g. a
/// task with two `runtime` sections); every section is still written, in source
/// order, so that formatting never discards input.
pub(crate) fn write_sections(
    sections: &[&FormatElement],
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    for section in sections {
        section.write(stream, config);
        stream.blank_line();
    }
}

/// Writes comma-separated items, one per line when more than one remains.
///
/// Prefers commas from the source AST so associated trivia is preserved.
/// Extraneous trailing commas are dropped unless they carry a comment. When an
/// item has no corresponding source comma (or the source comma was dropped),
/// inserts a trailing comma if `config.trailing_commas` is enabled.
pub(crate) fn write_comma_separated_items<'a>(
    items: impl IntoIterator<Item = &'a FormatElement>,
    commas: impl IntoIterator<Item = &'a FormatElement>,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut items = items.into_iter().peekable();
    let mut commas = commas.into_iter();
    while let Some(item) = items.next() {
        item.write(stream, config);
        if let Some(comma) = commas.next()
            && (items.peek().is_some() || comma.has_comment())
        {
            comma.write(stream, config);
            if items.peek().is_some() {
                stream.end_line();
            }
        } else if config.trailing_commas {
            stream.push_literal(",".into(), SyntaxKind::Comma);
        }
    }
}

/// Formats an infix expression whose operator token is whitespace-wrapped.
///
/// Each child is written in order. When a child matches `operator`, a word
/// boundary is inserted on both sides so the operator is spaced like `a + b`.
pub(crate) fn format_infix_expr(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
    operator: SyntaxKind,
) {
    for child in element.children().expect("infix expression children") {
        let wrap = child.element().kind() == operator;
        if wrap {
            stream.end_word();
        }
        (&child).write(stream, config);
        if wrap {
            stream.end_word();
        }
    }
}

pub mod decl;
pub mod r#enum;
pub mod expr;
pub mod import;
pub mod meta;
pub mod sort;
pub mod r#struct;
pub mod task;
pub mod workflow;

use crate::Config;
use crate::PreToken;
use crate::TokenStream;
use crate::Writable as _;
use crate::element::FormatElement;

/// Formats an [`Ast`](wdl_ast::Ast).
///
/// This is the entry point for formatting WDL v1.x files.
///
/// # Panics
///
/// It will panic if the provided `element` is not a valid WDL v1.x AST.
pub fn format_ast(element: &FormatElement, stream: &mut TokenStream<PreToken>, config: &Config) {
    fn last_token_of_element(elem: &FormatElement) -> SyntaxToken {
        elem.element()
            .as_node()
            .expect("all children of an AST should be nodes")
            .inner()
            .last_token()
            .expect("nodes should have tokens")
    }

    let mut children = element.children().expect("AST children");

    let version_statement = children.next().expect("version statement");
    assert_eq!(
        version_statement.element().kind(),
        SyntaxKind::VersionStatementNode
    );
    (&version_statement).write(stream, config);
    stream.ignore_separating_blanks();

    stream.blank_line();

    let mut imports = Vec::new();
    let mut remainder = Vec::new();

    for child in children {
        match child.element().kind() {
            SyntaxKind::ImportStatementNode => imports.push(child),
            _ => remainder.push(child),
        }
    }

    if config.sort_imports {
        imports.sort_by_cached_key(|child| {
            let stmt = child
                .element()
                .as_node()
                .expect("import statement node")
                .as_import_statement()
                .expect("import statement");
            import_sort_key(stmt)
        });
    } else {
        // Only remove separating blanks when imports are being sorted.
        // Otherwise, allow users to delimit groups of imports with trivial
        // blanklines if they wish.
        stream.allow_blank_lines();
    }

    let mut trailing_comments = None;

    for import in imports {
        (&import).write(stream, config);

        if trailing_comments.is_none() {
            trailing_comments = find_trailing_comments(&last_token_of_element(import));
        }

        stream.end_line();
    }

    stream.blank_line();

    stream.ignore_separating_blanks();
    for child in &remainder {
        (child).write(stream, config);

        if trailing_comments.is_none() {
            trailing_comments = find_trailing_comments(&last_token_of_element(child));
        }

        stream.blank_line();
    }

    if let Some(comments) = trailing_comments {
        stream.trim_end(&PreToken::BlankLine);
        for comment in comments {
            stream.push(PreToken::Trivia(crate::Trivia::Comment(
                crate::Comment::Preceding(Rc::new(comment.text().into())),
            )));
            stream.push(PreToken::LineEnd);
        }
    }
}

/// Finds any trailing comments at the end of a WDL document.
///
/// Trailing comments are unhandled as they don't fit neatly into the trivia
/// model used by this crate. [`crate::Comment`]s can only be "preceding" or
/// "inline", but non-inline comments at the end of a WDL document
/// have no following element to precede. This will find any such comments and
/// return them.
fn find_trailing_comments(token: &SyntaxToken) -> Option<NonEmpty<SyntaxToken>> {
    let mut next_token = token.next_token();
    let mut on_next_line = false;

    fn is_comment(token: &SyntaxToken) -> bool {
        matches!(token.kind(), SyntaxKind::Comment)
    }

    let mut encountered_comments = Vec::new();

    while let Some(next) = next_token {
        if !next.kind().is_trivia() {
            return None;
        }

        // skip if we are processing an inline comment of the input token
        let skip = !on_next_line && is_comment(&next);
        on_next_line = on_next_line || next.text().contains('\n');
        next_token = next.next_token();
        if skip {
            continue;
        }
        if is_comment(&next) {
            encountered_comments.push(next);
        }
    }

    NonEmpty::from_vec(encountered_comments)
}

/// Formats a [`VersionStatement`](wdl_ast::VersionStatement).
pub fn format_version_statement(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("version statement children");

    // We never want to start a WDL document with a blank line,
    // but the preceding trivia may include one that will
    // be added if we don't exclude it.
    let version_keyword = children.next().expect("version keyword");
    assert_eq!(version_keyword.element().kind(), SyntaxKind::VersionKeyword);
    let mut buffer = TokenStream::<PreToken>::default();
    (&version_keyword).write(&mut buffer, config);
    let mut buff_iter = buffer.into_iter();
    let first_token = buff_iter.next().expect("at least one token");
    if !matches!(first_token, PreToken::Trivia(crate::Trivia::BlankLine)) {
        stream.push(first_token);
    }
    for remaining in buff_iter {
        stream.push(remaining);
    }
    stream.end_word();

    for child in children {
        (&child).write(stream, config);
        stream.end_word();
    }
    stream.end_line();
}

/// Formats an [`InputSection`](wdl_ast::v1::InputSection).
///
/// # Panics
///
/// This will panic if the provided `element` is not a valid WDL v1.x
/// input section.
pub fn format_input_section(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("input section children");

    let input_keyword = children.next().expect("input section input keyword");
    assert_eq!(input_keyword.element().kind(), SyntaxKind::InputKeyword);
    (&input_keyword).write(stream, config);
    stream.end_word();

    let open_brace = children.next().expect("input section open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    let mut groups = Vec::new();
    let mut inputs = Vec::new();
    let mut close_brace = None;

    for child in children {
        match child.element().kind() {
            SyntaxKind::BoundDeclNode | SyntaxKind::UnboundDeclNode => inputs.push(child),
            SyntaxKind::ValidationBlockNode => {
                if !inputs.is_empty() {
                    groups.push(SectionGroup::Declarations(std::mem::take(&mut inputs)));
                }
                groups.push(SectionGroup::Validation(child));
            }
            SyntaxKind::CloseBrace => close_brace = Some(child),
            _ => panic!("unexpected input section child"),
        }
    }

    if !inputs.is_empty() {
        groups.push(SectionGroup::Declarations(inputs));
    }

    for (i, group) in groups.iter_mut().enumerate() {
        if i > 0 {
            stream.blank_line();
        }

        match group {
            SectionGroup::Declarations(inputs) => {
                if config.sort_inputs {
                    inputs.sort_by(|a, b| {
                        let a_decl =
                            wdl_ast::v1::Decl::cast(a.element().as_node().unwrap().inner().clone())
                                .unwrap();
                        let b_decl =
                            wdl_ast::v1::Decl::cast(b.element().as_node().unwrap().inner().clone())
                                .unwrap();
                        sort::compare_decl(&a_decl, &b_decl)
                    });
                }

                for input in inputs.iter() {
                    input.write(stream, config);
                }
            }
            SectionGroup::Validation(block) => {
                (&*block).write(stream, config);
                stream.end_line();
            }
        }
    }

    stream.decrement_indent();
    stream.end_line();
    (&close_brace.expect("input section close brace")).write(stream, config);
    stream.end_line();
}

/// Formats an [`OutputSection`](wdl_ast::v1::OutputSection).
///
/// # Panics
///
/// This will panic if the provided `element` is not a valid WDL v1.x
/// output section.
pub fn format_output_section(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("output section children");

    let output_keyword = children.next().expect("output keyword");
    assert_eq!(output_keyword.element().kind(), SyntaxKind::OutputKeyword);
    (&output_keyword).write(stream, config);
    stream.end_word();

    let open_brace = children.next().expect("output section open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    let mut prev = None;
    for child in children {
        let kind = child.element().kind();
        match kind {
            SyntaxKind::CloseBrace => {
                stream.decrement_indent();
                stream.end_line();
            }
            SyntaxKind::BoundDeclNode | SyntaxKind::ValidationBlockNode => {
                // Separate a validation block from any adjacent items
                if prev.is_some()
                    && (kind == SyntaxKind::ValidationBlockNode
                        || prev == Some(SyntaxKind::ValidationBlockNode))
                {
                    stream.blank_line();
                }
            }
            _ => panic!("unexpected output section child"),
        }
        (&child).write(stream, config);
        stream.end_line();
        prev = Some(kind);
    }
}

/// A group of items within an input section.
enum SectionGroup<'a> {
    /// A contiguous run of declarations.
    Declarations(Vec<&'a FormatElement>),
    /// A validation block.
    Validation(&'a FormatElement),
}

/// Formats a [`ValidationBlock`](wdl_ast::v1::ValidationBlock).
///
/// # Panics
///
/// This will panic if the provided `element` is not a valid WDL v1.x
/// validation block.
pub fn format_validation_block(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("validation block children");

    let keyword = children.next().expect("validation block keyword");
    assert_eq!(keyword.element().kind(), SyntaxKind::ValidationKeyword);
    (&keyword).write(stream, config);
    stream.end_word();

    let open_brace = children.next().expect("validation block open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    let mut clauses = Vec::new();
    let mut commas = Vec::new();
    let mut close_brace = None;

    for child in children {
        match child.element().kind() {
            SyntaxKind::ValidationClauseNode => clauses.push(child),
            SyntaxKind::Comma => commas.push(child),
            SyntaxKind::CloseBrace => close_brace = Some(child),
            kind => unreachable!("unexpected validation block child: {kind:?}"),
        }
    }

    write_comma_separated_items(clauses, commas, stream, config);

    stream.decrement_indent();
    stream.end_line();
    (&close_brace.expect("validation block close brace")).write(stream, config);
}

/// Formats a [`ValidationClause`](wdl_ast::v1::ValidationClause).
///
/// # Panics
///
/// This will panic if the provided `element` is not a valid WDL v1.x
/// validation clause.
pub fn format_validation_clause(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("validation clause children");

    let condition = children.next().expect("validation clause condition");
    (&condition).write(stream, config);

    let colon = children.next().expect("validation clause colon");
    assert_eq!(colon.element().kind(), SyntaxKind::Colon);
    (&colon).write(stream, config);
    stream.end_word();

    let message = children.next().expect("validation clause message");
    (&message).write(stream, config);
}

/// Formats a [`LiteralInputItem`](wdl_ast::v1::LiteralInputItem).
///
/// # Panics
///
/// This will panic if the provided `element` is not a valid WDL v1.x
/// literal input item.
pub fn format_literal_input_item(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("literal input item children");

    for child in children.by_ref() {
        if matches!(child.element().kind(), SyntaxKind::Ident | SyntaxKind::Dot) {
            (&child).write(stream, config);
        } else {
            assert_eq!(child.element().kind(), SyntaxKind::Colon);
            (&child).write(stream, config);
            stream.end_word();
            break;
        }
    }

    let value = children.next().expect("literal input item value");
    (&value).write(stream, config);
}

/// Formats a [`LiteralInput`](wdl_ast::v1::LiteralInput).
///
/// # Panics
///
/// This will panic if the provided `element` is not a valid WDL v1.x
/// literal input.
pub fn format_literal_input(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("literal input children");

    let input_keyword = children.next().expect("literal input keyword");
    assert_eq!(input_keyword.element().kind(), SyntaxKind::InputKeyword);
    (&input_keyword).write(stream, config);
    stream.end_word();

    let open_brace = children.next().expect("literal input open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    let mut items = Vec::new();
    let mut commas = Vec::new();
    let mut close_brace = None;

    for child in children {
        match child.element().kind() {
            SyntaxKind::LiteralInputItemNode => items.push(child),
            SyntaxKind::Comma => commas.push(child),
            SyntaxKind::CloseBrace => close_brace = Some(child),
            _ => panic!("unexpected literal input child"),
        }
    }

    write_comma_separated_items(
        items.iter().copied(),
        commas.iter().copied(),
        stream,
        config,
    );

    stream.decrement_indent();
    stream.end_line();
    (&close_brace.expect("literal input close brace")).write(stream, config);
}

/// Formats a [`LiteralHintsItem`](wdl_ast::v1::LiteralHintsItem).
///
/// # Panics
///
/// This will panic if the provided `element` is not a valid WDL v1.x
/// literal hints item.
pub fn format_literal_hints_item(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("literal hints item children");

    let key = children.next().expect("literal hints item key");
    assert_eq!(key.element().kind(), SyntaxKind::Ident);
    (&key).write(stream, config);

    let colon = children.next().expect("literal hints item colon");
    assert_eq!(colon.element().kind(), SyntaxKind::Colon);
    (&colon).write(stream, config);
    stream.end_word();

    let value = children.next().expect("literal hints item value");
    (&value).write(stream, config);
}

/// Formats a [`LiteralHints`](wdl_ast::v1::LiteralHints).
///
/// # Panics
///
/// This will panic if the provided `element` is not a valid WDL v1.x
/// literal hints.
pub fn format_literal_hints(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("literal hints children");

    let hints_keyword = children.next().expect("literal hints keyword");
    assert_eq!(hints_keyword.element().kind(), SyntaxKind::HintsKeyword);
    (&hints_keyword).write(stream, config);
    stream.end_word();

    let open_brace = children.next().expect("literal hints open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    let mut items = Vec::new();
    let mut commas = Vec::new();
    let mut close_brace = None;

    for child in children {
        match child.element().kind() {
            SyntaxKind::LiteralHintsItemNode => items.push(child),
            SyntaxKind::Comma => commas.push(child),
            SyntaxKind::CloseBrace => close_brace = Some(child),
            _ => panic!("unexpected literal hints child"),
        }
    }

    write_comma_separated_items(
        items.iter().copied(),
        commas.iter().copied(),
        stream,
        config,
    );

    stream.decrement_indent();
    stream.end_line();
    (&close_brace.expect("literal hints close brace")).write(stream, config);
}

/// Formats a [`LiteralOutputItem`](wdl_ast::v1::LiteralOutputItem).
///
/// # Panics
///
/// This will panic if the provided `element` is not a valid WDL v1.x
/// literal output item.
pub fn format_literal_output_item(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("literal output item children");

    for child in children.by_ref() {
        if matches!(child.element().kind(), SyntaxKind::Ident | SyntaxKind::Dot) {
            (&child).write(stream, config);
        } else {
            assert_eq!(child.element().kind(), SyntaxKind::Colon);
            (&child).write(stream, config);
            stream.end_word();
            break;
        }
    }

    let value = children.next().expect("literal output item value");
    (&value).write(stream, config);
}

/// Formats a [`LiteralOutput`](wdl_ast::v1::LiteralOutput).
///
/// # Panics
///
/// This will panic if the provided `element` is not a valid WDL v1.x
/// literal output.
pub fn format_literal_output(
    element: &FormatElement,
    stream: &mut TokenStream<PreToken>,
    config: &Config,
) {
    let mut children = element.children().expect("literal output children");

    let output_keyword = children.next().expect("literal output keyword");
    assert_eq!(output_keyword.element().kind(), SyntaxKind::OutputKeyword);
    (&output_keyword).write(stream, config);
    stream.end_word();

    let open_brace = children.next().expect("literal output open brace");
    assert_eq!(open_brace.element().kind(), SyntaxKind::OpenBrace);
    (&open_brace).write(stream, config);
    stream.increment_indent();
    stream.end_line();

    let mut items = Vec::new();
    let mut commas = Vec::new();
    let mut close_brace = None;

    for child in children {
        match child.element().kind() {
            SyntaxKind::LiteralOutputItemNode => items.push(child),
            SyntaxKind::Comma => commas.push(child),
            SyntaxKind::CloseBrace => close_brace = Some(child),
            _ => panic!("unexpected literal output child"),
        }
    }

    write_comma_separated_items(
        items.iter().copied(),
        commas.iter().copied(),
        stream,
        config,
    );

    stream.decrement_indent();
    stream.end_line();
    (&close_brace.expect("literal output close brace")).write(stream, config);
}
