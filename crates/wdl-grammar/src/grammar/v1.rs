//! Module for the V1 grammar functions.

use std::borrow::Cow;

use logos::Logos as _;

use super::macros::expected;
use super::macros::expected_fn;
use crate::Diagnostic;
use crate::Span;
use crate::SupportedVersion;
use crate::grammar::macros::expected_in;
use crate::lexer::TokenSet;
use crate::lexer::v1::BraceCommandToken;
use crate::lexer::v1::DQStringToken;
use crate::lexer::v1::HeredocToken;
use crate::lexer::v1::SQStringToken;
use crate::lexer::v1::SymbolicModulePathToken;
use crate::lexer::v1::Token;
use crate::parser;
use crate::parser::CompletedMarker;
use crate::parser::Event;
use crate::parser::Interpolator;
use crate::parser::Marker;
use crate::parser::ParseDiagnostic;
use crate::parser::ParserToken;
use crate::parser::Peek2;
use crate::parser::unterminated_braced_command;
use crate::parser::unterminated_heredoc;
use crate::parser::unterminated_string;
use crate::tree::SyntaxKind;
use crate::version::V1;

/// The parser type for the V1 grammar.
pub type Parser<'a> = parser::Parser<'a, Token>;

/// The expected set of tokens at the top-level of a WDL document.
const TOP_EXPECTED_SET: TokenSet = TokenSet::new(&[
    Token::ImportKeyword as u8,
    Token::StructKeyword as u8,
    Token::EnumKeyword as u8,
    Token::TaskKeyword as u8,
    Token::WorkflowKeyword as u8,
]);

/// The names of the expected top-level items.
const TOP_EXPECTED_NAMES: &[&str] = &[
    "import statement",
    "struct definition",
    "enum definition",
    "task definition",
    "workflow definition",
];

/// The recovery set for top-level.
const TOP_RECOVERY_SET: TokenSet = TOP_EXPECTED_SET;

/// The expected set of tokens for root section.
pub const ROOT_SECTION_KEYWORDS: TokenSet =
    TOP_RECOVERY_SET.union(TokenSet::new(&[Token::VersionKeyword as u8]));

/// A set of tokens for primitive types.
const PRIMITIVE_TYPE_SET: TokenSet = TokenSet::new(&[
    Token::BooleanTypeKeyword as u8,
    Token::IntTypeKeyword as u8,
    Token::FloatTypeKeyword as u8,
    Token::StringTypeKeyword as u8,
    Token::FileTypeKeyword as u8,
    Token::DirectoryTypeKeyword as u8,
]);

/// A set of tokens for all types.
const TYPE_EXPECTED_SET: TokenSet = PRIMITIVE_TYPE_SET.union(TokenSet::new(&[
    Token::MapTypeKeyword as u8,
    Token::ArrayTypeKeyword as u8,
    Token::PairTypeKeyword as u8,
    Token::ObjectTypeKeyword as u8,
    Token::Ident as u8,
]));

/// A set of keywords introduced in WDL 1.4 that may still name a user-defined
/// type (or otherwise appear where only a plain identifier is accepted) in
/// documents of earlier versions.
///
/// These are accepted wherever a type name is expected; [`ident`] reports a
/// diagnostic when such a keyword is used as an identifier in WDL 1.4+.
const VERSIONED_KEYWORD_IDENT_SET: TokenSet =
    TokenSet::new(&[Token::FromKeyword as u8, Token::ValidationKeyword as u8]);

/// The recovery set for struct items.
const STRUCT_ITEM_RECOVERY_SET: TokenSet = TYPE_EXPECTED_SET.union(TokenSet::new(&[
    Token::MetaKeyword as u8,
    Token::ParameterMetaKeyword as u8,
    Token::CloseBrace as u8,
]));

/// The expected set of tokens for struct sections.
pub const STRUCT_SECTION_KEYWORDS: TokenSet = TYPE_EXPECTED_SET
    .union(TokenSet::new(&[
        Token::MetaKeyword as u8,
        Token::ParameterMetaKeyword as u8,
    ]))
    .without(TokenSet::new(&[Token::Ident as u8]));

/// The recovery set for enum sections.
const ENUM_SECTION_RECOVERY_SET: TokenSet =
    TokenSet::new(&[Token::Ident as u8, Token::CloseBrace as u8]);

/// The recovery set for input items.
const INPUT_ITEM_RECOVERY_SET: TokenSet = TYPE_EXPECTED_SET.union(TokenSet::new(&[
    Token::ValidationKeyword as u8,
    Token::CloseBrace as u8,
]));

/// The recovery set for output items.
const OUTPUT_ITEM_RECOVERY_SET: TokenSet = TYPE_EXPECTED_SET.union(TokenSet::new(&[
    Token::ValidationKeyword as u8,
    Token::CloseBrace as u8,
]));

/// The recovery set for validation clauses.
///
/// As both the condition and the message of a validation clause are
/// expressions, we recover only at the next comma.
const VALIDATION_CLAUSE_RECOVERY_SET: TokenSet =
    TokenSet::new(&[Token::Comma as u8, Token::CloseBrace as u8]);

/// The recovery set for runtime items.
const RUNTIME_ITEM_RECOVERY_SET: TokenSet =
    ANY_IDENT.union(TokenSet::new(&[Token::CloseBrace as u8]));

/// The recovery set for requirements items.
const REQUIREMENTS_ITEM_RECOVERY_SET: TokenSet =
    ANY_IDENT.union(TokenSet::new(&[Token::CloseBrace as u8]));

/// The recovery set for hints items.
const HINTS_ITEM_RECOVERY_SET: TokenSet =
    ANY_IDENT.union(TokenSet::new(&[Token::CloseBrace as u8]));

/// The recovery set for the braced member-selection clause of a symbolic
/// import.
const IMPORT_MEMBER_RECOVERY_SET: TokenSet =
    TokenSet::new(&[Token::Ident as u8, Token::CloseBrace as u8]);

/// Tokens that terminate the braced member-selection clause of a symbolic
/// import in addition to `CloseBrace`. `FromKeyword` is the form-3
/// separator that immediately follows the brace group, so we treat its
/// appearance after a parsed member as a missing-`}` signal rather than
/// as another member.
const IMPORT_MEMBER_TERMINATION_SET: TokenSet = TokenSet::new(&[Token::FromKeyword as u8]);

/// The recovery set for literal input items.
const LITERAL_INPUT_ITEM_RECOVERY_SET: TokenSet =
    ANY_IDENT.union(TokenSet::new(&[Token::CloseBrace as u8]));

/// The recovery set for literal output items.
const LITERAL_OUTPUT_ITEM_RECOVERY_SET: TokenSet =
    ANY_IDENT.union(TokenSet::new(&[Token::CloseBrace as u8]));

/// The expected names of items in a struct definition.
const STRUCT_ITEM_EXPECTED_NAMES: &[&str] = &[
    "metadata section",
    "parameter metadata section",
    "struct member declaration",
];

/// The expected set of tokens in a task definition.
pub const TASK_ITEM_EXPECTED_SET: TokenSet = TYPE_EXPECTED_SET.union(TokenSet::new(&[
    Token::InputKeyword as u8,
    Token::CommandKeyword as u8,
    Token::OutputKeyword as u8,
    Token::RequirementsKeyword as u8,
    Token::HintsKeyword as u8,
    Token::RuntimeKeyword as u8,
    Token::MetaKeyword as u8,
    Token::ParameterMetaKeyword as u8,
]));

/// The expected names of items in a task definition.
const TASK_ITEM_EXPECTED_NAMES: &[&str] = &[
    "input section",
    "command section",
    "output section",
    "runtime section",
    "metadata section",
    "parameter metadata section",
    "private declaration",
];

/// The recovery set for task items.
const TASK_ITEM_RECOVERY_SET: TokenSet =
    TASK_ITEM_EXPECTED_SET.union(TokenSet::new(&[Token::CloseBrace as u8]));

/// The expected set of tokens in a workflow definition.
pub const WORKFLOW_ITEM_EXPECTED_SET: TokenSet = TYPE_EXPECTED_SET.union(TokenSet::new(&[
    Token::InputKeyword as u8,
    Token::OutputKeyword as u8,
    Token::MetaKeyword as u8,
    Token::ParameterMetaKeyword as u8,
    Token::HintsKeyword as u8,
    Token::IfKeyword as u8,
    Token::ScatterKeyword as u8,
    Token::CallKeyword as u8,
]));

/// The expected names of items in a workflow definition.
const WORKFLOW_ITEM_EXPECTED_NAMES: &[&str] = &[
    "input section",
    "output section",
    "runtime section",
    "metadata section",
    "parameter metadata section",
    "conditional statement",
    "scatter statement",
    "call statement",
    "private declaration",
];

/// The recovery set of tokens in a workflow definition.
const WORKFLOW_ITEM_RECOVERY_SET: TokenSet =
    WORKFLOW_ITEM_EXPECTED_SET.union(TokenSet::new(&[Token::CloseBrace as u8]));

/// The recovery set for workflow statements.
const WORKFLOW_STATEMENT_RECOVERY_SET: TokenSet = TokenSet::new(&[
    Token::IfKeyword as u8,
    Token::CallKeyword as u8,
    Token::ScatterKeyword as u8,
    Token::CloseBrace as u8,
]);

/// The expected set of tokens for nested workflow statements.
pub const NESTED_WORKFLOW_STATEMENT_KEYWORDS: TokenSet = TYPE_EXPECTED_SET
    .without(TokenSet::new(&[Token::Ident as u8]))
    .union(WORKFLOW_STATEMENT_RECOVERY_SET)
    .without(TokenSet::new(&[Token::CloseBrace as u8]));

/// The recovery set for input items in a call statement.
const CALL_INPUT_ITEM_RECOVERY_SET: TokenSet = ANY_IDENT.union(TokenSet::new(&[
    Token::Comma as u8,
    Token::CloseBrace as u8,
]));

/// The expected token set for metadata values.
const METADATA_VALUE_EXPECTED_SET: TokenSet = TokenSet::new(&[
    Token::Minus as u8,
    Token::Integer as u8,
    Token::Float as u8,
    Token::SingleQuote as u8,
    Token::DoubleQuote as u8,
    Token::OpenHeredoc as u8,
    Token::TrueKeyword as u8,
    Token::FalseKeyword as u8,
    Token::OpenBrace as u8,
    Token::OpenBracket as u8,
]);

/// The expected names of metadata values.
const METADATA_VALUE_EXPECTED_NAMES: &[&str] = &[
    "number",
    "string",
    "boolean",
    "metadata object",
    "metadata array",
    "null",
];

/// The recovery set of tokens in a metadata section.
const METADATA_SECTION_RECOVERY_SET: TokenSet =
    ANY_IDENT.union(TokenSet::new(&[Token::CloseBrace as u8]));

/// The recovery set of tokens in a metadata object.
const METADATA_OBJECT_RECOVERY_SET: TokenSet =
    METADATA_SECTION_RECOVERY_SET.union(TokenSet::new(&[
        Token::Comma as u8,
        Token::CloseBrace as u8,
    ]));

/// The recovery set of tokens in a metadata array.
const METADATA_ARRAY_RECOVERY_SET: TokenSet = METADATA_VALUE_EXPECTED_SET.union(TokenSet::new(&[
    Token::Comma as u8,
    Token::CloseBracket as u8,
]));

/// The expected names of a workflow hints value.
const WORKFLOW_HINT_VALUE_EXPECTED_NAMES: &[&str] = &[
    "number",
    "string",
    "boolean",
    "literal object",
    "literal array",
];

/// The recovery set of tokens in a workflow hints literal object (same as
/// metadata objects).
const WORKFLOW_HINTS_OBJECT_RECOVERY_SET: TokenSet = METADATA_OBJECT_RECOVERY_SET;

/// The recovery set of tokens in a workflow hints literal array (same as
/// metadata arrays).
const WORKFLOW_HINTS_ARRAY_RECOVERY_SET: TokenSet = METADATA_ARRAY_RECOVERY_SET;

/// A token set for expression atoms.
const ATOM_EXPECTED_SET: TokenSet = ANY_IDENT.union(TokenSet::new(&[
    Token::Integer as u8,
    Token::Float as u8,
    Token::TrueKeyword as u8,
    Token::FalseKeyword as u8,
    Token::SingleQuote as u8,
    Token::DoubleQuote as u8,
    Token::OpenHeredoc as u8,
    Token::OpenBracket as u8,
    Token::OpenBrace as u8,
    Token::OpenParen as u8,
    Token::ObjectKeyword as u8,
    Token::IfKeyword as u8,
    Token::NoneKeyword as u8,
    Token::HintsKeyword as u8,
    Token::InputKeyword as u8,
    Token::OutputKeyword as u8,
]));

/// A token set for prefix operators.
///
/// This intentionally excludes open parenthesis for grouping expressions as it
/// is handled during parsing of atoms due to the ambiguity with pair literals.
const PREFIX_OPERATOR_EXPECTED_SET: TokenSet =
    TokenSet::new(&[Token::Exclamation as u8, Token::Minus as u8]);

/// A token set for infix operators.
const INFIX_OPERATOR_EXPECTED_SET: TokenSet = TokenSet::new(&[
    Token::LogicalOr as u8,
    Token::LogicalAnd as u8,
    Token::Plus as u8,
    Token::Minus as u8,
    Token::Asterisk as u8,
    Token::Exponentiation as u8,
    Token::Slash as u8,
    Token::Percent as u8,
    Token::Equal as u8,
    Token::NotEqual as u8,
    Token::Less as u8,
    Token::LessEqual as u8,
    Token::Greater as u8,
    Token::GreaterEqual as u8,
]);

/// A token set for postfix operators.
const POSTFIX_OPERATOR_EXPECTED_SET: TokenSet = TokenSet::new(&[
    Token::OpenParen as u8,
    Token::OpenBracket as u8,
    Token::Dot as u8,
    Token::Exclamation as u8,
]);

/// A token set used to recover to the next expression.
const EXPR_RECOVERY_SET: TokenSet = ATOM_EXPECTED_SET.union(PREFIX_OPERATOR_EXPECTED_SET);

/// A token set for map item recovery.
///
/// As the key and value in a map are both expressions, we recover
/// only at the next comma.
const MAP_RECOVERY_SET: TokenSet = TokenSet::new(&[Token::Comma as u8, Token::CloseBrace as u8]);

/// A token set for literal struct item recovery.
///
/// As both the key and value in a literal struct may be an identifier,
/// we recover only at the next comma.
const LITERAL_OBJECT_RECOVERY_SET: TokenSet =
    TokenSet::new(&[Token::Comma as u8, Token::CloseBrace as u8]);

/// Represents *any* identifier, including reserved keywords.
const ANY_IDENT: TokenSet = TokenSet::new(&[
    Token::Ident as u8,
    Token::ArrayTypeKeyword as u8,
    Token::BooleanTypeKeyword as u8,
    Token::DirectoryTypeKeyword as u8,
    Token::FileTypeKeyword as u8,
    Token::FloatTypeKeyword as u8,
    Token::IntTypeKeyword as u8,
    Token::MapTypeKeyword as u8,
    Token::ObjectTypeKeyword as u8,
    Token::PairTypeKeyword as u8,
    Token::StringTypeKeyword as u8,
    Token::AfterKeyword as u8,
    Token::AliasKeyword as u8,
    Token::AsKeyword as u8,
    Token::CallKeyword as u8,
    Token::CommandKeyword as u8,
    Token::ElseKeyword as u8,
    Token::EnumKeyword as u8,
    Token::EnvKeyword as u8,
    Token::FalseKeyword as u8,
    Token::FromKeyword as u8,
    Token::HintsKeyword as u8,
    Token::IfKeyword as u8,
    Token::InKeyword as u8,
    Token::ImportKeyword as u8,
    Token::InputKeyword as u8,
    Token::MetaKeyword as u8,
    Token::NoneKeyword as u8,
    Token::NullKeyword as u8,
    Token::ObjectKeyword as u8,
    Token::OutputKeyword as u8,
    Token::ParameterMetaKeyword as u8,
    Token::RequirementsKeyword as u8,
    Token::RuntimeKeyword as u8,
    Token::ScatterKeyword as u8,
    Token::StructKeyword as u8,
    Token::TaskKeyword as u8,
    Token::ThenKeyword as u8,
    Token::TrueKeyword as u8,
    Token::ValidationKeyword as u8,
    Token::VersionKeyword as u8,
    Token::WorkflowKeyword as u8,
]);

/// Parses matching braces given a callback to parse the interior delimited
/// items.
///
/// Accepts an optional `termination` token set; tokens in the set end the
/// item loop early, with [`Parser::consume_close_token`] synthesizing a
/// zero-width close brace.
macro_rules! braced_items {
    ($parser:ident, $marker:ident, $delimiter:expr_2021, $recovery:expr_2021, $cb:expr_2021) => {
        braced_items!(
            $parser,
            $marker,
            $delimiter,
            TokenSet::EMPTY,
            $recovery,
            $cb
        )
    };
    (
        $parser:ident,
        $marker:ident,
        $delimiter:expr_2021,
        $termination:expr_2021,
        $recovery:expr_2021,
        $cb:expr_2021
    ) => {
        if let Err(e) = $parser.matching_delimited(
            Token::OpenBrace,
            Token::CloseBrace,
            $delimiter,
            $termination,
            $recovery,
            $cb,
        ) {
            return Err(($marker, e));
        }
    };
}

/// Parses matching brackets given a callback to parse the interior delimited
/// items.
macro_rules! bracketed_items {
    ($parser:ident, $marker:ident, $delimiter:expr_2021, $recovery:expr_2021, $cb:expr_2021) => {
        bracketed_items!(
            $parser,
            $marker,
            $delimiter,
            TokenSet::EMPTY,
            $recovery,
            $cb
        )
    };
    (
        $parser:ident,
        $marker:ident,
        $delimiter:expr_2021,
        $termination:expr_2021,
        $recovery:expr_2021,
        $cb:expr_2021
    ) => {
        if let Err(e) = $parser.matching_delimited(
            Token::OpenBracket,
            Token::CloseBracket,
            $delimiter,
            $termination,
            $recovery,
            $cb,
        ) {
            return Err(($marker, e));
        }
    };
}

/// Parses matching parens given a callback to parse the interior delimited
/// items.
macro_rules! paren_items {
    ($parser:ident, $marker:ident, $delimiter:expr_2021, $recovery:expr_2021, $cb:expr_2021) => {
        paren_items!(
            $parser,
            $marker,
            $delimiter,
            TokenSet::EMPTY,
            $recovery,
            $cb
        )
    };
    (
        $parser:ident,
        $marker:ident,
        $delimiter:expr_2021,
        $termination:expr_2021,
        $recovery:expr_2021,
        $cb:expr_2021
    ) => {
        if let Err(e) = $parser.matching_delimited(
            Token::OpenParen,
            Token::CloseParen,
            $delimiter,
            $termination,
            $recovery,
            $cb,
        ) {
            return Err(($marker, e));
        }
    };
}

/// Parses matching brackets given a callback to parse the interior.
macro_rules! bracketed {
    ($parser:ident, $marker:ident, $cb:expr_2021) => {
        if let Err(e) = $parser.matching(Token::OpenBracket, Token::CloseBracket, false, $cb) {
            return Err(($marker, e));
        }
    };
}

/// Parses matching parenthesis given a callback to parse the interior.
macro_rules! paren {
    ($parser:ident, $marker:ident, $cb:expr_2021) => {
        if let Err(e) = $parser.matching(Token::OpenParen, Token::CloseParen, false, $cb) {
            return Err(($marker, e));
        }
    };
}

/// Parses an identifier.
macro_rules! ident {
    ($parser:ident, $marker:ident, $name:literal) => {
        if let Err(e) = ident($parser, $name) {
            return Err(($marker, e));
        }
    };
}

/// Parses the top-level items of a V1 document.
///
/// It is expected that the version statement has already been parsed.
pub fn items(parser: &mut Parser<'_>) {
    parser.push_recovery_set(TOP_RECOVERY_SET);

    while parser.peek().is_some() {
        let marker = parser.start();
        if let Err((marker, e)) = item(parser, marker) {
            parser.recover(e);
            marker.abandon(parser);
        }
    }

    parser.pop_recovery_set();

    // This call to `next` is important as `next` adds any remaining buffered
    // events
    assert!(parser.next().is_none(), "parser is not finished");
}

/// Parses a single top-level item in a WDL document.
fn item(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    match parser.peek() {
        Some((Token::ImportKeyword, _)) => import_statement(parser, marker),
        Some((Token::StructKeyword, _)) => struct_definition(parser, marker),
        Some((Token::EnumKeyword, _)) => enum_definition(parser, marker),
        Some((Token::TaskKeyword, _)) => task_definition(parser, marker),
        Some((Token::WorkflowKeyword, _)) => workflow_definition(parser, marker),
        found => Err((marker, parser.unexpected_many(TOP_EXPECTED_NAMES, found))),
    }
}

/// Returns `true` if `token` is a reserved keyword in the given WDL `version`.
fn is_reserved_keyword(token: Token, version: SupportedVersion) -> bool {
    match token {
        // WDL 1.0+
        Token::ArrayTypeKeyword
        | Token::BooleanTypeKeyword
        | Token::FileTypeKeyword
        | Token::FloatTypeKeyword
        | Token::IntTypeKeyword
        | Token::MapTypeKeyword
        | Token::NullKeyword
        | Token::ObjectTypeKeyword
        | Token::PairTypeKeyword
        | Token::StringTypeKeyword
        | Token::AliasKeyword
        | Token::AsKeyword
        | Token::CallKeyword
        | Token::CommandKeyword
        | Token::ElseKeyword
        | Token::FalseKeyword
        | Token::IfKeyword
        | Token::InKeyword
        | Token::ImportKeyword
        | Token::InputKeyword
        | Token::MetaKeyword
        | Token::ObjectKeyword
        | Token::OutputKeyword
        | Token::ParameterMetaKeyword
        | Token::RuntimeKeyword
        | Token::ScatterKeyword
        | Token::StructKeyword
        | Token::TaskKeyword
        | Token::ThenKeyword
        | Token::TrueKeyword
        | Token::WorkflowKeyword => version >= SupportedVersion::V1(V1::Zero),

        // WDL 1.1+
        Token::NoneKeyword | Token::AfterKeyword | Token::VersionKeyword => {
            version >= SupportedVersion::V1(V1::One)
        }

        // WDL 1.2+
        Token::DirectoryTypeKeyword
        | Token::HintsKeyword
        | Token::RequirementsKeyword
        | Token::EnvKeyword => version >= SupportedVersion::V1(V1::Two),

        // WDL 1.3+
        Token::EnumKeyword => version >= SupportedVersion::V1(V1::Three),

        // WDL 1.4+
        Token::FromKeyword | Token::ValidationKeyword => version >= SupportedVersion::V1(V1::Four),

        _ => false,
    }
}

/// Parses an identifier.
///
/// This also has special treatment for keywords, where they'll get a diagnostic
/// emitted, but allow the parser to continue.
fn ident(parser: &mut Parser<'_>, name: &str) -> Result<(), ParseDiagnostic> {
    match parser.peek() {
        Some((Token::Ident, _)) => {}
        found @ Some((token, _)) if ANY_IDENT.contains(token.into_raw()) => {
            if is_reserved_keyword(token, parser.version()) {
                let diagnostic = parser.unexpected(name, found);
                parser.diagnostic(diagnostic);
            }
        }
        found => {
            return Err(parser.unexpected(name, found));
        }
    }

    // Keywords as identifiers aren't hard errors
    let _ = parser.next();
    parser.update_last_token_kind(SyntaxKind::Ident);

    Ok(())
}

/// Parses an import statement.
///
/// Three forms are recognized.
///
/// 1. `import <source> [as <alias>] (alias <Old> as <New>)*` — the existing
///    import form. `<source>` is either a quoted URI or a symbolic module path.
///    `as <alias>` renames the pseudo-namespace through which the imported
///    tasks and workflows are accessed; `alias <Old> as <New>` renames an
///    imported struct or enum.
/// 2. `import * from <source>` — every task, workflow, and user-defined type
///    from `<source>` is brought into the importing document's scope.
/// 3. `import { <member> [as <Name>], ... } from <source>` — only the listed
///    items are brought into scope. A per-member `as <Name>` renames the
///    selected item locally.
///
/// Forms 2 and 3 do not accept a trailing `as <alias>` or `alias` clause.
fn import_statement(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::ImportKeyword);

    let has_selection = match parser.peek_non_trivia() {
        Some((Ok(Token::Asterisk), _)) => {
            parser.require(Token::Asterisk);
            true
        }
        Some((Ok(Token::OpenBrace), _)) => {
            let inner = parser.start();
            if let Err((inner, e)) = import_members(parser, inner) {
                inner.abandon(parser);
                return Err((marker, e));
            }
            true
        }
        _ => false,
    };

    if has_selection {
        expected!(parser, marker, Token::FromKeyword);
    }

    // Parse the import source, which is either a quoted string or a symbolic
    // module path.
    match parser.peek_non_trivia() {
        Some((Ok(Token::SingleQuote | Token::DoubleQuote | Token::OpenHeredoc), _)) => {
            expected_fn!(parser, marker, string);
        }
        Some((Ok(token), _))
            if token == Token::Ident
                || (ANY_IDENT.contains(token.into_raw())
                    && !is_reserved_keyword(token, parser.version())) =>
        {
            let inner = parser.start_raw();
            if let Err((inner, e)) = symbolic_module_path(parser, inner) {
                inner.abandon(parser);
                return Err((marker, e));
            }
        }
        Some((Err(()), _)) => {
            let inner = parser.start_raw();
            if let Err((inner, e)) = symbolic_module_path(parser, inner) {
                inner.abandon(parser);
                return Err((marker, e));
            }
        }
        found => {
            let expected = if has_selection {
                &["string", "identifier"][..]
            } else {
                &["string", "identifier", "`*`", "`{`"][..]
            };
            return Err((
                marker,
                parser.unexpected_many(expected, found.and_then(|(r, s)| r.ok().map(|t| (t, s)))),
            ));
        }
    }

    // Form 1 suffix: optional `as <alias>` and zero-or-more `alias` clauses.
    // Forms 2 and 3 do not accept either.
    if !has_selection {
        if parser.next_if(Token::AsKeyword).is_some() {
            ident!(parser, marker, "import namespace");
        }

        while let Some((Token::AliasKeyword, _)) = parser.peek() {
            expected_fn!(parser, marker, import_alias);
        }
    }

    marker.complete(parser, SyntaxKind::ImportStatementNode);
    Ok(())
}

/// Parses the braced member-selection clause `{ <m>, ... }`.
fn import_members(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    braced_items!(
        parser,
        marker,
        Some(Token::Comma),
        IMPORT_MEMBER_TERMINATION_SET,
        IMPORT_MEMBER_RECOVERY_SET,
        import_member
    );

    marker.complete(parser, SyntaxKind::ImportMembersNode);
    Ok(())
}

/// Parses one member entry inside the braced group.
///
/// An entry is a single identifier optionally followed by `as <ident>` to
/// rename it locally.
fn import_member(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_in!(parser, marker, ANY_IDENT, "selected member");
    parser.update_last_token_kind(SyntaxKind::Ident);

    if parser.next_if(Token::AsKeyword).is_some() {
        expected_in!(parser, marker, ANY_IDENT, "member alias");
        parser.update_last_token_kind(SyntaxKind::Ident);
    }

    marker.complete(parser, SyntaxKind::ImportMemberNode);
    Ok(())
}

/// Creates a diagnostic for disallowed whitespace or comments inside a
/// symbolic module path.
fn symbolic_path_trivia_error(source: &str, span: Span) -> ParseDiagnostic {
    let has_comment = source.contains('#');
    let has_whitespace = source.chars().any(char::is_whitespace);

    let (kind, label) = match (has_whitespace, has_comment) {
        (true, true) => (
            "whitespace and comments are",
            "unexpected whitespace or comment in symbolic module path",
        ),
        (false, true) => ("comments are", "unexpected comment in symbolic module path"),
        _ => (
            "whitespace is",
            "unexpected whitespace in symbolic module path",
        ),
    };

    Diagnostic::error(format!("{kind} not allowed inside a symbolic module path"))
        .with_label(label, span)
        .into()
}

/// Creates a diagnostic for an invalid symbolic module path component.
fn invalid_symbolic_path_component(text: &str, span: Span) -> ParseDiagnostic {
    // Escape control characters (e.g. NUL bytes) so diagnostic output stays
    // readable.
    let display: Cow<'_, str> = if text.chars().any(char::is_control) {
        Cow::Owned(text.escape_debug().to_string())
    } else {
        Cow::Borrowed(text)
    };

    Diagnostic::error(format!(
        "invalid symbolic module path component `{display}`: must be a valid WDL identifier"
    ))
    .with_label("not a valid WDL identifier", span)
    .into()
}

/// Classification of a raw [`SymbolicModulePathToken::Component`] slice.
enum SymbolicPathComponentKind {
    /// A valid WDL identifier (or a keyword permitted in this WDL version).
    Valid,
    /// A keyword reserved in this WDL version (emits a soft diagnostic).
    ReservedKeyword(Token),
    /// Not a single WDL identifier token (e.g. `csv-kit`, `..`, `_foo`, `\0`).
    Invalid,
}

/// Classifies a contiguous non-trivia, non-`/` path component against the WDL
/// identifier rules for `version`.
fn classify_symbolic_path_component(
    text: &str,
    version: SupportedVersion,
) -> SymbolicPathComponentKind {
    // Re-lexing with `Token` ensures we accept a component only when the entire
    // run is a single identifier or keyword token, staying consistent with
    // `ident()`.
    let mut lex = Token::lexer(text);
    if let Some(Ok(tok)) = lex.next()
        && lex.next().is_none()
        && ANY_IDENT.contains(tok.into_raw())
    {
        if is_reserved_keyword(tok, version) {
            SymbolicPathComponentKind::ReservedKeyword(tok)
        } else {
            SymbolicPathComponentKind::Valid
        }
    } else {
        SymbolicPathComponentKind::Invalid
    }
}

/// Result of parsing a single component inside
/// [`interpolate_symbolic_module_path`].
enum ComponentStep {
    /// A component was emitted; holds its byte end offset.
    Parsed(usize),
    /// Whitespace or a comment appeared next (left unconsumed in the lexer).
    Trivia,
    /// End of input was reached.
    Eof,
    /// A hard error occurred while parsing the component.
    Error(ParseDiagnostic),
}

/// Parses a single component from the symbolic module path sub-lexer.
fn parse_symbolic_path_component(
    interpolator: &mut Interpolator<'_, SymbolicModulePathToken>,
    name: &str,
) -> ComponentStep {
    match interpolator.peek() {
        Some((Ok(SymbolicModulePathToken::Component), span)) => {
            interpolator.next();
            let text = interpolator.source(span);
            match classify_symbolic_path_component(text, interpolator.version()) {
                SymbolicPathComponentKind::Valid => {
                    interpolator.event(Event::Token {
                        kind: SyntaxKind::Ident,
                        span,
                    });
                    ComponentStep::Parsed(span.end())
                }
                // Reserved keywords emit a soft diagnostic (matching `ident()`)
                // while still emitting `SyntaxKind::Ident` so the rest of the
                // path and statement can continue parsing.
                SymbolicPathComponentKind::ReservedKeyword(tok) => {
                    interpolator.diagnostic(
                        Diagnostic::error(format!("expected {name}, but found {}", tok.describe()))
                            .with_label(format!("unexpected {}", tok.describe()), span)
                            .into(),
                    );
                    interpolator.event(Event::Token {
                        kind: SyntaxKind::Ident,
                        span,
                    });
                    ComponentStep::Parsed(span.end())
                }
                // Consume the invalid run into `SyntaxKind::Unknown` to keep
                // CST source coverage lossless and prevent `recover()` from
                // emitting a duplicate unknown-token diagnostic.
                SymbolicPathComponentKind::Invalid => {
                    interpolator.event(Event::Token {
                        kind: SyntaxKind::Unknown,
                        span,
                    });
                    ComponentStep::Error(invalid_symbolic_path_component(text, span))
                }
            }
        }
        // Empty component (e.g. `openwdl//csvkit`): leave the second `/`
        // unconsumed so top-level recovery handles the rest of the line.
        Some((Ok(SymbolicModulePathToken::Slash), span)) => ComponentStep::Error(
            Diagnostic::error(format!("expected {name}, but found `/`"))
                .with_label("unexpected `/`", span)
                .into(),
        ),
        // Leave trivia unconsumed so `Whitespace`/`Comment` tokens never enter
        // `SymbolicModulePathNode`.
        Some((Ok(SymbolicModulePathToken::Whitespace | SymbolicModulePathToken::Comment), _)) => {
            ComponentStep::Trivia
        }
        None => ComponentStep::Eof,
        Some((Err(()), _)) => unreachable!("SymbolicModulePathToken is exhaustive"),
    }
}

/// Outcome of lexing a symbolic module path via [`SymbolicModulePathToken`].
enum SymbolicPathOutcome {
    /// One or more components parsed; holds the byte end offset of the last
    /// component.
    Complete(usize),
    /// A `/` was consumed and immediately followed by whitespace or a comment
    /// (left unconsumed in the lexer).
    TrailingSlashBeforeTrivia(Span),
    /// A `/` was consumed at the end of input.
    TrailingSlashAtEof,
    /// A hard error occurred while parsing a component.
    Error(ParseDiagnostic),
}

/// Interpolates a contiguous symbolic module path using
/// [`SymbolicModulePathToken`].
fn interpolate_symbolic_module_path(
    mut interpolator: Interpolator<'_, SymbolicModulePathToken>,
) -> (Parser<'_>, SymbolicPathOutcome) {
    let mut last_end =
        match parse_symbolic_path_component(&mut interpolator, "symbolic module path") {
            ComponentStep::Parsed(end) => end,
            ComponentStep::Error(diag) => {
                return (interpolator.into_parser(), SymbolicPathOutcome::Error(diag));
            }
            ComponentStep::Trivia | ComponentStep::Eof => {
                unreachable!("import_statement verifies a non-trivia source before parsing path")
            }
        };

    while let Some((Ok(SymbolicModulePathToken::Slash), slash_span)) = interpolator.peek() {
        interpolator.next();
        interpolator.event(Event::Token {
            kind: SyntaxKind::Slash,
            span: slash_span,
        });

        match parse_symbolic_path_component(&mut interpolator, "symbolic module path component") {
            ComponentStep::Parsed(end) => last_end = end,
            ComponentStep::Trivia => {
                return (
                    interpolator.into_parser(),
                    SymbolicPathOutcome::TrailingSlashBeforeTrivia(slash_span),
                );
            }
            ComponentStep::Eof => {
                return (
                    interpolator.into_parser(),
                    SymbolicPathOutcome::TrailingSlashAtEof,
                );
            }
            ComponentStep::Error(diag) => {
                return (interpolator.into_parser(), SymbolicPathOutcome::Error(diag));
            }
        }
    }

    (
        interpolator.into_parser(),
        SymbolicPathOutcome::Complete(last_end),
    )
}

/// Produces the diagnostic for a `/` immediately followed by trivia in a
/// symbolic module path, distinguishing a genuine trailing `/` before the next
/// clause or declaration from disallowed whitespace/comments inside the path.
fn trailing_slash_error(parser: &mut Parser<'_>, slash_span: Span) -> ParseDiagnostic {
    match parser.peek_non_trivia() {
        None => parser.unexpected("symbolic module path component", None),
        Some((Ok(tok @ (Token::AsKeyword | Token::AliasKeyword)), span)) => {
            parser.unexpected("symbolic module path component", Some((tok, span)))
        }
        Some((Ok(tok), next_span)) if TOP_RECOVERY_SET.contains(tok.into_raw()) => {
            let gap = Span::new(slash_span.end(), next_span.start() - slash_span.end());
            let is_new_line = parser.source(gap).contains(['\n', '\r']);
            let is_same_line_decl = !is_new_line && starts_same_line_top_item(parser, tok);

            if is_new_line || is_same_line_decl {
                parser.unexpected("symbolic module path component", Some((tok, next_span)))
            } else {
                // Same-line dangling keyword (e.g. `import openwdl/
                // task\nworkflow ok {}`): consume it so top-level recovery
                // stops at the next real declaration.
                let _ = parser.next();
                symbolic_path_trivia_error(parser.source(gap), gap)
            }
        }
        Some((_, next_span)) => {
            let gap = Span::new(slash_span.end(), next_span.start() - slash_span.end());
            symbolic_path_trivia_error(parser.source(gap), gap)
        }
    }
}

/// Returns whether a peeked top-level keyword is followed on the same line by
/// the start of a real declaration (e.g. `task ok` or `import "foo.wdl"`).
fn starts_same_line_top_item(parser: &mut Parser<'_>, tok: Token) -> bool {
    let Some(Peek2 {
        first: (_, first_span),
        second: (second_tok, second_span),
    }) = parser.peek2()
    else {
        return false;
    };

    let between = Span::new(first_span.end(), second_span.start() - first_span.end());
    if parser.source(between).contains(['\n', '\r']) {
        return false;
    }

    second_tok == Token::Ident
        || (tok == Token::ImportKeyword
            && matches!(
                second_tok,
                Token::SingleQuote
                    | Token::DoubleQuote
                    | Token::OpenHeredoc
                    | Token::Asterisk
                    | Token::OpenBrace
            ))
}

/// Parses the module path of a symbolic import.
///
/// Per WDL 1.4, a symbolic module path is a contiguous sequence of one or more
/// valid WDL identifiers separated by `/` with no internal whitespace or
/// comments.
fn symbolic_module_path(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    match parser.interpolate(interpolate_symbolic_module_path) {
        SymbolicPathOutcome::Complete(last_end) => {
            // Check for a spaced `/` (e.g. `import openwdl / csvkit`) before
            // completing the node. `peek_non_trivia()` buffers trailing trivia
            // without writing to `events`, so completing after this check keeps
            // trailing trivia outside `SymbolicModulePathNode`, while returning
            // `Err` abandons the path marker cleanly with no orphaned node.
            if let Some((Ok(Token::Slash), slash_span)) = parser.peek_non_trivia() {
                let gap = Span::new(last_end, slash_span.start() - last_end);
                let diagnostic = symbolic_path_trivia_error(parser.source(gap), gap);
                return Err((marker, diagnostic));
            }

            marker.complete(parser, SyntaxKind::SymbolicModulePathNode);
            Ok(())
        }
        SymbolicPathOutcome::TrailingSlashBeforeTrivia(slash_span) => {
            Err((marker, trailing_slash_error(parser, slash_span)))
        }
        SymbolicPathOutcome::TrailingSlashAtEof => Err((
            marker,
            parser.unexpected("symbolic module path component", None),
        )),
        SymbolicPathOutcome::Error(diagnostic) => Err((marker, diagnostic)),
    }
}

/// Parses an import alias.
fn import_alias(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::AliasKeyword);
    ident!(parser, marker, "source type name");
    expected!(parser, marker, Token::AsKeyword);
    ident!(parser, marker, "target type name");
    marker.complete(parser, SyntaxKind::ImportAliasNode);
    Ok(())
}

/// Parses a struct definition.
fn struct_definition(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::StructKeyword);
    ident!(parser, marker, "struct name");
    braced_items!(parser, marker, None, STRUCT_ITEM_RECOVERY_SET, struct_item);
    marker.complete(parser, SyntaxKind::StructDefinitionNode);
    Ok(())
}

/// Parses an item in a struct definition.
fn struct_item(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    match parser.peek() {
        Some((Token::MetaKeyword, _)) => metadata_section(parser, marker),
        Some((Token::ParameterMetaKeyword, _)) => parameter_metadata_section(parser, marker),
        Some((t, _)) if starts_type(t) => struct_member_decl(parser, marker),
        found => Err((
            marker,
            parser.unexpected_many(STRUCT_ITEM_EXPECTED_NAMES, found),
        )),
    }
}

/// Parses a struct member declaration.
fn struct_member_decl(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_fn!(parser, marker, ty);
    ident!(parser, marker, "struct member name");
    parser.update_last_token_kind(SyntaxKind::Ident);
    marker.complete(parser, SyntaxKind::UnboundDeclNode);
    Ok(())
}

/// Parses an enum definition.
fn enum_definition(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::EnumKeyword);
    ident!(parser, marker, "enum name");

    // Optional type parameter, i.e., `[<type>]`.
    if parser.peek().map(|(t, _)| t) == Some(Token::OpenBracket) {
        let optional_type_marker = parser.start();
        match parser.matching(
            Token::OpenBracket,
            Token::CloseBracket,
            false,
            |parser, _| {
                let ty_marker = parser.start();
                ty(parser, ty_marker).map_err(|(ty_marker, diagnostic)| {
                    ty_marker.abandon(parser);
                    diagnostic
                })
            },
        ) {
            Ok(_) => {
                optional_type_marker.complete(parser, SyntaxKind::EnumTypeParameterNode);
            }
            Err(e) => {
                optional_type_marker.abandon(parser);
                return Err((marker, e));
            }
        }
    }

    braced_items!(
        parser,
        marker,
        Some(Token::Comma),
        ENUM_SECTION_RECOVERY_SET,
        enum_choice
    );

    marker.complete(parser, SyntaxKind::EnumDefinitionNode);
    Ok(())
}

/// Parses a choice in an enum definition.
fn enum_choice(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    ident!(parser, marker, "enum choice name");

    // Optional value, i.e., `= <expr>`.
    if parser.peek().map(|(t, _)| t) == Some(Token::Assignment) {
        parser.require(Token::Assignment);
        let expr_marker = parser.start();
        if let Err((expr_marker, diagnostic)) = expr(parser, expr_marker) {
            expr_marker.abandon(parser);
            return Err((marker, diagnostic));
        }
    }

    marker.complete(parser, SyntaxKind::EnumChoiceNode);
    Ok(())
}

/// Parses a task definition.
fn task_definition(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::TaskKeyword);
    ident!(parser, marker, "task name");
    braced_items!(parser, marker, None, TASK_ITEM_RECOVERY_SET, task_item);
    marker.complete(parser, SyntaxKind::TaskDefinitionNode);
    Ok(())
}

/// Parses a workflow definition.
fn workflow_definition(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::WorkflowKeyword);
    ident!(parser, marker, "workflow name");
    braced_items!(
        parser,
        marker,
        None,
        WORKFLOW_ITEM_RECOVERY_SET,
        workflow_item
    );
    marker.complete(parser, SyntaxKind::WorkflowDefinitionNode);
    Ok(())
}

/// Determines if the given token may start a type.
fn starts_type(token: Token) -> bool {
    TYPE_EXPECTED_SET.contains(token.into_raw())
        || VERSIONED_KEYWORD_IDENT_SET.contains(token.into_raw())
}

/// Parses a type used in a declaration.
fn ty(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    match parser.peek() {
        Some((Token::MapTypeKeyword, _)) => map_type(parser, marker),
        Some((Token::ArrayTypeKeyword, _)) => array_type(parser, marker),
        Some((Token::PairTypeKeyword, _)) => pair_type(parser, marker),
        Some((Token::ObjectTypeKeyword, _)) => object_type(parser, marker),
        Some((t, _)) if t == Token::Ident || VERSIONED_KEYWORD_IDENT_SET.contains(t.into_raw()) => {
            type_ref(parser, marker)
        }
        Some((t, _)) if PRIMITIVE_TYPE_SET.contains(t.into_raw()) => primitive_type(parser, marker),
        found => Err((marker, parser.unexpected("type", found))),
    }
}

/// Parses a map type used in a declaration.
fn map_type(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    /// Parses the inner part of the brackets
    fn parse(parser: &mut Parser<'_>, _: Span) -> Result<(), ParseDiagnostic> {
        expected_fn!(parser, primitive_type);
        parser.expect(Token::Comma)?;
        expected_fn!(parser, ty);
        Ok(())
    }

    parser.require(Token::MapTypeKeyword);
    bracketed!(parser, marker, parse);
    parser.next_if(Token::QuestionMark);
    marker.complete(parser, SyntaxKind::MapTypeNode);
    Ok(())
}

/// Parses a array type used in a declaration.
fn array_type(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    /// Parses the inner part of the brackets
    fn parse(parser: &mut Parser<'_>, _: Span) -> Result<(), ParseDiagnostic> {
        expected_fn!(parser, ty);
        Ok(())
    }

    parser.require(Token::ArrayTypeKeyword);
    bracketed!(parser, marker, parse);
    parser.next_if(Token::Plus);
    parser.next_if(Token::QuestionMark);
    marker.complete(parser, SyntaxKind::ArrayTypeNode);
    Ok(())
}

/// Parses a pair type used in a declaration.
fn pair_type(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    /// Parses the inner part of the brackets
    fn parse(parser: &mut Parser<'_>, _: Span) -> Result<(), ParseDiagnostic> {
        expected_fn!(parser, ty);
        parser.expect(Token::Comma)?;
        expected_fn!(parser, ty);
        Ok(())
    }

    parser.require(Token::PairTypeKeyword);
    bracketed!(parser, marker, parse);
    parser.next_if(Token::QuestionMark);
    marker.complete(parser, SyntaxKind::PairTypeNode);
    Ok(())
}

/// Parses an object type used in a declaration.
fn object_type(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::ObjectTypeKeyword);
    parser.next_if(Token::QuestionMark);
    marker.complete(parser, SyntaxKind::ObjectTypeNode);
    Ok(())
}

/// Parses a type reference used in a declaration.
fn type_ref(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    ident!(parser, marker, "type name");
    parser.next_if(Token::QuestionMark);
    marker.complete(parser, SyntaxKind::TypeRefNode);
    Ok(())
}

/// Parses a primitive type used in a declaration.
fn primitive_type(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_in!(
        parser,
        marker,
        PRIMITIVE_TYPE_SET,
        "Boolean",
        "Directory",
        "File",
        "Float",
        "Int",
        "String",
    );
    parser.next_if(Token::QuestionMark);
    marker.complete(parser, SyntaxKind::PrimitiveTypeNode);
    Ok(())
}

/// Parses an item in a task definition.
fn task_item(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    match parser.peek() {
        Some((Token::InputKeyword, _)) => input_section(parser, marker, true),
        Some((Token::CommandKeyword, _)) => command_section(parser, marker),
        Some((Token::OutputKeyword, _)) => output_section(parser, marker),
        Some((Token::RuntimeKeyword, _)) => runtime_section(parser, marker),
        Some((Token::RequirementsKeyword, _)) => requirements_section(parser, marker),
        Some((Token::HintsKeyword, _)) => task_hints_section(parser, marker),
        Some((Token::MetaKeyword, _)) => metadata_section(parser, marker),
        Some((Token::ParameterMetaKeyword, _)) => parameter_metadata_section(parser, marker),
        Some((t, _)) if t == Token::EnvKeyword || starts_type(t) => {
            bound_decl(parser, marker, false, true)
        }
        found => Err((
            marker,
            parser.unexpected_many(TASK_ITEM_EXPECTED_NAMES, found),
        )),
    }
}

/// Parses an item in a workflow definition.
fn workflow_item(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    match parser.peek() {
        Some((Token::InputKeyword, _)) => input_section(parser, marker, false),
        Some((Token::OutputKeyword, _)) => output_section(parser, marker),
        Some((Token::MetaKeyword, _)) => metadata_section(parser, marker),
        Some((Token::ParameterMetaKeyword, _)) => parameter_metadata_section(parser, marker),
        Some((Token::HintsKeyword, _)) => workflow_hints_section(parser, marker),
        Some((Token::IfKeyword, _)) => conditional_statement(parser, marker),
        Some((Token::ScatterKeyword, _)) => scatter_statement(parser, marker),
        Some((Token::CallKeyword, _)) => call_statement(parser, marker),
        Some((t, _)) if starts_type(t) => bound_decl(parser, marker, false, false),
        found => Err((
            marker,
            parser.unexpected_many(WORKFLOW_ITEM_EXPECTED_NAMES, found),
        )),
    }
}

/// Parses a workflow statement.
fn workflow_statement(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    match parser.peek() {
        Some((Token::IfKeyword, _)) => conditional_statement(parser, marker),
        Some((Token::ScatterKeyword, _)) => scatter_statement(parser, marker),
        Some((Token::CallKeyword, _)) => call_statement(parser, marker),
        Some((t, _)) if starts_type(t) => bound_decl(parser, marker, false, false),
        found => Err((marker, parser.unexpected("workflow statement", found))),
    }
}

/// Parses an input section in a task or workflow.
fn input_section(
    parser: &mut Parser<'_>,
    marker: Marker,
    allow_env: bool,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::InputKeyword);
    braced_items!(
        parser,
        marker,
        None,
        INPUT_ITEM_RECOVERY_SET,
        |parser, marker| input_item(parser, marker, allow_env)
    );
    marker.complete(parser, SyntaxKind::InputSectionNode);
    Ok(())
}

/// Determines if the next tokens start a validation block.
///
/// A validation block is only recognized when the `validation` keyword is
/// immediately followed by an open brace; otherwise, `validation` may be the
/// name of a user-defined type in a declaration of a pre-1.4 document.
fn at_validation_block(parser: &mut Parser<'_>) -> bool {
    parser.peek2().is_some_and(|peek| {
        peek.first.0 == Token::ValidationKeyword && peek.second.0 == Token::OpenBrace
    })
}

/// Parses a validation block in an input or output section.
fn validation_block(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::ValidationKeyword);
    braced_items!(
        parser,
        marker,
        Some(Token::Comma),
        VALIDATION_CLAUSE_RECOVERY_SET,
        validation_clause
    );
    marker.complete(parser, SyntaxKind::ValidationBlockNode);
    Ok(())
}

/// Parses a validation clause in a validation block.
///
/// Errors encountered while parsing a clause are recovered from within the
/// validation block itself (i.e. at the next `,` or `}`). Otherwise, as clauses
/// commonly start with an identifier, the delimited item parsing would treat
/// the clause as the start of a new declaration in the containing section.
fn validation_clause(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    /// Parses the condition and message of the clause.
    fn parse(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
        expected_fn!(parser, marker, expr);
        expected!(parser, marker, Token::Colon);
        expected_fn!(parser, marker, expr);
        marker.complete(parser, SyntaxKind::ValidationClauseNode);
        Ok(())
    }

    if let Err((marker, e)) = parse(parser, marker) {
        parser.recover(e);
        marker.abandon(parser);
    }

    Ok(())
}

/// Parses an input item.
fn input_item(
    parser: &mut Parser<'_>,
    marker: Marker,
    allow_env: bool,
) -> Result<(), (Marker, ParseDiagnostic)> {
    if at_validation_block(parser) {
        return validation_block(parser, marker);
    }

    if allow_env {
        parser.next_if(Token::EnvKeyword);
    }

    expected_fn!(parser, marker, ty);
    ident!(parser, marker, "input name");

    let kind = if parser.next_if(Token::Assignment).is_some() {
        expected_fn!(parser, marker, expr);
        SyntaxKind::BoundDeclNode
    } else {
        SyntaxKind::UnboundDeclNode
    };

    marker.complete(parser, kind);
    Ok(())
}

/// Parses a command section in a task.
fn command_section(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::CommandKeyword);

    // Check to see if this is a "braced" command
    if let Some((Token::OpenBrace, _)) = parser.peek() {
        let start = parser.next().expect("should have token").1;
        if let Err(e) =
            parser.interpolate(|interpolator| interpolate_brace_command(start, interpolator))
        {
            return Err((marker, e));
        }
    } else {
        // Not a "braced" command, so it should be a "heredoc" command.
        let start = match parser.expect(Token::OpenHeredoc) {
            Ok(span) => span,
            Err(e) => return Err((marker, e)),
        };

        if let Err(e) = parser.interpolate(|interpolator| {
            interpolate_heredoc(start, HeredocContext::Command, interpolator)
        }) {
            return Err((marker, e));
        }
    }

    marker.complete(parser, SyntaxKind::CommandSectionNode);
    Ok(())
}

/// Interpolates a brace command.
fn interpolate_brace_command(
    start: Span,
    mut interpolator: Interpolator<'_, BraceCommandToken>,
) -> (Parser<'_>, Result<(), ParseDiagnostic>) {
    let mut text = None;
    let mut end = None;

    while let Some((Ok(token), span)) = interpolator.next() {
        match token {
            BraceCommandToken::PlaceholderStart => {
                // Add any encountered literal text
                if let Some(span) = text.take() {
                    interpolator.event(Event::Token {
                        kind: SyntaxKind::LiteralCommandText,
                        span,
                    })
                }

                let marker = interpolator.start();
                interpolator.event(Event::Token {
                    kind: SyntaxKind::PlaceholderOpen,
                    span,
                });

                // Parse the placeholder expression
                let mut parser = interpolator.into_parser();
                if let Err((marker, e)) = placeholder_expr(&mut parser, marker, span) {
                    marker.abandon(&mut parser);
                    parser.recover_with_set(e, TokenSet::new(&[Token::CloseBrace as u8]));
                    parser.next_if(Token::CloseBrace);
                }

                interpolator = parser.into_interpolator();
            }
            BraceCommandToken::Escape
            | BraceCommandToken::Text
            | BraceCommandToken::DollarSign
            | BraceCommandToken::Tilde => {
                // Update the span of the text to include this token
                text = match text {
                    Some(prev) => Some(Span::new(prev.start(), prev.len() + span.len())),
                    None => Some(span),
                };
            }
            BraceCommandToken::End => {
                end = Some(span);
                break;
            }
        }
    }

    if let Some(span) = text.take() {
        interpolator.event(Event::Token {
            kind: SyntaxKind::LiteralCommandText,
            span,
        })
    }

    match end {
        Some(span) => {
            // Push an end brace as we're done interpolating the command
            interpolator.event(Event::Token {
                kind: SyntaxKind::CloseBrace,
                span,
            });

            (interpolator.into_parser(), Ok(()))
        }
        None => {
            // Command wasn't terminated
            (
                interpolator.into_parser(),
                Err(unterminated_braced_command(
                    Token::OpenBrace.describe(),
                    start,
                )),
            )
        }
    }
}

/// Represents context for a heredoc interpolation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeredocContext {
    /// A heredoc command is being interpolated.
    Command,
    /// A multiline string is being interpolated.
    String,
    /// A multiline string in a metadata section is being interpolated.
    MetadataString,
}

/// Interpolates a heredoc command or multi-line string.
pub(crate) fn interpolate_heredoc(
    start: Span,
    context: HeredocContext,
    mut interpolator: Interpolator<'_, HeredocToken>,
) -> (Parser<'_>, Result<(), ParseDiagnostic>) {
    /// Helper function for parsing an interpolation
    fn interpolate<'a>(
        mut interpolator: Interpolator<'a, HeredocToken>,
        open: Span,
        text: &mut Option<Span>,
        context: HeredocContext,
    ) -> Interpolator<'a, HeredocToken> {
        // Add any encountered literal text
        if let Some(span) = text.take() {
            interpolator.event(Event::Token {
                kind: if context == HeredocContext::Command {
                    SyntaxKind::LiteralCommandText
                } else {
                    SyntaxKind::LiteralStringText
                },
                span,
            })
        }

        let marker = interpolator.start();
        interpolator.event(Event::Token {
            kind: SyntaxKind::PlaceholderOpen,
            span: open,
        });

        // Parse the placeholder expression
        let mut parser = interpolator.into_parser();
        if let Err((marker, e)) = placeholder_expr(&mut parser, marker, open) {
            marker.abandon(&mut parser);
            parser.recover_with_set(
                e,
                TokenSet::new(&[Token::CloseBrace as u8, Token::CloseHeredoc as u8]),
            );
            parser.next_if(Token::CloseBrace);
        }

        parser.into_interpolator()
    }

    let mut text = None;
    let mut end = None;

    while let Some((Ok(token), span)) = interpolator.next() {
        match token {
            HeredocToken::TildePlaceholderStart
                if matches!(context, HeredocContext::Command | HeredocContext::String) =>
            {
                interpolator = interpolate(interpolator, span, &mut text, context);
            }
            HeredocToken::DollarPlaceholderStart if context == HeredocContext::String => {
                interpolator = interpolate(interpolator, span, &mut text, context);
            }
            HeredocToken::Escape
            | HeredocToken::Text
            | HeredocToken::SingleCloseAngle
            | HeredocToken::DoubleCloseAngle
            | HeredocToken::Tilde
            | HeredocToken::DollarSign
            | HeredocToken::TildePlaceholderStart
            | HeredocToken::DollarPlaceholderStart => {
                // Update the span of the text to include this token
                text = match text {
                    Some(prev) => Some(Span::new(prev.start(), prev.len() + span.len())),
                    None => Some(span),
                };
            }
            HeredocToken::End => {
                end = Some(span);
                break;
            }
        }
    }

    if let Some(span) = text.take() {
        interpolator.event(Event::Token {
            kind: if context == HeredocContext::Command {
                SyntaxKind::LiteralCommandText
            } else {
                SyntaxKind::LiteralStringText
            },
            span,
        })
    }

    match end {
        Some(span) => {
            // Push a close heredoc as we're done interpolating
            interpolator.event(Event::Token {
                kind: SyntaxKind::CloseHeredoc,
                span,
            });

            (interpolator.into_parser(), Ok(()))
        }
        None => {
            let span = Span::new(interpolator.span().start(), 0);

            // Synthesize a close token
            interpolator.event(Event::Token {
                kind: SyntaxKind::CloseHeredoc,
                span,
            });

            // Not terminated
            (
                interpolator.into_parser(),
                Err(unterminated_heredoc(
                    Token::OpenHeredoc.describe(),
                    start,
                    context == HeredocContext::Command,
                )),
            )
        }
    }
}

/// Parses an output section in a task or workflow.
fn output_section(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::OutputKeyword);
    braced_items!(parser, marker, None, OUTPUT_ITEM_RECOVERY_SET, output_item);
    marker.complete(parser, SyntaxKind::OutputSectionNode);
    Ok(())
}

/// Parses an output item.
fn output_item(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    if at_validation_block(parser) {
        return validation_block(parser, marker);
    }

    bound_decl(parser, marker, true, false)
}

/// Parses a runtime section in a task.
fn runtime_section(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::RuntimeKeyword);
    braced_items!(
        parser,
        marker,
        None,
        RUNTIME_ITEM_RECOVERY_SET,
        runtime_item
    );
    marker.complete(parser, SyntaxKind::RuntimeSectionNode);
    Ok(())
}

/// Parses an item in a runtime section.
fn runtime_item(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_in!(parser, marker, ANY_IDENT, "runtime key");
    parser.update_last_token_kind(SyntaxKind::Ident);
    expected!(parser, marker, Token::Colon);
    expected_fn!(parser, marker, expr);
    marker.complete(parser, SyntaxKind::RuntimeItemNode);
    Ok(())
}

/// Parses a requirements section in a task.
fn requirements_section(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::RequirementsKeyword);
    braced_items!(
        parser,
        marker,
        None,
        REQUIREMENTS_ITEM_RECOVERY_SET,
        requirements_item
    );
    marker.complete(parser, SyntaxKind::RequirementsSectionNode);
    Ok(())
}

/// Parses an item in a requirements section.
fn requirements_item(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_in!(parser, marker, ANY_IDENT, "requirements key");
    parser.update_last_token_kind(SyntaxKind::Ident);
    expected!(parser, marker, Token::Colon);
    expected_fn!(parser, marker, expr);
    marker.complete(parser, SyntaxKind::RequirementsItemNode);
    Ok(())
}

/// Parses a hints section in a task.
fn task_hints_section(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::HintsKeyword);
    braced_items!(
        parser,
        marker,
        None,
        HINTS_ITEM_RECOVERY_SET,
        task_hints_item
    );
    marker.complete(parser, SyntaxKind::TaskHintsSectionNode);
    Ok(())
}

/// Parses a hints section in a workflow.
fn workflow_hints_section(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::HintsKeyword);
    braced_items!(
        parser,
        marker,
        None,
        HINTS_ITEM_RECOVERY_SET,
        workflow_hints_item
    );
    marker.complete(parser, SyntaxKind::WorkflowHintsSectionNode);
    Ok(())
}

/// Parses an item in a task hints section.
fn task_hints_item(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_in!(parser, marker, ANY_IDENT, "hint key");
    parser.update_last_token_kind(SyntaxKind::Ident);
    expected!(parser, marker, Token::Colon);
    expected_fn!(parser, marker, expr);
    marker.complete(parser, SyntaxKind::TaskHintsItemNode);
    Ok(())
}

/// Parses an item in a workflow hints section.
fn workflow_hints_item(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_in!(parser, marker, ANY_IDENT, "hint key");
    parser.update_last_token_kind(SyntaxKind::Ident);
    expected!(parser, marker, Token::Colon);
    expected_fn!(parser, marker, workflow_hints_value);
    marker.complete(parser, SyntaxKind::WorkflowHintsItemNode);
    Ok(())
}

/// Parses a workflow hints item value.
fn workflow_hints_value(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    match parser.peek() {
        Some((Token::Minus, _)) | Some((Token::Integer, _)) | Some((Token::Float, _)) => {
            number(parser, marker, true)?;
            Ok(())
        }
        Some((Token::SingleQuote, _)) => {
            single_quote_string(parser, marker, false)?;
            Ok(())
        }
        Some((Token::DoubleQuote, _)) => {
            double_quote_string(parser, marker, false)?;
            Ok(())
        }
        Some((Token::OpenHeredoc, _)) => {
            multiline_string(parser, marker, false)?;
            Ok(())
        }
        Some((Token::TrueKeyword, _)) | Some((Token::FalseKeyword, _)) => {
            boolean(parser, marker)?;
            Ok(())
        }
        Some((Token::OpenBrace, _)) => workflow_hints_object(parser, marker),
        Some((Token::OpenBracket, _)) => workflow_hints_array(parser, marker),
        found => Err((
            marker,
            parser.unexpected_many(WORKFLOW_HINT_VALUE_EXPECTED_NAMES, found),
        )),
    }
}

/// Parses a workflow hints object.
fn workflow_hints_object(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    braced_items!(
        parser,
        marker,
        Some(Token::Comma),
        WORKFLOW_HINTS_OBJECT_RECOVERY_SET,
        workflow_hints_object_item
    );
    marker.complete(parser, SyntaxKind::WorkflowHintsObjectNode);
    Ok(())
}

/// Parses an item in a workflow hints object.
fn workflow_hints_object_item(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_in!(parser, marker, ANY_IDENT, "object key");
    parser.update_last_token_kind(SyntaxKind::Ident);
    expected!(parser, marker, Token::Colon);
    expected_fn!(parser, marker, workflow_hints_value);
    marker.complete(parser, SyntaxKind::WorkflowHintsObjectItemNode);
    Ok(())
}

/// Parses a workflow hints array.
fn workflow_hints_array(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    bracketed_items!(
        parser,
        marker,
        Some(Token::Comma),
        WORKFLOW_HINTS_ARRAY_RECOVERY_SET,
        workflow_hints_value
    );
    marker.complete(parser, SyntaxKind::WorkflowHintsArrayNode);
    Ok(())
}

/// Parses a metadata section in a task or workflow.
fn metadata_section(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::MetaKeyword);
    braced_items!(
        parser,
        marker,
        None,
        METADATA_SECTION_RECOVERY_SET,
        metadata_object_item
    );
    marker.complete(parser, SyntaxKind::MetadataSectionNode);
    Ok(())
}

/// Parses an item in a metadata object.
fn metadata_object_item(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_in!(parser, marker, ANY_IDENT, "metadata key");
    parser.update_last_token_kind(SyntaxKind::Ident);
    expected!(parser, marker, Token::Colon);
    expected_fn!(parser, marker, metadata_value);
    marker.complete(parser, SyntaxKind::MetadataObjectItemNode);
    Ok(())
}

/// Parses a metadata value.
fn metadata_value(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    match parser.peek() {
        Some((Token::Minus, _)) | Some((Token::Integer, _)) | Some((Token::Float, _)) => {
            number(parser, marker, true)?;
            Ok(())
        }
        Some((Token::SingleQuote, _)) => {
            single_quote_string(parser, marker, false)?;
            Ok(())
        }
        Some((Token::DoubleQuote, _)) => {
            double_quote_string(parser, marker, false)?;
            Ok(())
        }
        Some((Token::OpenHeredoc, _)) => {
            multiline_string(parser, marker, false)?;
            Ok(())
        }
        Some((Token::TrueKeyword, _)) | Some((Token::FalseKeyword, _)) => {
            boolean(parser, marker)?;
            Ok(())
        }
        Some((Token::NullKeyword, _)) => null(parser, marker),
        Some((Token::OpenBrace, _)) => metadata_object(parser, marker),
        Some((Token::OpenBracket, _)) => metadata_array(parser, marker),
        found => Err((
            marker,
            parser.unexpected_many(METADATA_VALUE_EXPECTED_NAMES, found),
        )),
    }
}

/// Parses a literal `None` value.
fn none(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    parser.require(Token::NoneKeyword);
    Ok(marker.complete(parser, SyntaxKind::LiteralNoneNode))
}

/// Parses a number.
fn number(
    parser: &mut Parser<'_>,
    marker: Marker,
    accept_minus: bool,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    if accept_minus {
        parser.next_if(Token::Minus);
    }
    let kind = match parser.expect_in(
        TokenSet::new(&[Token::Integer as u8, Token::Float as u8]),
        &["number"],
    ) {
        Ok((Token::Integer, _)) => SyntaxKind::LiteralIntegerNode,
        Ok((Token::Float, _)) => SyntaxKind::LiteralFloatNode,
        Ok(_) => unreachable!(),
        Err(e) => return Err((marker, e)),
    };

    Ok(marker.complete(parser, kind))
}

/// Parses placeholder options.
fn placeholder_options(
    parser: &mut Parser<'_>,
    mut marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    loop {
        if let Some(peek) = parser.peek2() {
            match (peek.first, peek.second) {
                ((Token::Ident, span), (Token::Assignment, _)) => {
                    let kind = match parser.source(span) {
                        "sep" => SyntaxKind::PlaceholderSepOptionNode,
                        "default" => SyntaxKind::PlaceholderDefaultOptionNode,
                        _ => {
                            // Not a placeholder option
                            marker.abandon(parser);
                            return Ok(());
                        }
                    };

                    parser.next();
                    expected!(parser, marker, Token::Assignment);
                    expected_fn!(parser, marker, string);
                    marker.complete(parser, kind);
                    marker = parser.start();
                    continue;
                }
                ((t @ Token::TrueKeyword, _), (Token::Assignment, _))
                | ((t @ Token::FalseKeyword, _), (Token::Assignment, _)) => {
                    parser.next();
                    expected!(parser, marker, Token::Assignment);
                    expected_fn!(parser, marker, string);
                    expected!(
                        parser,
                        marker,
                        if t == Token::TrueKeyword {
                            Token::FalseKeyword
                        } else {
                            Token::TrueKeyword
                        }
                    );
                    expected!(parser, marker, Token::Assignment);
                    expected_fn!(parser, marker, string);
                    marker.complete(parser, SyntaxKind::PlaceholderTrueFalseOptionNode);
                    marker = parser.start();
                    continue;
                }
                _ => {
                    // Not a placeholder, fallthrough to below
                }
            }
        }

        // Not a placeholder option
        marker.abandon(parser);
        return Ok(());
    }
}

/// Parses a placeholder expression.
fn placeholder_expr(
    parser: &mut Parser<'_>,
    marker: Marker,
    open_span: Span,
) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_fn!(parser, marker, placeholder_options);
    expected_fn!(parser, marker, expr);

    // Check for a closing brace; if it's missing, add an error
    // but don't consume the token; the found token will be considered
    // part of the string
    match parser.peek() {
        Some((Token::CloseBrace, _)) => {
            parser.next();
            marker.complete(parser, SyntaxKind::PlaceholderNode);
            Ok(())
        }
        found => Err((
            marker,
            parser.unmatched(
                "placeholder start",
                open_span,
                Token::CloseBrace.describe(),
                found,
            ),
        )),
    }
}

/// Interpolates a single-quoted string.
pub(crate) fn interpolate_sq_string(
    start: Span,
    allow_placeholders: bool,
    mut interpolator: Interpolator<'_, SQStringToken>,
) -> (Parser<'_>, Result<(), ParseDiagnostic>) {
    let mut text = None;
    let mut end = None;

    while let Some((Ok(token), span)) = interpolator.next() {
        match token {
            SQStringToken::PlaceholderStart if allow_placeholders => {
                // Add any encountered literal text
                if let Some(span) = text.take() {
                    interpolator.event(Event::Token {
                        kind: SyntaxKind::LiteralStringText,
                        span,
                    })
                }

                let marker = interpolator.start();
                interpolator.event(Event::Token {
                    kind: SyntaxKind::PlaceholderOpen,
                    span,
                });

                // Parse the placeholder expression
                let mut parser = interpolator.into_parser();
                if let Err((marker, e)) = placeholder_expr(&mut parser, marker, span) {
                    marker.abandon(&mut parser);
                    parser.recover_with_set(
                        e,
                        TokenSet::new(&[Token::CloseBrace as u8, Token::SingleQuote as u8]),
                    );
                    parser.next_if(Token::CloseBrace);
                }

                interpolator = parser.into_interpolator();
            }
            SQStringToken::PlaceholderStart
            | SQStringToken::Escape
            | SQStringToken::Text
            | SQStringToken::DollarSign
            | SQStringToken::Tilde => {
                // Update the span of the text to include this token
                text = match text {
                    Some(prev) => Some(Span::new(prev.start(), prev.len() + span.len())),
                    None => Some(span),
                };
            }
            SQStringToken::End => {
                end = Some(span);
                break;
            }
        }
    }

    if let Some(span) = text.take() {
        interpolator.event(Event::Token {
            kind: SyntaxKind::LiteralStringText,
            span,
        })
    }

    match end {
        Some(span) => {
            // Push an end quote as we're done interpolating the string
            interpolator.event(Event::Token {
                kind: SyntaxKind::SingleQuote,
                span,
            });

            (interpolator.into_parser(), Ok(()))
        }
        None => {
            let span = Span::new(interpolator.span().start(), 0);

            // Synthesize a close token
            interpolator.event(Event::Token {
                kind: SyntaxKind::SingleQuote,
                span,
            });

            // String wasn't terminated
            (interpolator.into_parser(), Err(unterminated_string(start)))
        }
    }
}

/// Parses either a single-quote string or a double-quote string.
fn string(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    match parser.peek() {
        Some((Token::SingleQuote, _)) => single_quote_string(parser, marker, true),
        Some((Token::DoubleQuote, _)) => double_quote_string(parser, marker, true),
        Some((Token::OpenHeredoc, _)) => multiline_string(parser, marker, true),
        found => Err((marker, parser.unexpected("string", found))),
    }
}

/// Parses a single-quoted string.
fn single_quote_string(
    parser: &mut Parser<'_>,
    marker: Marker,
    allow_placeholders: bool,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    let start = parser.require(Token::SingleQuote);

    if let Err(e) = parser.interpolate(|i| interpolate_sq_string(start, allow_placeholders, i)) {
        return Err((marker, e));
    }

    Ok(marker.complete(parser, SyntaxKind::LiteralStringNode))
}

/// Interpolates a double-quoted string.
pub(crate) fn interpolate_dq_string(
    start: Span,
    allow_placeholders: bool,
    mut interpolator: Interpolator<'_, DQStringToken>,
) -> (Parser<'_>, Result<(), ParseDiagnostic>) {
    let mut text = None;
    let mut end = None;

    while let Some((Ok(token), span)) = interpolator.next() {
        match token {
            DQStringToken::PlaceholderStart if allow_placeholders => {
                // Add any encountered literal text
                if let Some(span) = text.take() {
                    interpolator.event(Event::Token {
                        kind: SyntaxKind::LiteralStringText,
                        span,
                    })
                }

                let marker = interpolator.start();
                interpolator.event(Event::Token {
                    kind: SyntaxKind::PlaceholderOpen,
                    span,
                });

                // Parse the placeholder expression
                let mut parser = interpolator.into_parser();
                if let Err((marker, e)) = placeholder_expr(&mut parser, marker, span) {
                    marker.abandon(&mut parser);
                    parser.recover_with_set(
                        e,
                        TokenSet::new(&[Token::CloseBrace as u8, Token::DoubleQuote as u8]),
                    );
                    parser.next_if(Token::CloseBrace);
                }

                interpolator = parser.into_interpolator();
            }
            DQStringToken::PlaceholderStart
            | DQStringToken::Escape
            | DQStringToken::Text
            | DQStringToken::DollarSign
            | DQStringToken::Tilde => {
                text = match text {
                    Some(prev) => Some(Span::new(prev.start(), prev.len() + span.len())),
                    None => Some(span),
                };
            }
            DQStringToken::End => {
                end = Some(span);
                break;
            }
        }
    }

    // Add any encountered literal text
    if let Some(span) = text.take() {
        interpolator.event(Event::Token {
            kind: SyntaxKind::LiteralStringText,
            span,
        })
    }

    match end {
        Some(span) => {
            // Push an end quote as we're done parsing the string
            interpolator.event(Event::Token {
                kind: SyntaxKind::DoubleQuote,
                span,
            });

            (interpolator.into_parser(), Ok(()))
        }
        None => {
            let span = Span::new(interpolator.span().start(), 0);

            // Synthesize a close token
            interpolator.event(Event::Token {
                kind: SyntaxKind::DoubleQuote,
                span,
            });

            // String wasn't terminated
            (interpolator.into_parser(), Err(unterminated_string(start)))
        }
    }
}

/// Parses a double-quoted string.
fn double_quote_string(
    parser: &mut Parser<'_>,
    marker: Marker,
    allow_placeholders: bool,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    let start = parser.require(Token::DoubleQuote);

    if let Err(e) = parser.interpolate(|i| interpolate_dq_string(start, allow_placeholders, i)) {
        return Err((marker, e));
    }

    Ok(marker.complete(parser, SyntaxKind::LiteralStringNode))
}

/// Parses a multi-line string.
fn multiline_string(
    parser: &mut Parser<'_>,
    marker: Marker,
    allow_placeholders: bool,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    let start = parser.require(Token::OpenHeredoc);

    if let Err(e) = parser.interpolate(|i| {
        interpolate_heredoc(
            start,
            if allow_placeholders {
                HeredocContext::String
            } else {
                HeredocContext::MetadataString
            },
            i,
        )
    }) {
        return Err((marker, e));
    }

    Ok(marker.complete(parser, SyntaxKind::LiteralStringNode))
}

/// Parses a literal boolean.
fn boolean(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    parser.require_in(TokenSet::new(&[
        Token::TrueKeyword as u8,
        Token::FalseKeyword as u8,
    ]));

    Ok(marker.complete(parser, SyntaxKind::LiteralBooleanNode))
}

/// Parses a literal null.
fn null(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::NullKeyword);
    marker.complete(parser, SyntaxKind::LiteralNullNode);
    Ok(())
}

/// Parses a metadata object.
fn metadata_object(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    braced_items!(
        parser,
        marker,
        Some(Token::Comma),
        METADATA_OBJECT_RECOVERY_SET,
        metadata_object_item
    );
    marker.complete(parser, SyntaxKind::MetadataObjectNode);
    Ok(())
}

/// Parses a metadata array.
fn metadata_array(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    bracketed_items!(
        parser,
        marker,
        Some(Token::Comma),
        METADATA_ARRAY_RECOVERY_SET,
        metadata_value
    );
    marker.complete(parser, SyntaxKind::MetadataArrayNode);
    Ok(())
}

/// Parses a parameter metadata section in a task or workflow.
fn parameter_metadata_section(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::ParameterMetaKeyword);
    braced_items!(
        parser,
        marker,
        None,
        METADATA_SECTION_RECOVERY_SET,
        metadata_object_item
    );
    marker.complete(parser, SyntaxKind::ParameterMetadataSectionNode);
    Ok(())
}

/// Parses a bound declaration.
fn bound_decl(
    parser: &mut Parser<'_>,
    marker: Marker,
    output: bool,
    allow_env: bool,
) -> Result<(), (Marker, ParseDiagnostic)> {
    if allow_env {
        parser.next_if(Token::EnvKeyword);
    }

    expected_fn!(parser, marker, ty);

    if output {
        ident!(parser, marker, "output name");
    } else {
        ident!(parser, marker, "declaration name");
    }

    expected!(parser, marker, Token::Assignment);
    expected_fn!(parser, marker, expr);
    marker.complete(parser, SyntaxKind::BoundDeclNode);
    Ok(())
}

/// Parses a conditional statement `if` clause.
///
/// Returns whether or not a one of the start tokens was encountered.
fn conditional_if_clause(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::IfKeyword);
    paren!(parser, marker, |parser, _| {
        expected_fn!(parser, expr);
        Ok(())
    });
    braced_items!(
        parser,
        marker,
        None,
        WORKFLOW_STATEMENT_RECOVERY_SET,
        workflow_statement
    );
    marker.complete(parser, SyntaxKind::ConditionalStatementClauseNode);
    Ok(())
}

/// Parses both `else if` and `else` clause in a conditional statement.
fn conditional_else_if_clause(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::ElseKeyword);
    if parser.next_if(Token::IfKeyword).is_some() {
        paren!(parser, marker, |parser, _| {
            expected_fn!(parser, expr);
            Ok(())
        });
    }
    braced_items!(
        parser,
        marker,
        None,
        WORKFLOW_STATEMENT_RECOVERY_SET,
        workflow_statement
    );
    marker.complete(parser, SyntaxKind::ConditionalStatementClauseNode);
    Ok(())
}

/// Parses a conditional statement in a workflow.
fn conditional_statement(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_fn!(parser, marker, conditional_if_clause);
    while let Some((Token::ElseKeyword, _)) = parser.peek() {
        expected_fn!(parser, marker, conditional_else_if_clause);
    }
    marker.complete(parser, SyntaxKind::ConditionalStatementNode);
    Ok(())
}

/// Parses a scatter statement in a workflow.
fn scatter_statement(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::ScatterKeyword);
    paren!(parser, marker, |parser, _| {
        match parser.peek() {
            Some((t, _)) if VERSIONED_KEYWORD_IDENT_SET.contains(t.into_raw()) => {
                ident(parser, "scatter variable name")?;
            }
            _ => {
                parser.expect_with_name(Token::Ident, "scatter variable name")?;
            }
        }
        parser.expect(Token::InKeyword)?;
        expected_fn!(parser, expr);
        Ok(())
    });
    braced_items!(
        parser,
        marker,
        None,
        WORKFLOW_STATEMENT_RECOVERY_SET,
        workflow_statement
    );
    marker.complete(parser, SyntaxKind::ScatterStatementNode);
    Ok(())
}

/// Parses a call statement in a workflow.
fn call_statement(
    parser: &mut Parser<'_>,
    mut marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::CallKeyword);
    expected_fn!(parser, marker, call_target);

    if let Some((Token::AsKeyword, _)) = parser.peek() {
        expected_fn!(parser, marker, call_alias);
    }

    while let Some((Token::AfterKeyword, _)) = parser.peek() {
        expected_fn!(parser, marker, call_after_clause);
    }

    if let Some((Token::OpenBrace, _)) = parser.peek() {
        // Given the optional `input:` that we need to parse after the open
        // brace, we unfortunately can't use
        // `Parser::matching_delimited` here
        let open_span = parser.require(Token::OpenBrace);
        marker = parser.with_open_delimiter(open_span, Token::OpenBrace, |parser| {
            if parser.next_if(Token::InputKeyword).is_some() {
                expected!(parser, marker, Token::Colon);
            }

            parser.delimited(
                Token::CloseBrace,
                TokenSet::EMPTY,
                Some(Token::Comma),
                CALL_INPUT_ITEM_RECOVERY_SET,
                call_input_item,
            );

            parser.consume_close_token(Token::OpenBrace, open_span, Token::CloseBrace);
            Ok(marker)
        })?;
    }

    marker.complete(parser, SyntaxKind::CallStatementNode);
    Ok(())
}

/// Parses a call target (i.e. a qualified name) in a call statement.
fn call_target(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    ident!(parser, marker, "call target name");

    while parser.next_if(Token::Dot).is_some() {
        ident!(parser, marker, "call target name");
    }

    marker.complete(parser, SyntaxKind::CallTargetNode);
    Ok(())
}

/// Parses an alias (i.e. `as` clause) in a call statement.
fn call_alias(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::AsKeyword);
    ident!(parser, marker, "call output name");
    marker.complete(parser, SyntaxKind::CallAliasNode);
    Ok(())
}

/// Parses an `after` clause in a call statement.
fn call_after_clause(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    parser.require(Token::AfterKeyword);
    ident!(parser, marker, "task name");
    marker.complete(parser, SyntaxKind::CallAfterNode);
    Ok(())
}

/// Parses a call input item.
fn call_input_item(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    ident!(parser, marker, "call input key");
    parser.update_last_token_kind(SyntaxKind::Ident);

    if parser.next_if(Token::Assignment).is_some() {
        expected_fn!(parser, marker, expr);
    }

    marker.complete(parser, SyntaxKind::CallInputItemNode);
    Ok(())
}

/// Parses an expression.
#[inline]
pub fn expr(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    expr_with_precedence(parser, marker, 0)?;
    Ok(())
}

/// Parses an expression with the given minimum precedence.
///
/// See <https://matklad.github.io/2020/04/13/simple-but-powerful-pratt-parsing.html>
fn expr_with_precedence(
    parser: &mut Parser<'_>,
    marker: Marker,
    min_precedence: u8,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    let mut parser = match parser.recurse() {
        Ok(p) => p,
        Err(e) => return Err((marker, e)),
    };

    // First parse an atom or a prefix operation as the left-hand side
    let mut lhs = match parser.peek() {
        Some((token, _)) if ATOM_EXPECTED_SET.contains(token.into_raw()) => {
            let lhs = parser.start();
            match atom_expr(&mut parser, lhs, token) {
                Ok(lhs) => lhs,
                Err((lhs, e)) => {
                    lhs.abandon(&mut parser);
                    return Err((marker, e));
                }
            }
        }
        Some((token, _)) if PREFIX_OPERATOR_EXPECTED_SET.contains(token.into_raw()) => {
            let prefix = parser.start();
            parser.next();
            let rhs = parser.start();
            let (precedence, kind, associativity) = prefix_precedence(token);
            match expr_with_precedence(
                &mut parser,
                rhs,
                // Add one to the precedence for left-associative operators
                match associativity {
                    Associativity::Left => precedence + 1,
                    Associativity::Right => precedence,
                },
            ) {
                Ok(_) => prefix.complete(&mut parser, kind),
                Err((rhs, e)) => {
                    prefix.abandon(&mut parser);
                    rhs.abandon(&mut parser);
                    return Err((marker, e));
                }
            }
        }
        found => {
            return Err((marker, parser.unexpected("expression", found)));
        }
    };

    // Extend the parent chain of the left-hand side to the provided marker.
    lhs = lhs.extend_to(&mut parser, marker);

    loop {
        // Check for either an infix or postfix operation
        match parser.peek() {
            Some((token, _)) if INFIX_OPERATOR_EXPECTED_SET.contains(token.into_raw()) => {
                // The operation is an infix operation; check the precedence
                // level
                let (precedence, kind, associativity) = infix_precedence(token);
                if precedence < min_precedence {
                    break;
                }

                let infix = lhs.precede(&mut parser);
                parser.next();

                // Recuse for the right-hand side
                let rhs = parser.start();
                if let Err((rhs, e)) = expr_with_precedence(
                    &mut parser,
                    rhs,
                    // Add one to the precedence for left-associative operators
                    match associativity {
                        Associativity::Left => precedence + 1,
                        Associativity::Right => precedence,
                    },
                ) {
                    rhs.abandon(&mut parser);
                    return Err((infix, e));
                }

                lhs = infix.complete(&mut parser, kind);
            }
            Some((token, _)) if POSTFIX_OPERATOR_EXPECTED_SET.contains(token.into_raw()) => {
                // The operation is a postfix operation; check the precedence
                // level
                let precedence = postfix_precedence(token);
                if precedence < min_precedence {
                    break;
                }

                if token == Token::OpenParen {
                    // We've already handled call expressions as an atom
                    break;
                }

                // Call the operation-specific parse function
                let postfix = lhs.precede(&mut parser);
                let res = match token {
                    Token::OpenBracket => index_expr(&mut parser, postfix),
                    Token::Dot => access_expr(&mut parser, postfix),
                    Token::Exclamation => unwrap_expr(&mut parser, postfix),
                    _ => panic!("unexpected postfix operator"),
                };

                lhs = match res {
                    Ok(marker) => marker,
                    Err((postfix, e)) => {
                        return Err((postfix, e));
                    }
                };
            }
            _ => break,
        }
    }

    Ok(lhs)
}

/// Parses an atomic expression such as a literal.
///
/// Due to the WDL grammar having an ambiguity between parenthesized expressions
/// and pair literals, this function handles the former in addition to pair
/// literals.
///
/// Additionally, this handles call expressions.
fn atom_expr(
    parser: &mut Parser<'_>,
    marker: Marker,
    peeked: Token,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    match peeked {
        Token::NoneKeyword if parser.version() >= SupportedVersion::V1(V1::One) => {
            none(parser, marker)
        }
        Token::Float | Token::Integer => number(parser, marker, false),
        Token::TrueKeyword | Token::FalseKeyword => boolean(parser, marker),
        Token::SingleQuote => single_quote_string(parser, marker, true),
        Token::DoubleQuote => double_quote_string(parser, marker, true),
        Token::OpenHeredoc => multiline_string(parser, marker, true),
        Token::OpenBracket => array(parser, marker),
        Token::OpenBrace => map(parser, marker),
        Token::OpenParen => pair_or_paren_expr(parser, marker),
        Token::ObjectKeyword => object(parser, marker),
        Token::IfKeyword => if_expr(parser, marker),
        Token::HintsKeyword => literal_hints(parser, marker),
        Token::InputKeyword => literal_input(parser, marker),
        Token::OutputKeyword => literal_output(parser, marker),
        t if ANY_IDENT.contains(t.into_raw()) => name_ref_expr(parser, marker),
        _ => unreachable!(),
    }
}

/// Parses an array literal expression.
fn array(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    bracketed_items!(parser, marker, Some(Token::Comma), EXPR_RECOVERY_SET, expr);
    Ok(marker.complete(parser, SyntaxKind::LiteralArrayNode))
}

/// Parses a map literal expression.
fn map(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    braced_items!(
        parser,
        marker,
        Some(Token::Comma),
        MAP_RECOVERY_SET,
        map_item
    );
    Ok(marker.complete(parser, SyntaxKind::LiteralMapNode))
}

/// Parses a single item in a literal map.
fn map_item(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_fn!(parser, marker, expr);
    expected!(parser, marker, Token::Colon);
    expected_fn!(parser, marker, expr);
    marker.complete(parser, SyntaxKind::LiteralMapItemNode);
    Ok(())
}

/// Parses a pair literal or parenthesized expression.
fn pair_or_paren_expr(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    let open_span = match parser.expect(Token::OpenParen) {
        Ok(span) => {
            parser.push_open_delimiter(span, Token::OpenParen);
            span
        }
        Err(e) => return Err((marker, e)),
    };

    expected_fn!(parser, marker, expr);

    if parser.next_if(Token::CloseParen).is_some() {
        parser.pop_open_delimiter();

        // This was actually a parenthesized expression.
        return Ok(marker.complete(parser, SyntaxKind::ParenthesizedExprNode));
    }

    // At this point, it must be a pair literal
    expected!(parser, marker, Token::Comma);
    expected_fn!(parser, marker, expr);

    match parser.next() {
        Some((Token::CloseParen, _)) => {
            parser.pop_open_delimiter();
            Ok(marker.complete(parser, SyntaxKind::LiteralPairNode))
        }
        found => Err((
            marker,
            parser.unmatched(
                Token::OpenParen.describe(),
                open_span,
                Token::CloseParen.describe(),
                found,
            ),
        )),
    }
}

/// Parses an object literal expression.
fn object(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    parser.require(Token::ObjectKeyword);
    braced_items!(
        parser,
        marker,
        Some(Token::Comma),
        LITERAL_OBJECT_RECOVERY_SET,
        object_item
    );
    Ok(marker.complete(parser, SyntaxKind::LiteralObjectNode))
}

/// Parses a single item in a literal object.
fn object_item(parser: &mut Parser<'_>, marker: Marker) -> Result<(), (Marker, ParseDiagnostic)> {
    let Some(marker) = object_item_inner(
        |parser, marker| {
            // NOTE: This can't use `ident!()`, see <https://github.com/openwdl/wdl/pull/793>
            expected_in!(parser, marker, ANY_IDENT, "object key");
            parser.update_last_token_kind(SyntaxKind::Ident);
            Ok(marker)
        },
        parser,
        marker,
    )?
    else {
        return Ok(());
    };

    marker.complete(parser, SyntaxKind::LiteralObjectItemNode);
    Ok(())
}

/// Shared logic between [`object_item()`] and [`struct_item()`].
fn object_item_inner<F>(
    parse_ident: F,
    parser: &mut Parser<'_>,
    mut marker: Marker,
) -> Result<Option<Marker>, (Marker, ParseDiagnostic)>
where
    F: FnOnce(&mut Parser<'_>, Marker) -> Result<Marker, (Marker, ParseDiagnostic)>,
{
    marker = parse_ident(parser, marker)?;

    // Manual recovery here, so that we don't prematurely close the
    // struct/object literal on incomplete items.
    //
    // For example, bubbling up a missing colon error (`Person { name }`) would
    // cause the `name` identifier to end up *outside* of the struct literal.
    if let Err(e) = parser.expect(Token::Colon) {
        if matches!(parser.peek(), Some((Token::CloseBrace | Token::Comma, _))) {
            parser.recover(e);
            marker.abandon(parser);
            return Ok(None);
        }
        return Err((marker, e));
    }

    let inner = parser.start();
    if let Err((inner, e)) = expr(parser, inner) {
        inner.abandon(parser);
        parser.recover(e);
        marker.abandon(parser);
        return Ok(None);
    }

    Ok(Some(marker))
}

/// Parses a name reference expression, literal struct expression, or call
/// expression.
fn name_ref_expr(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    expected_in!(parser, marker, ANY_IDENT, "identifier");
    parser.update_last_token_kind(SyntaxKind::Ident);

    // Check for call expression
    if let Some((Token::OpenParen, _)) = parser.peek() {
        return call_expr(parser, marker);
    }

    // To disambiguate between a name reference and a struct literal,
    // peek ahead for `{`.
    if let Some((Token::OpenBrace, _)) = parser.peek() {
        braced_items!(
            parser,
            marker,
            Some(Token::Comma),
            LITERAL_OBJECT_RECOVERY_SET, // same as literal objects
            literal_struct_item
        );
        return Ok(marker.complete(parser, SyntaxKind::LiteralStructNode));
    }

    // This is a name reference.
    Ok(marker.complete(parser, SyntaxKind::NameRefExprNode))
}

/// Parses a single item in a literal struct.
fn literal_struct_item(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    let Some(marker) = object_item_inner(
        |parser, marker| {
            ident!(parser, marker, "struct member name");
            Ok(marker)
        },
        parser,
        marker,
    )?
    else {
        return Ok(());
    };

    marker.complete(parser, SyntaxKind::LiteralStructItemNode);
    Ok(())
}

/// Parses an `if` expression.
fn if_expr(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    parser.require(Token::IfKeyword);
    expected_fn!(parser, marker, expr);
    expected!(parser, marker, Token::ThenKeyword);
    expected_fn!(parser, marker, expr);
    expected!(parser, marker, Token::ElseKeyword);
    expected_fn!(parser, marker, expr);
    Ok(marker.complete(parser, SyntaxKind::IfExprNode))
}

/// Parses a literal hints.
fn literal_hints(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    parser.require(Token::HintsKeyword);
    braced_items!(
        parser,
        marker,
        Some(Token::Comma),
        HINTS_ITEM_RECOVERY_SET,
        literal_hints_item
    );
    Ok(marker.complete(parser, SyntaxKind::LiteralHintsNode))
}

/// Parses a literal hints item.
fn literal_hints_item(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    expected_in!(parser, marker, ANY_IDENT, "hint key");
    parser.update_last_token_kind(SyntaxKind::Ident);
    expected!(parser, marker, Token::Colon);
    expected_fn!(parser, marker, expr);
    marker.complete(parser, SyntaxKind::LiteralHintsItemNode);
    Ok(())
}

/// Parses a literal input.
fn literal_input(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    parser.require(Token::InputKeyword);
    braced_items!(
        parser,
        marker,
        Some(Token::Comma),
        LITERAL_INPUT_ITEM_RECOVERY_SET,
        literal_input_item
    );
    Ok(marker.complete(parser, SyntaxKind::LiteralInputNode))
}

/// Parses a literal input item.
fn literal_input_item(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    ident!(parser, marker, "input key");

    while parser.next_if(Token::Dot).is_some() {
        ident!(parser, marker, "struct member name");
    }

    expected!(parser, marker, Token::Colon);
    expected_fn!(parser, marker, expr);
    marker.complete(parser, SyntaxKind::LiteralInputItemNode);
    Ok(())
}

/// Parses a literal output.
fn literal_output(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    parser.require(Token::OutputKeyword);
    braced_items!(
        parser,
        marker,
        Some(Token::Comma),
        LITERAL_OUTPUT_ITEM_RECOVERY_SET,
        literal_output_item
    );
    Ok(marker.complete(parser, SyntaxKind::LiteralOutputNode))
}

/// Parses a literal output item.
fn literal_output_item(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<(), (Marker, ParseDiagnostic)> {
    ident!(parser, marker, "output key");

    while parser.next_if(Token::Dot).is_some() {
        ident!(parser, marker, "struct member name");
    }

    expected!(parser, marker, Token::Colon);
    expected_fn!(parser, marker, expr);
    marker.complete(parser, SyntaxKind::LiteralOutputItemNode);
    Ok(())
}

/// Parses a call expression.
fn call_expr(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    paren_items!(parser, marker, Some(Token::Comma), EXPR_RECOVERY_SET, expr);
    Ok(marker.complete(parser, SyntaxKind::CallExprNode))
}

/// Parses an index expression.
fn index_expr(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    bracketed!(parser, marker, |parser, _| {
        expected_fn!(parser, expr);
        Ok(())
    });
    Ok(marker.complete(parser, SyntaxKind::IndexExprNode))
}

/// Parses an access expression.
fn access_expr(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    parser.require(Token::Dot);
    expected_in!(parser, marker, ANY_IDENT, "name");
    parser.update_last_token_kind(SyntaxKind::Ident);
    Ok(marker.complete(parser, SyntaxKind::AccessExprNode))
}

/// Parses an unwrap expression.
fn unwrap_expr(
    parser: &mut Parser<'_>,
    marker: Marker,
) -> Result<CompletedMarker, (Marker, ParseDiagnostic)> {
    parser.require(Token::Exclamation);
    Ok(marker.complete(parser, SyntaxKind::UnwrapExprNode))
}

/// An operator associativity.
enum Associativity {
    /// The operator has left-associativity.
    Left,
    /// The operator has right-associativity.
    Right,
}

/// Determines the precedence of a prefix operator.
///
/// See: <https://github.com/openwdl/wdl/blob/wdl-1.1/SPEC.md#operator-precedence-table>
fn prefix_precedence(token: Token) -> (u8, SyntaxKind, Associativity) {
    use Associativity::*;
    use SyntaxKind::*;
    match token {
        Token::Exclamation => (8, LogicalNotExprNode, Right),
        Token::Minus => (8, NegationExprNode, Right),
        // As paren expression is ambiguous with a pair literal expression,
        // this is handled in `atom_expr`
        // Token::OpenParen => 11,
        _ => panic!("unknown prefix operator token"),
    }
}

/// Determines the precedence of an infix operator.
///
/// <https://github.com/openwdl/wdl/blob/wdl-1.1/SPEC.md#operator-precedence-table>
fn infix_precedence(token: Token) -> (u8, SyntaxKind, Associativity) {
    use Associativity::*;
    use SyntaxKind::*;
    match token {
        Token::LogicalOr => (1, LogicalOrExprNode, Left),
        Token::LogicalAnd => (2, LogicalAndExprNode, Left),
        Token::Equal => (3, EqualityExprNode, Left),
        Token::NotEqual => (3, InequalityExprNode, Left),
        Token::Less => (4, LessExprNode, Left),
        Token::LessEqual => (4, LessEqualExprNode, Left),
        Token::Greater => (4, GreaterExprNode, Left),
        Token::GreaterEqual => (4, GreaterEqualExprNode, Left),
        Token::Plus => (5, AdditionExprNode, Left),
        Token::Minus => (5, SubtractionExprNode, Left),
        Token::Asterisk => (6, MultiplicationExprNode, Left),
        Token::Slash => (6, DivisionExprNode, Left),
        Token::Percent => (6, ModuloExprNode, Left),
        Token::Exponentiation => (7, ExponentiationExprNode, Left),
        _ => panic!("unknown infix operator token"),
    }
}

/// Determines the precedence of a postfix operator.
///
/// <https://github.com/openwdl/wdl/blob/v1.3.0/SPEC.md#operator-precedence-table>
///
/// The precedence of the unwrap operator (`!`) is defined by
/// <https://github.com/openwdl/wdl/pull/777>, which has not yet been ratified.
fn postfix_precedence(token: Token) -> u8 {
    // All postfix operators are left-associative
    match token {
        Token::Exclamation => 9,
        Token::OpenParen => 10,
        Token::OpenBracket => 11,
        Token::Dot => 12,
        _ => panic!("unknown postfix operator token"),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use crate::SyntaxKind;
    use crate::SyntaxTree;

    fn assert_failed_symbolic_import_recovery(
        source: &str,
        expected_diag_substring: &str,
        expected_surviving_node: SyntaxKind,
    ) {
        let (tree, diagnostics) = SyntaxTree::parse(source, None);
        let root = tree.root();

        assert_eq!(root.text().to_string(), source, "CST must be lossless");
        assert_eq!(
            diagnostics.len(),
            1,
            "expected exactly one diagnostic, got: {diagnostics:#?}"
        );
        assert!(
            diagnostics[0].message().contains(expected_diag_substring),
            "expected diagnostic containing `{expected_diag_substring}`, got: `{}`",
            diagnostics[0].message()
        );
        assert!(
            !diagnostics[0].message().contains("unknown token"),
            "must not emit duplicate unknown-token diagnostic: {diagnostics:#?}"
        );

        let all_kinds: Vec<_> = root.descendants().map(|n| n.kind()).collect();
        assert!(
            !all_kinds.contains(&SyntaxKind::ImportStatementNode),
            "broken import must not produce an ImportStatementNode: {tree:#?}"
        );
        assert!(
            !all_kinds.contains(&SyntaxKind::SymbolicModulePathNode),
            "broken import must not leave an orphaned SymbolicModulePathNode: {tree:#?}"
        );
        assert!(
            root.children().any(|n| n.kind() == expected_surviving_node),
            "expected surviving `{expected_surviving_node:?}` node under root: {tree:#?}"
        );
    }

    #[test]
    fn symbolic_path_embedded_nul_byte_in_second_component() {
        assert_failed_symbolic_import_recovery(
            "version 1.4\n\nimport openwdl/foo\0bar\ntask ok { command <<<>>> }\n",
            r"foo\0bar",
            SyntaxKind::TaskDefinitionNode,
        );
    }

    #[test]
    fn symbolic_path_leading_nul_byte() {
        assert_failed_symbolic_import_recovery(
            "version 1.4\n\nimport \0foo/csvkit\ntask ok { command <<<>>> }\n",
            r"\0foo",
            SyntaxKind::TaskDefinitionNode,
        );
    }

    #[test]
    fn symbolic_path_wildcard_leading_nul_byte() {
        assert_failed_symbolic_import_recovery(
            "version 1.4\n\nimport * from \0foo/csvkit\ntask ok { command <<<>>> }\n",
            r"\0foo",
            SyntaxKind::TaskDefinitionNode,
        );
    }

    #[test]
    fn symbolic_path_spaced_slash() {
        assert_failed_symbolic_import_recovery(
            "version 1.4\n\nimport openwdl / csvkit\ntask ok { command <<<>>> }\n",
            "whitespace is not allowed inside a symbolic module path",
            SyntaxKind::TaskDefinitionNode,
        );
    }

    #[test]
    fn symbolic_path_leading_underscore() {
        assert_failed_symbolic_import_recovery(
            "version 1.4\n\nimport _foo/csvkit\ntask ok { command <<<>>> }\n",
            "`_foo`",
            SyntaxKind::TaskDefinitionNode,
        );
    }

    #[test]
    fn symbolic_path_wildcard_leading_underscore() {
        assert_failed_symbolic_import_recovery(
            "version 1.4\n\nimport * from _foo/csvkit\ntask ok { command <<<>>> }\n",
            "`_foo`",
            SyntaxKind::TaskDefinitionNode,
        );
    }

    #[test]
    fn symbolic_path_same_line_dangling_keyword() {
        assert_failed_symbolic_import_recovery(
            "version 1.4\n\nimport openwdl/ task\nworkflow ok {}\n",
            "whitespace is not allowed inside a symbolic module path",
            SyntaxKind::WorkflowDefinitionNode,
        );
    }
}
