//! V1 AST representation for expressions.

use rowan::NodeOrToken;
use wdl_grammar::lexer::v1::EscapeToken;
use wdl_grammar::lexer::v1::Logos;

use super::Minus;
use super::ObjectKeyword;
use crate::AstNode;
use crate::AstToken;
use crate::Ident;
use crate::SyntaxKind;
use crate::SyntaxNode;
use crate::SyntaxToken;
use crate::TreeNode;
use crate::TreeToken;

/// Represents an expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub enum Expr<N: TreeNode = SyntaxNode> {
    /// The expression is a literal.
    Literal(LiteralExpr<N>),
    /// The expression is a name reference.
    NameRef(NameRefExpr<N>),
    /// The expression is a parenthesized expression.
    Parenthesized(ParenthesizedExpr<N>),
    /// The expression is an `if` expression.
    If(IfExpr<N>),
    /// The expression is a "logical not" expression.
    LogicalNot(LogicalNotExpr<N>),
    /// The expression is a negation expression.
    Negation(NegationExpr<N>),
    /// The expression is a "logical or" expression.
    LogicalOr(LogicalOrExpr<N>),
    /// The expression is a "logical and" expression.
    LogicalAnd(LogicalAndExpr<N>),
    /// The expression is an equality expression.
    Equality(EqualityExpr<N>),
    /// The expression is an inequality expression.
    Inequality(InequalityExpr<N>),
    /// The expression is a "less than" expression.
    Less(LessExpr<N>),
    /// The expression is a "less than or equal to" expression.
    LessEqual(LessEqualExpr<N>),
    /// The expression is a "greater" expression.
    Greater(GreaterExpr<N>),
    /// The expression is a "greater than or equal to" expression.
    GreaterEqual(GreaterEqualExpr<N>),
    /// The expression is an addition expression.
    Addition(AdditionExpr<N>),
    /// The expression is a subtraction expression.
    Subtraction(SubtractionExpr<N>),
    /// The expression is a multiplication expression.
    Multiplication(MultiplicationExpr<N>),
    /// The expression is a division expression.
    Division(DivisionExpr<N>),
    /// The expression is a modulo expression.
    Modulo(ModuloExpr<N>),
    /// The expression is an exponentiation expression.
    Exponentiation(ExponentiationExpr<N>),
    /// The expression is a call expression.
    Call(CallExpr<N>),
    /// The expression is an index expression.
    Index(IndexExpr<N>),
    /// The expression is a member access expression.
    Access(AccessExpr<N>),
    /// The expression is an unwrap expression.
    Unwrap(UnwrapExpr<N>),
}

impl<N: TreeNode> Expr<N> {
    enum_accessors! {
        Expr {
            literal: Literal(LiteralExpr<N>),
            name_ref: NameRef(NameRefExpr<N>),
            parenthesized: Parenthesized(ParenthesizedExpr<N>),
            if: If(IfExpr<N>),
            logical_not: LogicalNot(LogicalNotExpr<N>),
            negation: Negation(NegationExpr<N>),
            logical_or: LogicalOr(LogicalOrExpr<N>),
            logical_and: LogicalAnd(LogicalAndExpr<N>),
            equality: Equality(EqualityExpr<N>),
            inequality: Inequality(InequalityExpr<N>),
            less: Less(LessExpr<N>),
            less_equal: LessEqual(LessEqualExpr<N>),
            greater: Greater(GreaterExpr<N>),
            greater_equal: GreaterEqual(GreaterEqualExpr<N>),
            addition: Addition(AdditionExpr<N>),
            subtraction: Subtraction(SubtractionExpr<N>),
            multiplication: Multiplication(MultiplicationExpr<N>),
            division: Division(DivisionExpr<N>),
            modulo: Modulo(ModuloExpr<N>),
            exponentiation: Exponentiation(ExponentiationExpr<N>),
            call: Call(CallExpr<N>),
            index: Index(IndexExpr<N>),
            access: Access(AccessExpr<N>),
            unwrap: Unwrap(UnwrapExpr<N>),
        }
    }

    /// Finds the first child that can be cast to an [`Expr`].
    pub fn child(node: &N) -> Option<Self> {
        node.children().find_map(Self::cast)
    }

    /// Finds all children that can be cast to an [`Expr`].
    pub fn children(node: &N) -> impl Iterator<Item = Self> + use<'_, N> {
        node.children().filter_map(Self::cast)
    }

    /// Determines if the expression is an empty array literal or any number of
    /// parenthesized expressions that terminate with an empty array literal.
    pub fn is_empty_array_literal(&self) -> bool {
        if let Self::Literal(LiteralExpr::Array(expr)) = self.clone().strip_parenthesized() {
            return expr.elements().next().is_none();
        }

        false
    }

    /// Strip all layers of [`Expr::Parenthesized`] and return the inner
    /// expression.
    pub fn strip_parenthesized(mut self) -> Self {
        while let Self::Parenthesized(inner) = self {
            self = inner.expr();
        }
        self
    }
}

impl<N: TreeNode> AstNode<N> for Expr<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        if LiteralExpr::<N>::can_cast(kind) {
            return true;
        }

        matches!(
            kind,
            SyntaxKind::NameRefExprNode
                | SyntaxKind::ParenthesizedExprNode
                | SyntaxKind::IfExprNode
                | SyntaxKind::LogicalNotExprNode
                | SyntaxKind::NegationExprNode
                | SyntaxKind::LogicalOrExprNode
                | SyntaxKind::LogicalAndExprNode
                | SyntaxKind::EqualityExprNode
                | SyntaxKind::InequalityExprNode
                | SyntaxKind::LessExprNode
                | SyntaxKind::LessEqualExprNode
                | SyntaxKind::GreaterExprNode
                | SyntaxKind::GreaterEqualExprNode
                | SyntaxKind::AdditionExprNode
                | SyntaxKind::SubtractionExprNode
                | SyntaxKind::MultiplicationExprNode
                | SyntaxKind::DivisionExprNode
                | SyntaxKind::ModuloExprNode
                | SyntaxKind::ExponentiationExprNode
                | SyntaxKind::CallExprNode
                | SyntaxKind::IndexExprNode
                | SyntaxKind::AccessExprNode
                | SyntaxKind::UnwrapExprNode
        )
    }

    fn cast(inner: N) -> Option<Self> {
        if LiteralExpr::<N>::can_cast(inner.kind()) {
            return LiteralExpr::cast(inner).map(Self::Literal);
        }

        match inner.kind() {
            SyntaxKind::NameRefExprNode => Some(Self::NameRef(NameRefExpr(inner))),
            SyntaxKind::ParenthesizedExprNode => {
                Some(Self::Parenthesized(ParenthesizedExpr(inner)))
            }
            SyntaxKind::IfExprNode => Some(Self::If(IfExpr(inner))),
            SyntaxKind::LogicalNotExprNode => Some(Self::LogicalNot(LogicalNotExpr(inner))),
            SyntaxKind::NegationExprNode => Some(Self::Negation(NegationExpr(inner))),
            SyntaxKind::LogicalOrExprNode => Some(Self::LogicalOr(LogicalOrExpr(inner))),
            SyntaxKind::LogicalAndExprNode => Some(Self::LogicalAnd(LogicalAndExpr(inner))),
            SyntaxKind::EqualityExprNode => Some(Self::Equality(EqualityExpr(inner))),
            SyntaxKind::InequalityExprNode => Some(Self::Inequality(InequalityExpr(inner))),
            SyntaxKind::LessExprNode => Some(Self::Less(LessExpr(inner))),
            SyntaxKind::LessEqualExprNode => Some(Self::LessEqual(LessEqualExpr(inner))),
            SyntaxKind::GreaterExprNode => Some(Self::Greater(GreaterExpr(inner))),
            SyntaxKind::GreaterEqualExprNode => Some(Self::GreaterEqual(GreaterEqualExpr(inner))),
            SyntaxKind::AdditionExprNode => Some(Self::Addition(AdditionExpr(inner))),
            SyntaxKind::SubtractionExprNode => Some(Self::Subtraction(SubtractionExpr(inner))),
            SyntaxKind::MultiplicationExprNode => {
                Some(Self::Multiplication(MultiplicationExpr(inner)))
            }
            SyntaxKind::DivisionExprNode => Some(Self::Division(DivisionExpr(inner))),
            SyntaxKind::ModuloExprNode => Some(Self::Modulo(ModuloExpr(inner))),
            SyntaxKind::ExponentiationExprNode => {
                Some(Self::Exponentiation(ExponentiationExpr(inner)))
            }
            SyntaxKind::CallExprNode => Some(Self::Call(CallExpr(inner))),
            SyntaxKind::IndexExprNode => Some(Self::Index(IndexExpr(inner))),
            SyntaxKind::AccessExprNode => Some(Self::Access(AccessExpr(inner))),
            SyntaxKind::UnwrapExprNode => Some(Self::Unwrap(UnwrapExpr(inner))),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        match self {
            Self::Literal(l) => l.inner(),
            Self::NameRef(n) => &n.0,
            Self::Parenthesized(p) => &p.0,
            Self::If(i) => &i.0,
            Self::LogicalNot(n) => &n.0,
            Self::Negation(n) => &n.0,
            Self::LogicalOr(o) => &o.0,
            Self::LogicalAnd(a) => &a.0,
            Self::Equality(e) => &e.0,
            Self::Inequality(i) => &i.0,
            Self::Less(l) => &l.0,
            Self::LessEqual(l) => &l.0,
            Self::Greater(g) => &g.0,
            Self::GreaterEqual(g) => &g.0,
            Self::Addition(a) => &a.0,
            Self::Subtraction(s) => &s.0,
            Self::Multiplication(m) => &m.0,
            Self::Division(d) => &d.0,
            Self::Modulo(m) => &m.0,
            Self::Exponentiation(e) => &e.0,
            Self::Call(c) => &c.0,
            Self::Index(i) => &i.0,
            Self::Access(a) => &a.0,
            Self::Unwrap(u) => &u.0,
        }
    }
}

/// Represents a literal expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub enum LiteralExpr<N: TreeNode = SyntaxNode> {
    /// The literal is a `Boolean`.
    Boolean(LiteralBoolean<N>),
    /// The literal is an `Int`.
    Integer(LiteralInteger<N>),
    /// The literal is a `Float`.
    Float(LiteralFloat<N>),
    /// The literal is a `String`.
    String(LiteralString<N>),
    /// The literal is an `Array`.
    Array(LiteralArray<N>),
    /// The literal is a `Pair`.
    Pair(LiteralPair<N>),
    /// The literal is a `Map`.
    Map(LiteralMap<N>),
    /// The literal is an `Object`.
    Object(LiteralObject<N>),
    /// The literal is a struct.
    Struct(LiteralStruct<N>),
    /// The literal is a `None`.
    #[cfg_attr(feature = "unstable-python", pyo3(name = "None_"))]
    None(LiteralNone<N>),
    /// The literal is a `hints`.
    Hints(LiteralHints<N>),
    /// The literal is an `input`.
    Input(LiteralInput<N>),
    /// The literal is an `output`.
    Output(LiteralOutput<N>),
}

impl<N: TreeNode> LiteralExpr<N> {
    enum_accessors! {
        LiteralExpr {
            boolean: Boolean(LiteralBoolean<N>),
            integer: Integer(LiteralInteger<N>),
            float: Float(LiteralFloat<N>),
            string: String(LiteralString<N>),
            array: Array(LiteralArray<N>),
            pair: Pair(LiteralPair<N>),
            map: Map(LiteralMap<N>),
            object: Object(LiteralObject<N>),
            struct: Struct(LiteralStruct<N>),
            none: None(LiteralNone<N>),
            hints: Hints(LiteralHints<N>),
            input: Input(LiteralInput<N>),
            output: Output(LiteralOutput<N>),
        }
    }

    /// Returns whether or not the given syntax kind can be cast to
    /// [`LiteralExpr`].
    pub fn can_cast(kind: SyntaxKind) -> bool {
        matches!(
            kind,
            SyntaxKind::LiteralBooleanNode
                | SyntaxKind::LiteralIntegerNode
                | SyntaxKind::LiteralFloatNode
                | SyntaxKind::LiteralStringNode
                | SyntaxKind::LiteralArrayNode
                | SyntaxKind::LiteralPairNode
                | SyntaxKind::LiteralMapNode
                | SyntaxKind::LiteralObjectNode
                | SyntaxKind::LiteralStructNode
                | SyntaxKind::LiteralNoneNode
                | SyntaxKind::LiteralHintsNode
                | SyntaxKind::LiteralInputNode
                | SyntaxKind::LiteralOutputNode
        )
    }

    /// Casts the given node to [`LiteralExpr`].
    ///
    /// Returns `None` if the node cannot be cast.
    pub fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralBooleanNode => Some(Self::Boolean(
                LiteralBoolean::cast(inner).expect("literal boolean to cast"),
            )),
            SyntaxKind::LiteralIntegerNode => Some(Self::Integer(
                LiteralInteger::cast(inner).expect("literal integer to cast"),
            )),
            SyntaxKind::LiteralFloatNode => Some(Self::Float(
                LiteralFloat::cast(inner).expect("literal float to cast"),
            )),
            SyntaxKind::LiteralStringNode => Some(Self::String(
                LiteralString::cast(inner).expect("literal string to cast"),
            )),
            SyntaxKind::LiteralArrayNode => Some(Self::Array(
                LiteralArray::cast(inner).expect("literal array to cast"),
            )),
            SyntaxKind::LiteralPairNode => Some(Self::Pair(
                LiteralPair::cast(inner).expect("literal pair to cast"),
            )),
            SyntaxKind::LiteralMapNode => Some(Self::Map(
                LiteralMap::cast(inner).expect("literal map to case"),
            )),
            SyntaxKind::LiteralObjectNode => Some(Self::Object(
                LiteralObject::cast(inner).expect("literal object to cast"),
            )),
            SyntaxKind::LiteralStructNode => Some(Self::Struct(
                LiteralStruct::cast(inner).expect("literal struct to cast"),
            )),
            SyntaxKind::LiteralNoneNode => Some(Self::None(
                LiteralNone::cast(inner).expect("literal none to cast"),
            )),
            SyntaxKind::LiteralHintsNode => Some(Self::Hints(
                LiteralHints::cast(inner).expect("literal hints to cast"),
            )),
            SyntaxKind::LiteralInputNode => Some(Self::Input(
                LiteralInput::cast(inner).expect("literal input to cast"),
            )),
            SyntaxKind::LiteralOutputNode => Some(Self::Output(
                LiteralOutput::cast(inner).expect("literal output to cast"),
            )),
            _ => None,
        }
    }

    /// Gets a reference to the inner node.
    pub fn inner(&self) -> &N {
        match self {
            Self::Boolean(e) => e.inner(),
            Self::Integer(e) => e.inner(),
            Self::Float(e) => e.inner(),
            Self::String(e) => e.inner(),
            Self::Array(e) => e.inner(),
            Self::Pair(e) => e.inner(),
            Self::Map(e) => e.inner(),
            Self::Object(e) => e.inner(),
            Self::Struct(e) => e.inner(),
            Self::None(e) => e.inner(),
            Self::Hints(e) => e.inner(),
            Self::Input(e) => e.inner(),
            Self::Output(e) => e.inner(),
        }
    }

    /// Finds the first child that can be cast to a [`LiteralExpr`].
    pub fn child(node: &N) -> Option<Self> {
        node.children().find_map(Self::cast)
    }

    /// Finds all children that can be cast to a [`LiteralExpr`].
    pub fn children(node: &N) -> impl Iterator<Item = Self> + use<'_, N> {
        node.children().filter_map(Self::cast)
    }
}

/// Represents a literal boolean.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralBoolean<N: TreeNode = SyntaxNode>(pub(super) N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralBoolean<N> {
    /// Gets the value of the literal boolean.
    pub fn value(&self) -> bool {
        self.0
            .children_with_tokens()
            .find_map(|c| {
                c.into_token().and_then(|t| match t.kind() {
                    SyntaxKind::TrueKeyword => Some(true),
                    SyntaxKind::FalseKeyword => Some(false),
                    _ => None,
                })
            })
            .expect("`true` or `false` keyword should be present")
    }
}

impl<N: TreeNode> AstNode<N> for LiteralBoolean<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralBooleanNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralBooleanNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents an integer token.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct Integer<T: TreeToken = SyntaxToken>(T);

impl<T: TreeToken> AstToken<T> for Integer<T> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::Integer
    }

    fn cast(inner: T) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::Integer => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &T {
        &self.0
    }
}

/// Represents a literal integer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralInteger<N: TreeNode = SyntaxNode>(pub(super) N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralInteger<N> {
    /// Gets the minus token for the literal integer.
    ///
    /// A minus token *only* occurs in metadata sections, where
    /// expressions are not allowed and a prefix `-` is included
    /// in the literal integer itself.
    ///
    /// Otherwise, a prefix `-` would be a negation expression and not
    /// part of the literal integer.
    pub fn minus(&self) -> Option<Minus<N::Token>> {
        self.token()
    }

    /// Gets the integer token for the literal.
    pub fn integer(&self) -> Integer<N::Token> {
        self.token().expect("should have integer token")
    }

    /// Gets the value of the literal integer.
    ///
    /// Returns `None` if the value is out of range.
    pub fn value(&self) -> Option<i64> {
        let value = self.as_u64()?;

        // If there's a minus sign present, negate the value; this may
        // only occur in metadata sections
        if self.minus().is_some() {
            if value == (i64::MAX as u64) + 1 {
                return Some(i64::MIN);
            }

            return Some(-(value as i64));
        }

        if value == (i64::MAX as u64) + 1 {
            return None;
        }

        Some(value as i64)
    }

    /// Gets the negated value of the literal integer.
    ///
    /// Returns `None` if the resulting negation would overflow.
    ///
    /// This is used as part of negation expressions.
    pub fn negate(&self) -> Option<i64> {
        let value = self.as_u64()?;

        // Check for "double" negation
        if self.minus().is_some() {
            // Can't negate i64::MIN as that would overflow
            if value == (i64::MAX as u64) + 1 {
                return None;
            }

            return Some(value as i64);
        }

        if value == (i64::MAX as u64) + 1 {
            return Some(i64::MIN);
        }

        Some(-(value as i64))
    }

    /// Gets the unsigned representation of the literal integer.
    ///
    /// This returns `None` if the integer is out of range for a 64-bit signed
    /// integer, excluding `i64::MAX + 1` to allow for negation.
    fn as_u64(&self) -> Option<u64> {
        let token = self.integer();
        let text = token.text();
        let i = if text == "0" {
            0
        } else if text.starts_with("0x") || text.starts_with("0X") {
            u64::from_str_radix(&text[2..], 16).ok()?
        } else if text.starts_with("0o") || text.starts_with("0O") {
            u64::from_str_radix(&text[2..], 8).ok()?
        } else if text.starts_with("0b") || text.starts_with("0B") {
            u64::from_str_radix(&text[2..], 2).ok()?
        } else if text.starts_with('0') {
            u64::from_str_radix(text, 8).ok()?
        } else {
            text.parse::<u64>().ok()?
        };

        // Allow 1 more than the maximum to account for negation
        if i > (i64::MAX as u64) + 1 {
            None
        } else {
            Some(i)
        }
    }
}

impl<N: TreeNode> AstNode<N> for LiteralInteger<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralIntegerNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralIntegerNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a float token.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct Float<T: TreeToken = SyntaxToken>(T);

impl<T: TreeToken> AstToken<T> for Float<T> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::Float
    }

    fn cast(inner: T) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::Float => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &T {
        &self.0
    }
}

/// Represents a literal float.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralFloat<N: TreeNode = SyntaxNode>(pub(crate) N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralFloat<N> {
    /// Gets the minus token for the literal float.
    ///
    /// A minus token *only* occurs in metadata sections, where
    /// expressions are not allowed and a prefix `-` is included
    /// in the literal float itself.
    ///
    /// Otherwise, a prefix `-` would be a negation expression and not
    /// part of the literal float.
    pub fn minus(&self) -> Option<Minus<N::Token>> {
        self.token()
    }

    /// Gets the float token for the literal.
    pub fn float(&self) -> Float<N::Token> {
        self.token().expect("should have float token")
    }

    /// Gets the value of the literal float.
    ///
    /// Returns `None` if the literal value is not in range.
    pub fn value(&self) -> Option<f64> {
        self.float()
            .text()
            .parse()
            .ok()
            .filter(|f: &f64| !f.is_infinite())
    }
}

impl<N: TreeNode> AstNode<N> for LiteralFloat<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralFloatNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralFloatNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents the kind of a literal string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub enum LiteralStringKind {
    /// The string is a single quoted string.
    SingleQuoted,
    /// The string is a double quoted string.
    DoubleQuoted,
    /// The string is a multi-line string.
    Multiline,
}

/// Represents a multi-line string that's been stripped of leading whitespace
/// and it's line continuations parsed. Placeholders are not changed and are
/// copied as-is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StrippedStringPart<N: TreeNode = SyntaxNode> {
    /// A textual part of the string.
    Text(String),
    /// A placeholder encountered in the string.
    Placeholder(Placeholder<N>),
}

/// Unescapes a multiline string.
///
/// This unescapes both line continuations and `\>` sequences.
fn unescape_multiline_string(s: &str) -> String {
    let mut result = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.peek() {
                Some('\r') => {
                    chars.next();
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                        while let Some(&next) = chars.peek() {
                            if next == ' ' || next == '\t' {
                                chars.next();
                                continue;
                            }

                            break;
                        }
                    } else {
                        result.push_str("\\\r");
                    }
                }
                Some('\n') => {
                    chars.next();
                    while let Some(&next) = chars.peek() {
                        if next == ' ' || next == '\t' {
                            chars.next();
                            continue;
                        }

                        break;
                    }
                }
                Some('\\') | Some('>') | Some('~') | Some('$') => {
                    result.push(chars.next().unwrap());
                }
                _ => {
                    result.push('\\');
                }
            },
            _ => {
                result.push(c);
            }
        }
    }
    result
}

/// Represents text of a [`LiteralString`] that contains no placeholders.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub enum LiteralStringText<T: TreeToken = SyntaxToken> {
    /// The entire string literal is represented with a single token.
    Token(StringText<T>),
    /// The string literal is empty.
    Empty,
}

impl<T: TreeToken> LiteralStringText<T> {
    /// Gets the text of the literal string.
    pub fn text(&self) -> &str {
        match self {
            Self::Token(token) => token.text(),
            Self::Empty => "",
        }
    }

    /// Unescapes the literal string text to the given buffer.
    ///
    /// If the string text contains invalid escape sequences, they are left
    /// as-is.
    pub fn unescape_to(&self, buffer: &mut String) {
        if let Self::Token(token) = self {
            token.unescape_to(buffer);
        }
    }
}

/// Represents a literal string.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralString<N: TreeNode = SyntaxNode>(pub(super) N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralString<N> {
    /// Gets the kind of the string literal.
    pub fn kind(&self) -> LiteralStringKind {
        self.0
            .children_with_tokens()
            .find_map(|c| {
                c.into_token().and_then(|t| match t.kind() {
                    SyntaxKind::SingleQuote => Some(LiteralStringKind::SingleQuoted),
                    SyntaxKind::DoubleQuote => Some(LiteralStringKind::DoubleQuoted),
                    SyntaxKind::OpenHeredoc => Some(LiteralStringKind::Multiline),
                    _ => None,
                })
            })
            .expect("string is missing opening token")
    }

    /// Determines if the literal is the empty string.
    pub fn is_empty(&self) -> bool {
        self.0
            .children_with_tokens()
            .filter_map(StringPart::cast)
            .next()
            .is_none()
    }

    /// Gets the parts of the string.
    ///
    /// A part may be literal text or an interpolated expression.
    pub fn parts(&self) -> impl Iterator<Item = StringPart<N>> + use<'_, N> {
        self.0.children_with_tokens().filter_map(StringPart::cast)
    }

    /// Gets the string text as [`LiteralStringText`] if the string is not
    /// interpolated (i.e. has no placeholders).
    pub fn text(&self) -> Option<LiteralStringText<N::Token>> {
        let mut parts = self.parts();
        match parts.next() {
            Some(StringPart::Text(part)) if parts.next().is_none() => {
                Some(LiteralStringText::Token(part))
            }
            Some(_) => None,
            None => Some(LiteralStringText::Empty),
        }
    }

    /// Strips leading whitespace from a multi-line string.
    ///
    /// This function will remove leading and trailing whitespace and handle
    /// unescaping the string.
    ///
    /// Returns `None` if not a multi-line string.
    #[cfg_attr(feature = "unstable-python", skip)]
    pub fn strip_whitespace(&self) -> Option<Vec<StrippedStringPart<N>>> {
        if self.kind() != LiteralStringKind::Multiline {
            return None;
        }

        // Unescape each line
        let mut result = Vec::new();
        for part in self.parts() {
            match part {
                StringPart::Text(text) => {
                    result.push(StrippedStringPart::Text(unescape_multiline_string(
                        text.text(),
                    )));
                }
                StringPart::Placeholder(placeholder) => {
                    result.push(StrippedStringPart::Placeholder(placeholder));
                }
            }
        }

        // Trim the first line
        let mut whole_first_line_trimmed = false;
        if let Some(StrippedStringPart::Text(text)) = result.first_mut() {
            let end_of_first_line = text.find('\n').map(|p| p + 1).unwrap_or(text.len());
            let line = &text[..end_of_first_line];
            let len = line.len() - line.trim_start().len();
            whole_first_line_trimmed = len == line.len();
            text.replace_range(..len, "");
        }

        // Trim the last line
        if let Some(StrippedStringPart::Text(text)) = result.last_mut() {
            if let Some(index) = text.rfind(|c| !matches!(c, ' ' | '\t')) {
                text.truncate(index + 1);
            } else {
                text.clear();
            }

            if text.ends_with('\n') {
                text.pop();
            }

            if text.ends_with('\r') {
                text.pop();
            }
        }

        // Now that the string has been unescaped and the first and last lines
        // trimmed, we can detect any leading whitespace and trim it.
        let mut leading_whitespace = usize::MAX;
        let mut parsing_leading_whitespace = true;
        let mut iter = result.iter().peekable();
        while let Some(part) = iter.next() {
            match part {
                StrippedStringPart::Text(text) => {
                    for (i, line) in text.lines().enumerate() {
                        if i > 0 {
                            parsing_leading_whitespace = true;
                        }

                        if parsing_leading_whitespace {
                            let mut ws_count = 0;
                            for c in line.chars() {
                                if c == ' ' || c == '\t' {
                                    ws_count += 1;
                                } else {
                                    break;
                                }
                            }

                            // Don't include blank lines in determining leading
                            // whitespace, unless
                            // the next part is a placeholder
                            if ws_count == line.len()
                                && iter
                                    .peek()
                                    .map(|p| !matches!(p, StrippedStringPart::Placeholder(_)))
                                    .unwrap_or(true)
                            {
                                continue;
                            }

                            leading_whitespace = leading_whitespace.min(ws_count);
                        }
                    }
                }
                StrippedStringPart::Placeholder(_) => {
                    parsing_leading_whitespace = false;
                }
            }
        }

        // Finally, strip the leading whitespace on each line
        // This is done in place using the `replace_range` method; the method
        // will internally do moves without allocations
        let mut strip_leading_whitespace = whole_first_line_trimmed;
        for part in &mut result {
            match part {
                StrippedStringPart::Text(text) => {
                    let mut offset = 0;
                    while let Some(next) = text[offset..].find('\n') {
                        let next = next + offset;
                        if offset > 0 {
                            strip_leading_whitespace = true;
                        }

                        if !strip_leading_whitespace {
                            offset = next + 1;
                            continue;
                        }

                        let line = &text[offset..next];
                        let line = line.strip_suffix('\r').unwrap_or(line);
                        let len = line.len().min(leading_whitespace);
                        text.replace_range(offset..offset + len, "");
                        offset = next + 1 - len;
                    }

                    // Replace any remaining text
                    if strip_leading_whitespace || offset > 0 {
                        let line = &text[offset..];
                        let line = line.strip_suffix('\r').unwrap_or(line);
                        let len = line.len().min(leading_whitespace);
                        text.replace_range(offset..offset + len, "");
                    }
                }
                StrippedStringPart::Placeholder(_) => {
                    strip_leading_whitespace = false;
                }
            }
        }

        Some(result)
    }
}

impl<N: TreeNode> AstNode<N> for LiteralString<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralStringNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralStringNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a part of a string.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub enum StringPart<N: TreeNode = SyntaxNode> {
    /// A textual part of the string.
    Text(StringText<N::Token>),
    /// A placeholder encountered in the string.
    Placeholder(Placeholder<N>),
}

impl<N: TreeNode> StringPart<N> {
    enum_accessors! {
        StringPart(unwrap) {
            text: Text(StringText<N::Token>),
            placeholder: Placeholder(Placeholder<N>),
        }
    }

    /// Casts the given syntax element to a string part.
    fn cast(element: NodeOrToken<N, N::Token>) -> Option<Self> {
        match element {
            NodeOrToken::Node(n) => Some(Self::Placeholder(Placeholder::cast(n)?)),
            NodeOrToken::Token(t) => Some(Self::Text(StringText::cast(t)?)),
        }
    }
}

/// Represents a textual part of a string.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct StringText<T: TreeToken = SyntaxToken>(T);

impl<T: TreeToken> StringText<T> {
    /// Unescapes the string text to the given buffer.
    ///
    /// If the string text contains invalid escape sequences, they are left
    /// as-is.
    pub fn unescape_to(&self, buffer: &mut String) {
        let text = self.0.text();
        let lexer = EscapeToken::lexer(text).spanned();
        for (token, span) in lexer {
            match token.expect("should lex") {
                EscapeToken::Valid => {
                    match &text[span] {
                        r"\\" => buffer.push('\\'),
                        r"\n" => buffer.push('\n'),
                        r"\r" => buffer.push('\r'),
                        r"\t" => buffer.push('\t'),
                        r"\'" => buffer.push('\''),
                        r#"\""# => buffer.push('"'),
                        r"\~" => buffer.push('~'),
                        r"\$" => buffer.push('$'),
                        _ => unreachable!("unexpected escape token"),
                    }
                    continue;
                }
                EscapeToken::ValidOctal => {
                    if let Some(c) = char::from_u32(
                        u32::from_str_radix(&text[span.start + 1..span.end], 8)
                            .expect("should be a valid octal number"),
                    ) {
                        buffer.push(c);
                        continue;
                    }
                }
                EscapeToken::ValidHex => {
                    buffer.push(
                        u8::from_str_radix(&text[span.start + 2..span.end], 16)
                            .expect("should be a valid hex number") as char,
                    );
                    continue;
                }
                EscapeToken::ValidUnicode => {
                    if let Some(c) = char::from_u32(
                        u32::from_str_radix(&text[span.start + 2..span.end], 16)
                            .expect("should be a valid hex number"),
                    ) {
                        buffer.push(c);
                        continue;
                    }
                }
                _ => {
                    // Write the token to the buffer below
                }
            }

            buffer.push_str(&text[span]);
        }
    }
}

impl<T: TreeToken> AstToken<T> for StringText<T> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralStringText
    }

    fn cast(inner: T) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralStringText => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &T {
        &self.0
    }
}

/// Represents a placeholder in a string or command.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct Placeholder<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> Placeholder<N> {
    /// Returns whether or not placeholder has a tilde (`~`) opening.
    ///
    /// If this method returns false, the opening was a dollar sign (`$`).
    pub fn has_tilde(&self) -> bool {
        self.0
            .children_with_tokens()
            .find_map(|c| {
                c.into_token().and_then(|t| match t.kind() {
                    SyntaxKind::PlaceholderOpen => Some(t.text().starts_with('~')),
                    _ => None,
                })
            })
            .expect("should have a placeholder open token")
    }

    /// Returns the placeholder open token (`${` or `~{`).
    #[cfg_attr(feature = "unstable-python", skip)]
    pub fn open(&self) -> N::Token {
        self.0
            .children_with_tokens()
            .find_map(|c| {
                c.into_token()
                    .and_then(|t| (t.kind() == SyntaxKind::PlaceholderOpen).then_some(t))
            })
            .expect("should have a placeholder open token")
    }

    /// Returns the placeholder close token (`}`).
    #[cfg_attr(feature = "unstable-python", skip)]
    pub fn close(&self) -> N::Token {
        self.0
            .children_with_tokens()
            .find_map(|c| {
                c.into_token()
                    .and_then(|t| (t.kind() == SyntaxKind::CloseBrace).then_some(t))
            })
            .expect("should have a close brace token")
    }

    /// Gets the option for the placeholder.
    pub fn option(&self) -> Option<PlaceholderOption<N>> {
        self.child()
    }

    /// Gets the placeholder expression.
    pub fn expr(&self) -> Expr<N> {
        Expr::child(&self.0).expect("placeholder should have an expression")
    }
}

impl<N: TreeNode> AstNode<N> for Placeholder<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::PlaceholderNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::PlaceholderNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a placeholder option.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub enum PlaceholderOption<N: TreeNode = SyntaxNode> {
    /// A `sep` option for specifying a delimiter for formatting arrays.
    Sep(SepOption<N>),
    /// A `default` option for substituting a default value for an undefined
    /// expression.
    Default(DefaultOption<N>),
    /// A `true/false` option for substituting a value depending on whether a
    /// boolean expression is true or false.
    TrueFalse(TrueFalseOption<N>),
}

impl<N: TreeNode> PlaceholderOption<N> {
    enum_accessors! {
        PlaceholderOption {
            sep: Sep(SepOption<N>),
            default: Default(DefaultOption<N>),
            true_false: TrueFalse(TrueFalseOption<N>),
        }
    }

    /// Finds the first child that can be cast to a [`PlaceholderOption`].
    pub fn child(node: &N) -> Option<Self> {
        node.children().find_map(Self::cast)
    }

    /// Finds all children that can be cast to a [`PlaceholderOption`].
    pub fn children(node: &N) -> impl Iterator<Item = Self> + use<'_, N> {
        node.children().filter_map(Self::cast)
    }
}

impl<N: TreeNode> AstNode<N> for PlaceholderOption<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        matches!(
            kind,
            SyntaxKind::PlaceholderSepOptionNode
                | SyntaxKind::PlaceholderDefaultOptionNode
                | SyntaxKind::PlaceholderTrueFalseOptionNode
        )
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::PlaceholderSepOptionNode => Some(Self::Sep(SepOption(inner))),
            SyntaxKind::PlaceholderDefaultOptionNode => Some(Self::Default(DefaultOption(inner))),
            SyntaxKind::PlaceholderTrueFalseOptionNode => {
                Some(Self::TrueFalse(TrueFalseOption(inner)))
            }
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        match self {
            Self::Sep(s) => &s.0,
            Self::Default(d) => &d.0,
            Self::TrueFalse(tf) => &tf.0,
        }
    }
}

/// Represents a `sep` option for a placeholder.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct SepOption<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> SepOption<N> {
    /// Gets the separator to use for formatting an array.
    pub fn separator(&self) -> LiteralString<N> {
        self.child()
            .expect("sep option should have a string literal")
    }
}

impl<N: TreeNode> AstNode<N> for SepOption<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::PlaceholderSepOptionNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::PlaceholderSepOptionNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a `default` option for a placeholder.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct DefaultOption<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> DefaultOption<N> {
    /// Gets the value to use for an undefined expression.
    pub fn value(&self) -> LiteralString<N> {
        self.child()
            .expect("default option should have a string literal")
    }
}

impl<N: TreeNode> AstNode<N> for DefaultOption<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::PlaceholderDefaultOptionNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::PlaceholderDefaultOptionNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a `true/false` option for a placeholder.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct TrueFalseOption<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> TrueFalseOption<N> {
    /// Gets the `true` and `false` values to use for a placeholder
    /// expression that evaluates to a boolean.
    ///
    /// The first value returned is the `true` value and the second
    /// value is the `false` value.
    pub fn values(&self) -> (LiteralString<N>, LiteralString<N>) {
        let mut true_value = None;
        let mut false_value = None;
        let mut found = None;
        let mut children = self.0.children_with_tokens();
        for child in children.by_ref() {
            match child {
                NodeOrToken::Token(t) if t.kind() == SyntaxKind::TrueKeyword => {
                    found = Some(true);
                }
                NodeOrToken::Token(t) if t.kind() == SyntaxKind::FalseKeyword => {
                    found = Some(false);
                }
                NodeOrToken::Node(n) if LiteralString::<N>::can_cast(n.kind()) => {
                    if found.expect("should have found true or false") {
                        assert!(true_value.is_none(), "multiple true values present");
                        true_value = Some(LiteralString(n));
                    } else {
                        assert!(false_value.is_none(), "multiple false values present");
                        false_value = Some(LiteralString(n));
                    }

                    if true_value.is_some() && false_value.is_some() {
                        break;
                    }
                }
                _ => continue,
            }
        }

        (
            true_value.expect("expected a true value to be present"),
            false_value.expect("expected a false value to be present`"),
        )
    }
}

impl<N: TreeNode> AstNode<N> for TrueFalseOption<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::PlaceholderTrueFalseOptionNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::PlaceholderTrueFalseOptionNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal array.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralArray<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralArray<N> {
    /// Gets the elements of the literal array.
    pub fn elements(&self) -> impl Iterator<Item = Expr<N>> + use<'_, N> {
        Expr::children(&self.0)
    }
}

impl<N: TreeNode> AstNode<N> for LiteralArray<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralArrayNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralArrayNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal pair.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralPair<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralPair<N> {
    /// Gets the first and second expressions in the literal pair.
    pub fn exprs(&self) -> (Expr<N>, Expr<N>) {
        let mut children = self.0.children().filter_map(Expr::cast);
        let left = children.next().expect("pair should have a left expression");
        let right = children
            .next()
            .expect("pair should have a right expression");
        (left, right)
    }
}

impl<N: TreeNode> AstNode<N> for LiteralPair<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralPairNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralPairNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal map.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralMap<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralMap<N> {
    /// Gets the items of the literal map.
    pub fn items(&self) -> impl Iterator<Item = LiteralMapItem<N>> + use<'_, N> {
        self.children()
    }
}

impl<N: TreeNode> AstNode<N> for LiteralMap<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralMapNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralMapNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal map item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralMapItem<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralMapItem<N> {
    /// Gets the key and the value of the item.
    pub fn key_value(&self) -> (Expr<N>, Expr<N>) {
        let mut children = Expr::children(&self.0);
        let key = children.next().expect("expected a key expression");
        let value = children.next().expect("expected a value expression");
        (key, value)
    }
}

impl<N: TreeNode> AstNode<N> for LiteralMapItem<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralMapItemNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralMapItemNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal object.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralObject<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralObject<N> {
    /// Gets the `object` keyword of the literal object.
    pub fn keyword(&self) -> ObjectKeyword<N::Token> {
        self.token().expect("object literal should have a keyword")
    }

    /// Gets the items of the literal object.
    pub fn items(&self) -> impl Iterator<Item = LiteralObjectItem<N>> + use<'_, N> {
        self.children()
    }
}

impl<N: TreeNode> AstNode<N> for LiteralObject<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralObjectNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralObjectNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Gets the name and value of a object or struct literal item.
fn name_value<N: TreeNode, T: AstNode<N>>(parent: &T) -> (Ident<N::Token>, Expr<N>) {
    let key = parent.token().expect("expected a key token");
    let value = Expr::child(parent.inner()).expect("expected a value expression");
    (key, value)
}

/// Represents a literal object item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralObjectItem<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralObjectItem<N> {
    /// Gets the name and the value of the item.
    pub fn name_value(&self) -> (Ident<N::Token>, Expr<N>) {
        name_value(self)
    }
}

impl<N: TreeNode> AstNode<N> for LiteralObjectItem<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralObjectItemNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralObjectItemNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal struct.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralStruct<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralStruct<N> {
    /// Gets the name of the struct.
    pub fn name(&self) -> Ident<N::Token> {
        self.token().expect("expected the struct to have a name")
    }

    /// Gets the items of the literal struct.
    pub fn items(&self) -> impl Iterator<Item = LiteralStructItem<N>> + use<'_, N> {
        self.children()
    }
}

impl<N: TreeNode> AstNode<N> for LiteralStruct<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralStructNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralStructNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal struct item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralStructItem<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralStructItem<N> {
    /// Gets the name and the value of the item.
    pub fn name_value(&self) -> (Ident<N::Token>, Expr<N>) {
        name_value(self)
    }
}

impl<N: TreeNode> AstNode<N> for LiteralStructItem<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralStructItemNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralStructItemNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralNone<N: TreeNode = SyntaxNode>(N);

impl<N: TreeNode> AstNode<N> for LiteralNone<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralNoneNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralNoneNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal `hints`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralHints<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralHints<N> {
    /// Gets the items of the literal hints.
    pub fn items(&self) -> impl Iterator<Item = LiteralHintsItem<N>> + use<'_, N> {
        self.children()
    }
}

impl<N: TreeNode> AstNode<N> for LiteralHints<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralHintsNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralHintsNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal hints item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralHintsItem<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralHintsItem<N> {
    /// Gets the name of the hints item.
    pub fn name(&self) -> Ident<N::Token> {
        self.token().expect("expected an item name")
    }

    /// Gets the expression of the hints item.
    pub fn expr(&self) -> Expr<N> {
        Expr::child(&self.0).expect("expected an item expression")
    }
}

impl<N: TreeNode> AstNode<N> for LiteralHintsItem<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralHintsItemNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralHintsItemNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal `input`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralInput<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralInput<N> {
    /// Gets the items of the literal input.
    pub fn items(&self) -> impl Iterator<Item = LiteralInputItem<N>> + use<'_, N> {
        self.children()
    }
}

impl<N: TreeNode> AstNode<N> for LiteralInput<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralInputNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralInputNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal input item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralInputItem<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralInputItem<N> {
    /// Gets the names of the input item.
    ///
    /// More than one name indicates a struct member path.
    pub fn names(&self) -> impl Iterator<Item = Ident<N::Token>> + use<'_, N> {
        self.0
            .children_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .filter_map(Ident::cast)
    }

    /// Gets the expression of the input item.
    pub fn expr(&self) -> Expr<N> {
        Expr::child(&self.0).expect("expected an item expression")
    }
}

impl<N: TreeNode> AstNode<N> for LiteralInputItem<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralInputItemNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralInputItemNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal `output`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralOutput<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralOutput<N> {
    /// Gets the items of the literal output.
    pub fn items(&self) -> impl Iterator<Item = LiteralOutputItem<N>> + use<'_, N> {
        self.children()
    }
}

impl<N: TreeNode> AstNode<N> for LiteralOutput<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralOutputNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralOutputNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a literal output item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct LiteralOutputItem<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> LiteralOutputItem<N> {
    /// Gets the names of the output item.
    ///
    /// More than one name indicates a struct member path.
    pub fn names(&self) -> impl Iterator<Item = Ident<N::Token>> + use<'_, N> {
        self.0
            .children_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .filter_map(Ident::cast)
    }

    /// Gets the expression of the output item.
    pub fn expr(&self) -> Expr<N> {
        Expr::child(&self.0).expect("expected an item expression")
    }
}

impl<N: TreeNode> AstNode<N> for LiteralOutputItem<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::LiteralOutputItemNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::LiteralOutputItemNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a name reference expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct NameRefExpr<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> NameRefExpr<N> {
    /// Gets the name being referenced.
    pub fn name(&self) -> Ident<N::Token> {
        self.token().expect("expected a name")
    }
}

impl<N: TreeNode> AstNode<N> for NameRefExpr<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::NameRefExprNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::NameRefExprNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents a parenthesized expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct ParenthesizedExpr<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> ParenthesizedExpr<N> {
    /// Gets the inner expression.
    pub fn expr(&self) -> Expr<N> {
        Expr::child(&self.0).expect("expected an inner expression")
    }
}

impl<N: TreeNode> AstNode<N> for ParenthesizedExpr<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::ParenthesizedExprNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::ParenthesizedExprNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents an `if` expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct IfExpr<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> IfExpr<N> {
    /// Gets the three expressions of the `if` expression
    ///
    /// The first expression is the conditional.
    /// The second expression is the `true` expression.
    /// The third expression is the `false` expression.
    pub fn exprs(&self) -> (Expr<N>, Expr<N>, Expr<N>) {
        let mut children = Expr::children(&self.0);
        let conditional = children
            .next()
            .expect("should have a conditional expression");
        let true_expr = children.next().expect("should have a `true` expression");
        let false_expr = children.next().expect("should have a `false` expression");
        (conditional, true_expr, false_expr)
    }
}

impl<N: TreeNode> AstNode<N> for IfExpr<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::IfExprNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::IfExprNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Used to declare a prefix expression.
macro_rules! prefix_expression {
    ($name:ident, $kind:ident, $desc:literal) => {
        #[doc = concat!("Represents a ", $desc, " expression.")]
        #[derive(Clone, Debug, PartialEq, Eq)]
        #[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
        pub struct $name<N: TreeNode = SyntaxNode>(N);

        #[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
        impl<N: TreeNode> $name<N> {
            /// Gets the operand expression.
            pub fn operand(&self) -> Expr<N> {
                Expr::child(&self.0).expect("expected an operand expression")
            }
        }

        impl<N: TreeNode> AstNode<N> for $name<N> {
            fn can_cast(kind: SyntaxKind) -> bool {
                kind == SyntaxKind::$kind
            }

            fn cast(inner: N) -> Option<Self> {
                match inner.kind() {
                    SyntaxKind::$kind => Some(Self(inner)),
                    _ => None,
                }
            }

            fn inner(&self) -> &N {
                &self.0
            }
        }
    };
}

/// Used to declare an infix expression.
macro_rules! infix_expression {
    ($name:ident, $kind:ident, $desc:literal) => {
        #[doc = concat!("Represents a ", $desc, " expression.")]
        #[derive(Clone, Debug, PartialEq, Eq)]
        #[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
        pub struct $name<N: TreeNode = SyntaxNode>(N);

        #[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
        impl<N: TreeNode> $name<N> {
            /// Gets the operands of the expression.
            pub fn operands(&self) -> (Expr<N>, Expr<N>) {
                let mut children = Expr::children(&self.0);
                let lhs = children.next().expect("expected a lhs expression");
                let rhs = children.next().expect("expected a rhs expression");
                (lhs, rhs)
            }
        }

        impl<N: TreeNode> AstNode<N> for $name<N> {
            fn can_cast(kind: SyntaxKind) -> bool {
                kind == SyntaxKind::$kind
            }

            fn cast(inner: N) -> Option<Self> {
                match inner.kind() {
                    SyntaxKind::$kind => Some(Self(inner)),
                    _ => None,
                }
            }

            fn inner(&self) -> &N {
                &self.0
            }
        }
    };
}

prefix_expression!(LogicalNotExpr, LogicalNotExprNode, "logical `not`");
prefix_expression!(NegationExpr, NegationExprNode, "negation");
infix_expression!(LogicalOrExpr, LogicalOrExprNode, "logical `or`");
infix_expression!(LogicalAndExpr, LogicalAndExprNode, "logical `and`");
infix_expression!(EqualityExpr, EqualityExprNode, "equality");
infix_expression!(InequalityExpr, InequalityExprNode, "inequality");
infix_expression!(LessExpr, LessExprNode, "less than");
infix_expression!(LessEqualExpr, LessEqualExprNode, "less than or equal to");
infix_expression!(GreaterExpr, GreaterExprNode, "greater than");
infix_expression!(
    GreaterEqualExpr,
    GreaterEqualExprNode,
    "greater than or equal to"
);
infix_expression!(AdditionExpr, AdditionExprNode, "addition");
infix_expression!(SubtractionExpr, SubtractionExprNode, "substitution");
infix_expression!(MultiplicationExpr, MultiplicationExprNode, "multiplication");
infix_expression!(DivisionExpr, DivisionExprNode, "division");
infix_expression!(ModuloExpr, ModuloExprNode, "modulo");
infix_expression!(ExponentiationExpr, ExponentiationExprNode, "exponentiation");

/// Represents a call expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct CallExpr<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> CallExpr<N> {
    /// Gets the call target expression.
    pub fn target(&self) -> Ident<N::Token> {
        self.token().expect("expected a target identifier")
    }

    /// Gets the call arguments.
    pub fn arguments(&self) -> impl Iterator<Item = Expr<N>> + use<'_, N> {
        Expr::children(&self.0)
    }
}

impl<N: TreeNode> AstNode<N> for CallExpr<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::CallExprNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::CallExprNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents an index expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct IndexExpr<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> IndexExpr<N> {
    /// Gets the operand and the index expressions.
    ///
    /// The first is the operand expression.
    /// The second is the index expression.
    pub fn operands(&self) -> (Expr<N>, Expr<N>) {
        let mut children = Expr::children(&self.0);
        let operand = children.next().expect("expected an operand expression");
        let index = children.next().expect("expected an index expression");
        (operand, index)
    }
}

impl<N: TreeNode> AstNode<N> for IndexExpr<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::IndexExprNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::IndexExprNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents an access expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct AccessExpr<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> AccessExpr<N> {
    /// Gets the operand and the name of the access.
    ///
    /// The first is the operand expression.
    /// The second is the member name.
    pub fn operands(&self) -> (Expr<N>, Ident<N::Token>) {
        let operand = Expr::child(&self.0).expect("expected an operand expression");
        let name = Ident::cast(self.0.last_token().expect("expected a last token"))
            .expect("expected an ident token");
        (operand, name)
    }

    /// Whether this is an access on the `task` variable.
    pub fn is_task_access(&self) -> bool {
        let (target, _) = self.operands();
        if let Expr::NameRef(expr) = target.strip_parenthesized()
            && expr.name().text() == "task"
        {
            return true;
        }

        false
    }
}

impl<N: TreeNode> AstNode<N> for AccessExpr<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::AccessExprNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::AccessExprNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

/// Represents an unwrap expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast(eq))]
pub struct UnwrapExpr<N: TreeNode = SyntaxNode>(N);

#[cfg_attr(feature = "unstable-python", sprocket_py_macros::ast_methods)]
impl<N: TreeNode> UnwrapExpr<N> {
    /// Gets the operand expression.
    pub fn operand(&self) -> Expr<N> {
        Expr::child(&self.0).expect("expected an operand expression")
    }
}

impl<N: TreeNode> AstNode<N> for UnwrapExpr<N> {
    fn can_cast(kind: SyntaxKind) -> bool {
        kind == SyntaxKind::UnwrapExprNode
    }

    fn cast(inner: N) -> Option<Self> {
        match inner.kind() {
            SyntaxKind::UnwrapExprNode => Some(Self(inner)),
            _ => None,
        }
    }

    fn inner(&self) -> &N {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_relative_eq;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::Document;

    #[test]
    fn literal_booleans() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Boolean a = true
    Boolean b = false
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Boolean");
        assert_eq!(decls[0].name().text(), "a");
        assert!(decls[0].expr().unwrap_literal().unwrap_boolean().value());

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Boolean");
        assert_eq!(decls[1].name().text(), "b");
        assert!(!decls[1].expr().unwrap_literal().unwrap_boolean().value());
    }

    #[test]
    fn literal_integer() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 0
    Int b = 1234
    Int c = 01234
    Int d = 0x1234
    Int e = 0XF
    Int f = 9223372036854775807
    Int g = 9223372036854775808
    Int h = 9223372036854775809
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 8);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            0
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1234
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Int");
        assert_eq!(decls[2].name().text(), "c");
        assert_eq!(
            decls[2]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            668
        );

        // Fourth declaration
        assert_eq!(decls[3].ty().to_string(), "Int");
        assert_eq!(decls[3].name().text(), "d");
        assert_eq!(
            decls[3]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            4660
        );

        // Fifth declaration
        assert_eq!(decls[4].ty().to_string(), "Int");
        assert_eq!(decls[4].name().text(), "e");
        assert_eq!(
            decls[4]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            15
        );

        // Sixth declaration
        assert_eq!(decls[5].ty().to_string(), "Int");
        assert_eq!(decls[5].name().text(), "f");
        assert_eq!(
            decls[5]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            9223372036854775807
        );

        // Seventh declaration
        assert_eq!(decls[6].ty().to_string(), "Int");
        assert_eq!(decls[6].name().text(), "g");
        assert!(
            decls[6]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .is_none(),
        );

        // Eighth declaration
        assert_eq!(decls[7].ty().to_string(), "Int");
        assert_eq!(decls[7].name().text(), "h");
        assert!(
            decls[7]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .is_none()
        );
    }

    #[test]
    fn literal_integer_prefixed() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    meta {
        a: -0o755
        b: -0b1000000000000000000000000000000000000000000000000000000000000000
        c: -0o1000000000000000000001
    }

    Int a = 0o755
    Int b = 0O17
    Int c = 0b1010
    Int d = 0B1
    Int e = 0o777777777777777777777
    Int f = 0o1000000000000000000000
    Int g = 0b111111111111111111111111111111111111111111111111111111111111111
    Int h = 0b1000000000000000000000000000000000000000000000000000000000000000
    Int i = 0b10000000000000000000000000000000000000000000000000000000000000000
    Int j = 0x8000000000000000
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);

        let integer = |expr: Expr| expr.unwrap_literal().unwrap_integer();
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 10);
        assert_eq!(integer(decls[0].expr()).value(), Some(0o755));
        assert_eq!(integer(decls[0].expr()).negate(), Some(-0o755));
        assert_eq!(integer(decls[1].expr()).value(), Some(0o17));
        assert_eq!(integer(decls[2].expr()).value(), Some(0b1010));
        assert_eq!(integer(decls[3].expr()).value(), Some(1));
        assert_eq!(integer(decls[4].expr()).value(), Some(i64::MAX));
        assert_eq!(integer(decls[5].expr()).value(), None);
        assert_eq!(integer(decls[5].expr()).negate(), Some(i64::MIN));
        assert_eq!(integer(decls[6].expr()).value(), Some(i64::MAX));
        assert_eq!(integer(decls[7].expr()).value(), None);
        assert_eq!(integer(decls[7].expr()).negate(), Some(i64::MIN));
        assert_eq!(integer(decls[8].expr()).value(), None);
        assert_eq!(integer(decls[8].expr()).negate(), None);
        assert_eq!(integer(decls[9].expr()).value(), None);
        assert_eq!(integer(decls[9].expr()).negate(), Some(i64::MIN));

        let items: Vec<_> = tasks[0]
            .metadata()
            .expect("should have metadata")
            .items()
            .collect();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].value().unwrap_integer().value(), Some(-0o755));
        assert_eq!(items[1].value().unwrap_integer().value(), Some(i64::MIN));
        assert_eq!(items[2].value().unwrap_integer().value(), None);
    }

    #[test]
    fn literal_float() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Float a = 0.
    Float b = 0.0
    Float c = 1234.1234
    Float d = 123e123
    Float e = 0.1234
    Float f = 10.
    Float g = .2
    Float h = 1234.1234e1234
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 8);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Float");
        assert_eq!(decls[0].name().text(), "a");
        assert_relative_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_float()
                .value()
                .unwrap(),
            0.0
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Float");
        assert_eq!(decls[1].name().text(), "b");
        assert_relative_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_float()
                .value()
                .unwrap(),
            0.0
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Float");
        assert_eq!(decls[2].name().text(), "c");
        assert_relative_eq!(
            decls[2]
                .expr()
                .unwrap_literal()
                .unwrap_float()
                .value()
                .unwrap(),
            1234.1234
        );

        // Fourth declaration
        assert_eq!(decls[3].ty().to_string(), "Float");
        assert_eq!(decls[3].name().text(), "d");
        assert_relative_eq!(
            decls[3]
                .expr()
                .unwrap_literal()
                .unwrap_float()
                .value()
                .unwrap(),
            123e+123
        );

        // Fifth declaration
        assert_eq!(decls[4].ty().to_string(), "Float");
        assert_eq!(decls[4].name().text(), "e");
        assert_relative_eq!(
            decls[4]
                .expr()
                .unwrap_literal()
                .unwrap_float()
                .value()
                .unwrap(),
            0.1234
        );

        // Sixth declaration
        assert_eq!(decls[5].ty().to_string(), "Float");
        assert_eq!(decls[5].name().text(), "f");
        assert_relative_eq!(
            decls[5]
                .expr()
                .unwrap_literal()
                .unwrap_float()
                .value()
                .unwrap(),
            10.0
        );

        // Seventh declaration
        assert_eq!(decls[6].ty().to_string(), "Float");
        assert_eq!(decls[6].name().text(), "g");
        assert_relative_eq!(
            decls[6]
                .expr()
                .unwrap_literal()
                .unwrap_float()
                .value()
                .unwrap(),
            0.2
        );

        // Eighth declaration
        assert_eq!(decls[7].ty().to_string(), "Float");
        assert_eq!(decls[7].name().text(), "h");
        assert!(
            decls[7]
                .expr()
                .unwrap_literal()
                .unwrap_float()
                .value()
                .is_none()
        );
    }

    #[test]
    fn literal_string() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    String a = "hello"
    String b = 'world'
    String c = "Hello, ${name}!"
    String d = 'String~{'ception'}!'
    String e = <<< this is
    a multiline \
    string!
    ${first}
    ${second}
    >>>
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 5);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "String");
        assert_eq!(decls[0].name().text(), "a");
        let s = decls[0].expr().unwrap_literal().unwrap_string();
        assert_eq!(s.kind(), LiteralStringKind::DoubleQuoted);
        assert_eq!(s.text().unwrap().text(), "hello");

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "String");
        assert_eq!(decls[1].name().text(), "b");
        let s = decls[1].expr().unwrap_literal().unwrap_string();
        assert_eq!(s.kind(), LiteralStringKind::SingleQuoted);
        assert_eq!(s.text().unwrap().text(), "world");

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "String");
        assert_eq!(decls[2].name().text(), "c");
        let s = decls[2].expr().unwrap_literal().unwrap_string();
        assert_eq!(s.kind(), LiteralStringKind::DoubleQuoted);
        let parts: Vec<_> = s.parts().collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].clone().unwrap_text().text(), "Hello, ");
        let placeholder = parts[1].clone().unwrap_placeholder();
        assert!(!placeholder.has_tilde());
        assert_eq!(placeholder.open().text(), "${");
        assert_eq!(placeholder.close().text(), "}");
        assert_eq!(placeholder.expr().unwrap_name_ref().name().text(), "name");
        assert_eq!(parts[2].clone().unwrap_text().text(), "!");

        // Fourth declaration
        assert_eq!(decls[3].ty().to_string(), "String");
        assert_eq!(decls[3].name().text(), "d");
        let s = decls[3].expr().unwrap_literal().unwrap_string();
        assert_eq!(s.kind(), LiteralStringKind::SingleQuoted);
        let parts: Vec<_> = s.parts().collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].clone().unwrap_text().text(), "String");
        let placeholder = parts[1].clone().unwrap_placeholder();
        assert!(placeholder.has_tilde());
        assert_eq!(placeholder.open().text(), "~{");
        assert_eq!(placeholder.close().text(), "}");
        assert_eq!(
            placeholder
                .expr()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "ception"
        );
        assert_eq!(parts[2].clone().unwrap_text().text(), "!");

        // Fifth declaration
        assert_eq!(decls[4].ty().to_string(), "String");
        assert_eq!(decls[4].name().text(), "e");
        let s = decls[4].expr().unwrap_literal().unwrap_string();
        assert_eq!(s.kind(), LiteralStringKind::Multiline);
        let parts: Vec<_> = s.parts().collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(
            parts[0].clone().unwrap_text().text(),
            " this is\n    a multiline \\\n    string!\n    "
        );
        let placeholder = parts[1].clone().unwrap_placeholder();
        assert!(!placeholder.has_tilde());
        assert_eq!(placeholder.expr().unwrap_name_ref().name().text(), "first");
        assert_eq!(parts[2].clone().unwrap_text().text(), "\n    ");
        let placeholder = parts[3].clone().unwrap_placeholder();
        assert!(!placeholder.has_tilde());
        assert_eq!(placeholder.expr().unwrap_name_ref().name().text(), "second");
        assert_eq!(parts[4].clone().unwrap_text().text(), "\n    ");
    }

    #[test]
    fn literal_string_text() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.0

task test {
    String no_placeholders = "test"
    String empty = ""
    String placeholder = "~{empty}"
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "String");
        assert_eq!(decls[0].name().text(), "no_placeholders");
        let literal_string = decls[0].expr().unwrap_literal().unwrap_string();
        let text = literal_string.text();
        assert!(text.is_some());
        let text = text.unwrap();
        assert_eq!(text.text(), "test");

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "String");
        assert_eq!(decls[1].name().text(), "empty");
        let literal_string = decls[1].expr().unwrap_literal().unwrap_string();
        let text = literal_string.text();
        assert!(text.is_some());
        let text = text.unwrap();
        assert_eq!(text.text(), "");

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "String");
        assert_eq!(decls[2].name().text(), "placeholder");
        let literal_string = decls[2].expr().unwrap_literal().unwrap_string();
        let text = literal_string.text();
        assert!(text.is_none());
    }

    #[test]
    fn literal_array() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Array[Int] a = [1, 2, 3]
    Array[String] b = ["hello", "world", "!"]
    Array[Array[Int]] c = [[1, 2, 3], [4, 5, 6], [7, 8, 9]]
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Array[Int]");
        assert_eq!(decls[0].name().text(), "a");
        let a = decls[0].expr().unwrap_literal().unwrap_array();
        let elements: Vec<_> = a.elements().collect();
        assert_eq!(elements.len(), 3);
        assert_eq!(
            elements[0]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );
        assert_eq!(
            elements[1]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );
        assert_eq!(
            elements[2]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            3
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Array[String]");
        assert_eq!(decls[1].name().text(), "b");
        let a = decls[1].expr().unwrap_literal().unwrap_array();
        let elements: Vec<_> = a.elements().collect();
        assert_eq!(elements.len(), 3);
        assert_eq!(
            elements[0]
                .clone()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "hello"
        );
        assert_eq!(
            elements[1]
                .clone()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "world"
        );
        assert_eq!(
            elements[2]
                .clone()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "!"
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Array[Array[Int]]");
        assert_eq!(decls[2].name().text(), "c");
        let a = decls[2].expr().unwrap_literal().unwrap_array();
        let elements: Vec<_> = a.elements().collect();
        assert_eq!(elements.len(), 3);
        let sub: Vec<_> = elements[0]
            .clone()
            .unwrap_literal()
            .unwrap_array()
            .elements()
            .collect();
        assert_eq!(sub.len(), 3);
        assert_eq!(
            sub[0]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );
        assert_eq!(
            sub[1]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );
        assert_eq!(
            sub[2]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            3
        );
        let sub: Vec<_> = elements[1]
            .clone()
            .unwrap_literal()
            .unwrap_array()
            .elements()
            .collect();
        assert_eq!(sub.len(), 3);
        assert_eq!(
            sub[0]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            4
        );
        assert_eq!(
            sub[1]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            5
        );
        assert_eq!(
            sub[2]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            6
        );
        let sub: Vec<_> = elements[2]
            .clone()
            .unwrap_literal()
            .unwrap_array()
            .elements()
            .collect();
        assert_eq!(sub.len(), 3);
        assert_eq!(
            sub[0]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            7
        );
        assert_eq!(
            sub[1]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            8
        );
        assert_eq!(
            sub[2]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            9
        );
    }

    #[test]
    fn literal_pair() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Pair[Int, Int] a = (1000, 0x1000)
    Pair[String, Int] b = ("0x1000", 1000)
    Array[Pair[Int, String]] c = [(1, "hello"), (2, 'world'), (3, "!")]
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Pair[Int, Int]");
        assert_eq!(decls[0].name().text(), "a");
        let p = decls[0].expr().unwrap_literal().unwrap_pair();
        let (left, right) = p.exprs();
        assert_eq!(
            left.clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1000
        );
        assert_eq!(
            right
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            0x1000
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Pair[String, Int]");
        assert_eq!(decls[1].name().text(), "b");
        let p = decls[1].expr().unwrap_literal().unwrap_pair();
        let (left, right) = p.exprs();
        assert_eq!(
            left.clone()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "0x1000"
        );
        assert_eq!(
            right
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1000
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Array[Pair[Int, String]]");
        assert_eq!(decls[2].name().text(), "c");
        let a = decls[2].expr().unwrap_literal().unwrap_array();
        let elements: Vec<_> = a.elements().collect();
        assert_eq!(elements.len(), 3);
        let p = elements[0].clone().unwrap_literal().unwrap_pair();
        let (left, right) = p.exprs();
        assert_eq!(
            left.clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );
        assert_eq!(
            right
                .clone()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "hello"
        );
        let p = elements[1].clone().unwrap_literal().unwrap_pair();
        let (left, right) = p.exprs();
        assert_eq!(
            left.clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );
        assert_eq!(
            right
                .clone()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "world"
        );
        let p = elements[2].clone().unwrap_literal().unwrap_pair();
        let (left, right) = p.exprs();
        assert_eq!(
            left.clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            3
        );
        assert_eq!(
            right
                .clone()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "!"
        );
    }

    #[test]
    fn literal_map() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Map[Int, Int] a = {}
    Map[String, String] b = { "foo": "bar", "bar": "baz" }
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Map[Int, Int]");
        assert_eq!(decls[0].name().text(), "a");
        let m = decls[0].expr().unwrap_literal().unwrap_map();
        let items: Vec<_> = m.items().collect();
        assert_eq!(items.len(), 0);

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Map[String, String]");
        assert_eq!(decls[1].name().text(), "b");
        let m = decls[1].expr().unwrap_literal().unwrap_map();
        let items: Vec<_> = m.items().collect();
        assert_eq!(items.len(), 2);
        let (key, value) = items[0].key_value();
        assert_eq!(
            key.unwrap_literal().unwrap_string().text().unwrap().text(),
            "foo"
        );
        assert_eq!(
            value
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "bar"
        );
        let (key, value) = items[1].key_value();
        assert_eq!(
            key.unwrap_literal().unwrap_string().text().unwrap().text(),
            "bar"
        );
        assert_eq!(
            value
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "baz"
        );
    }

    #[test]
    fn literal_object() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Object a = object {}
    Object b = object { foo: "bar", bar: 1, baz: [1, 2, 3] }
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Object");
        assert_eq!(decls[0].name().text(), "a");
        let o = decls[0].expr().unwrap_literal().unwrap_object();
        let items: Vec<_> = o.items().collect();
        assert_eq!(items.len(), 0);

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Object");
        assert_eq!(decls[1].name().text(), "b");
        let o = decls[1].expr().unwrap_literal().unwrap_object();
        let items: Vec<_> = o.items().collect();
        assert_eq!(items.len(), 3);
        let (name, value) = items[0].name_value();
        assert_eq!(name.text(), "foo");
        assert_eq!(
            value
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "bar"
        );
        let (name, value) = items[1].name_value();
        assert_eq!(name.text(), "bar");
        assert_eq!(value.unwrap_literal().unwrap_integer().value().unwrap(), 1);
        let (name, value) = items[2].name_value();
        assert_eq!(name.text(), "baz");
        let elements: Vec<_> = value.unwrap_literal().unwrap_array().elements().collect();
        assert_eq!(elements.len(), 3);
        assert_eq!(
            elements[0]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );
        assert_eq!(
            elements[1]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );
        assert_eq!(
            elements[2]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            3
        );
    }

    #[test]
    fn literal_struct() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Foo a = Foo { foo: "bar" }
    Bar b = Bar { bar: 1, baz: [1, 2, 3] }
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Foo");
        assert_eq!(decls[0].name().text(), "a");
        let s = decls[0].expr().unwrap_literal().unwrap_struct();
        assert_eq!(s.name().text(), "Foo");
        let items: Vec<_> = s.items().collect();
        assert_eq!(items.len(), 1);
        let (name, value) = items[0].name_value();
        assert_eq!(name.text(), "foo");
        assert_eq!(
            value
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "bar"
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Bar");
        assert_eq!(decls[1].name().text(), "b");
        let s = decls[1].expr().unwrap_literal().unwrap_struct();
        assert_eq!(s.name().text(), "Bar");
        let items: Vec<_> = s.items().collect();
        assert_eq!(items.len(), 2);
        let (name, value) = items[0].name_value();
        assert_eq!(name.text(), "bar");
        assert_eq!(value.unwrap_literal().unwrap_integer().value().unwrap(), 1);
        let (name, value) = items[1].name_value();
        assert_eq!(name.text(), "baz");
        let elements: Vec<_> = value.unwrap_literal().unwrap_array().elements().collect();
        assert_eq!(elements.len(), 3);
        assert_eq!(
            elements[0]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );
        assert_eq!(
            elements[1]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );
        assert_eq!(
            elements[2]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            3
        );
    }

    #[test]
    fn literal_none() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int? a = None
    Boolean b = a == None
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int?");
        assert_eq!(decls[0].name().text(), "a");
        decls[0].expr().unwrap_literal().unwrap_none();

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Boolean");
        assert_eq!(decls[1].name().text(), "b");
        let (lhs, rhs) = decls[1].expr().unwrap_equality().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        rhs.unwrap_literal().unwrap_none();
    }

    #[test]
    fn literal_hints() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.2

task test {
    hints {
        foo: hints {
            bar: "bar",
            baz: "baz"
        }
        bar: "bar"
        baz: hints {
            a: 1,
            b: 10.0,
            c: {
                "foo": "bar",
            }
        }
    }
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task hints
        let hints = tasks[0].hints().expect("should have a hints section");
        let items: Vec<_> = hints.items().collect();
        assert_eq!(items.len(), 3);

        // First hints item
        assert_eq!(items[0].name().text(), "foo");
        let inner: Vec<_> = items[0]
            .expr()
            .unwrap_literal()
            .unwrap_hints()
            .items()
            .collect();
        assert_eq!(inner.len(), 2);
        assert_eq!(inner[0].name().text(), "bar");
        assert_eq!(
            inner[0]
                .expr()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "bar"
        );
        assert_eq!(inner[1].name().text(), "baz");
        assert_eq!(
            inner[1]
                .expr()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "baz"
        );

        // Second hints item
        assert_eq!(items[1].name().text(), "bar");
        assert_eq!(
            items[1]
                .expr()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "bar"
        );

        // Third hints item
        assert_eq!(items[2].name().text(), "baz");
        let inner: Vec<_> = items[2]
            .expr()
            .unwrap_literal()
            .unwrap_hints()
            .items()
            .collect();
        assert_eq!(inner.len(), 3);
        assert_eq!(inner[0].name().text(), "a");
        assert_eq!(
            inner[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );
        assert_eq!(inner[1].name().text(), "b");
        assert_relative_eq!(
            inner[1]
                .expr()
                .unwrap_literal()
                .unwrap_float()
                .value()
                .unwrap(),
            10.0
        );
        assert_eq!(inner[2].name().text(), "c");
        let map: Vec<_> = inner[2]
            .expr()
            .unwrap_literal()
            .unwrap_map()
            .items()
            .collect();
        assert_eq!(map.len(), 1);
        let (k, v) = map[0].key_value();
        assert_eq!(
            k.unwrap_literal().unwrap_string().text().unwrap().text(),
            "foo"
        );
        assert_eq!(
            v.unwrap_literal().unwrap_string().text().unwrap().text(),
            "bar"
        );
    }

    #[test]
    fn literal_input() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.2

task test {
    hints {
        inputs: input {
            a: hints {
                foo: "bar"
            },
            b.c.d: hints {
                bar: "baz"
            }
        }
    }
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task hints
        let hints = tasks[0].hints().expect("task should have hints section");
        let items: Vec<_> = hints.items().collect();
        assert_eq!(items.len(), 1);

        // First hints item
        assert_eq!(items[0].name().text(), "inputs");
        let input: Vec<_> = items[0]
            .expr()
            .unwrap_literal()
            .unwrap_input()
            .items()
            .collect();
        assert_eq!(input.len(), 2);
        assert_eq!(
            input[0]
                .names()
                .map(|i| i.text().to_string())
                .collect::<Vec<_>>(),
            ["a"]
        );
        let inner: Vec<_> = input[0]
            .expr()
            .unwrap_literal()
            .unwrap_hints()
            .items()
            .collect();
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].name().text(), "foo");
        assert_eq!(
            inner[0]
                .expr()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "bar"
        );
        assert_eq!(
            input[1]
                .names()
                .map(|i| i.text().to_string())
                .collect::<Vec<_>>(),
            ["b", "c", "d"]
        );
        let inner: Vec<_> = input[1]
            .expr()
            .unwrap_literal()
            .unwrap_hints()
            .items()
            .collect();
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].name().text(), "bar");
        assert_eq!(
            inner[0]
                .expr()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "baz"
        );
    }

    #[test]
    fn literal_output() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.2

task test {
    hints {
        outputs: output {
            a: hints {
                foo: "bar"
            },
            b.c.d: hints {
                bar: "baz"
            }
        }
    }
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task hints
        let hints = tasks[0].hints().expect("task should have a hints section");
        let items: Vec<_> = hints.items().collect();
        assert_eq!(items.len(), 1);

        // First hints item
        assert_eq!(items[0].name().text(), "outputs");
        let output: Vec<_> = items[0]
            .expr()
            .unwrap_literal()
            .unwrap_output()
            .items()
            .collect();
        assert_eq!(output.len(), 2);
        assert_eq!(
            output[0]
                .names()
                .map(|i| i.text().to_string())
                .collect::<Vec<_>>(),
            ["a"]
        );
        let inner: Vec<_> = output[0]
            .expr()
            .unwrap_literal()
            .unwrap_hints()
            .items()
            .collect();
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].name().text(), "foo");
        assert_eq!(
            inner[0]
                .expr()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "bar"
        );
        assert_eq!(
            output[1]
                .names()
                .map(|i| i.text().to_string())
                .collect::<Vec<_>>(),
            ["b", "c", "d"]
        );
        let inner: Vec<_> = output[1]
            .expr()
            .unwrap_literal()
            .unwrap_hints()
            .items()
            .collect();
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].name().text(), "bar");
        assert_eq!(
            inner[0]
                .expr()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "baz"
        );
    }

    #[test]
    fn name_ref() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 0
    Int b = a
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            0
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(decls[1].expr().unwrap_name_ref().name().text(), "a");
    }

    #[test]
    fn parenthesized() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = (0)
    Int b = (10 - (5 + 5))
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_parenthesized()
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            0
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        let (lhs, rhs) = decls[1]
            .expr()
            .unwrap_parenthesized()
            .expr()
            .unwrap_subtraction()
            .operands();
        assert_eq!(lhs.unwrap_literal().unwrap_integer().value().unwrap(), 10);
        let (lhs, rhs) = rhs
            .unwrap_parenthesized()
            .expr()
            .unwrap_addition()
            .operands();
        assert_eq!(lhs.unwrap_literal().unwrap_integer().value().unwrap(), 5);
        assert_eq!(rhs.unwrap_literal().unwrap_integer().value().unwrap(), 5);
    }

    #[test]
    fn if_expr() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = if true then 1 else 0
    String b = if a > 0 then "yes" else "no"
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        let (c, t, f) = decls[0].expr().unwrap_if().exprs();
        assert!(c.unwrap_literal().unwrap_boolean().value());
        assert_eq!(t.unwrap_literal().unwrap_integer().value().unwrap(), 1);
        assert_eq!(f.unwrap_literal().unwrap_integer().value().unwrap(), 0);

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "String");
        assert_eq!(decls[1].name().text(), "b");
        let (c, t, f) = decls[1].expr().unwrap_if().exprs();
        let (lhs, rhs) = c.unwrap_greater().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_literal().unwrap_integer().value().unwrap(), 0);
        assert_eq!(
            t.unwrap_literal().unwrap_string().text().unwrap().text(),
            "yes"
        );
        assert_eq!(
            f.unwrap_literal().unwrap_string().text().unwrap().text(),
            "no"
        );
    }

    #[test]
    fn logical_not() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Boolean a = !true
    Boolean b = !!!a
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Boolean");
        assert_eq!(decls[0].name().text(), "a");
        assert!(
            decls[0]
                .expr()
                .unwrap_logical_not()
                .operand()
                .unwrap_literal()
                .unwrap_boolean()
                .value()
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Boolean");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_logical_not()
                .operand()
                .unwrap_logical_not()
                .operand()
                .unwrap_logical_not()
                .operand()
                .unwrap_name_ref()
                .name()
                .text(),
            "a"
        );
    }

    #[test]
    fn negation() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = -1
    Int b = ---a
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_negation()
                .operand()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_negation()
                .operand()
                .unwrap_negation()
                .operand()
                .unwrap_negation()
                .operand()
                .unwrap_name_ref()
                .name()
                .text(),
            "a"
        );
    }

    #[test]
    fn logical_or() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Boolean a = false
    Boolean b = true
    Boolean c = a || b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Boolean");
        assert_eq!(decls[0].name().text(), "a");
        assert!(!decls[0].expr().unwrap_literal().unwrap_boolean().value());

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Boolean");
        assert_eq!(decls[1].name().text(), "b");
        assert!(decls[1].expr().unwrap_literal().unwrap_boolean().value());

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Boolean");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_logical_or().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn logical_and() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Boolean a = true
    Boolean b = true
    Boolean c = a && b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Boolean");
        assert_eq!(decls[0].name().text(), "a");
        assert!(decls[0].expr().unwrap_literal().unwrap_boolean().value());

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Boolean");
        assert_eq!(decls[1].name().text(), "b");
        assert!(decls[1].expr().unwrap_literal().unwrap_boolean().value());

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Boolean");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_logical_and().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn equality() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Boolean a = true
    Boolean b = false
    Boolean c = a == b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Boolean");
        assert_eq!(decls[0].name().text(), "a");
        assert!(decls[0].expr().unwrap_literal().unwrap_boolean().value());

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Boolean");
        assert_eq!(decls[1].name().text(), "b");
        assert!(!decls[1].expr().unwrap_literal().unwrap_boolean().value());

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Boolean");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_equality().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn inequality() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Boolean a = true
    Boolean b = false
    Boolean c = a != b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Boolean");
        assert_eq!(decls[0].name().text(), "a");
        assert!(decls[0].expr().unwrap_literal().unwrap_boolean().value());

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Boolean");
        assert_eq!(decls[1].name().text(), "b");
        assert!(!decls[1].expr().unwrap_literal().unwrap_boolean().value());

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Boolean");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_inequality().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn less() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 1
    Int b = 2
    Boolean c = a < b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Boolean");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_less().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn less_equal() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 1
    Int b = 2
    Boolean c = a <= b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Boolean");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_less_equal().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn greater() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 1
    Int b = 2
    Boolean c = a > b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Boolean");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_greater().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn greater_equal() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 1
    Int b = 2
    Boolean c = a >= b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Boolean");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_greater_equal().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn addition() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 1
    Int b = 2
    Int c = a + b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Int");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_addition().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn subtraction() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 1
    Int b = 2
    Int c = a - b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Int");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_subtraction().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn multiplication() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 1
    Int b = 2
    Int c = a * b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Int");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_multiplication().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn division() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 1
    Int b = 2
    Int c = a / b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Int");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_division().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn modulo() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Int a = 1
    Int b = 2
    Int c = a % b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Int");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_modulo().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn exponentiation() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.2

task test {
    Int a = 2
    Int b = 8
    Int c = a ** b
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 3);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Int");
        assert_eq!(decls[0].name().text(), "a");
        assert_eq!(
            decls[0]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        assert_eq!(
            decls[1]
                .expr()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            8
        );

        // Third declaration
        assert_eq!(decls[2].ty().to_string(), "Int");
        assert_eq!(decls[2].name().text(), "c");
        let (lhs, rhs) = decls[2].expr().unwrap_exponentiation().operands();
        assert_eq!(lhs.unwrap_name_ref().name().text(), "a");
        assert_eq!(rhs.unwrap_name_ref().name().text(), "b");
    }

    #[test]
    fn call() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Array[Int] a = [1, 2, 3]
    String b = sep(" ", a)
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Array[Int]");
        assert_eq!(decls[0].name().text(), "a");
        let elements: Vec<_> = decls[0]
            .expr()
            .unwrap_literal()
            .unwrap_array()
            .elements()
            .collect();
        assert_eq!(elements.len(), 3);
        assert_eq!(
            elements[0]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );
        assert_eq!(
            elements[1]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );
        assert_eq!(
            elements[2]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            3
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "String");
        assert_eq!(decls[1].name().text(), "b");
        let call = decls[1].expr().unwrap_call();
        assert_eq!(call.target().text(), "sep");
        let args: Vec<_> = call.arguments().collect();
        assert_eq!(args.len(), 2);
        assert_eq!(
            args[0]
                .clone()
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            " "
        );
        assert_eq!(args[1].clone().unwrap_name_ref().name().text(), "a");
    }

    #[test]
    fn index() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Array[Int] a = [1, 2, 3]
    Int b = a[1]
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Array[Int]");
        assert_eq!(decls[0].name().text(), "a");
        let elements: Vec<_> = decls[0]
            .expr()
            .unwrap_literal()
            .unwrap_array()
            .elements()
            .collect();
        assert_eq!(elements.len(), 3);
        assert_eq!(
            elements[0]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            1
        );
        assert_eq!(
            elements[1]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            2
        );
        assert_eq!(
            elements[2]
                .clone()
                .unwrap_literal()
                .unwrap_integer()
                .value()
                .unwrap(),
            3
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "Int");
        assert_eq!(decls[1].name().text(), "b");
        let (expr, index) = decls[1].expr().unwrap_index().operands();
        assert_eq!(expr.unwrap_name_ref().name().text(), "a");
        assert_eq!(index.unwrap_literal().unwrap_integer().value().unwrap(), 1);
    }

    #[test]
    fn access() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    Object a = object { foo: "bar" }
    String b = a.foo
}
"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");
        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name().text(), "test");

        // Task declarations
        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        // First declaration
        assert_eq!(decls[0].ty().to_string(), "Object");
        assert_eq!(decls[0].name().text(), "a");
        let items: Vec<_> = decls[0]
            .expr()
            .unwrap_literal()
            .unwrap_object()
            .items()
            .collect();
        assert_eq!(items.len(), 1);
        let (name, value) = items[0].name_value();
        assert_eq!(name.text(), "foo");
        assert_eq!(
            value
                .unwrap_literal()
                .unwrap_string()
                .text()
                .unwrap()
                .text(),
            "bar"
        );

        // Second declaration
        assert_eq!(decls[1].ty().to_string(), "String");
        assert_eq!(decls[1].name().text(), "b");
        let (expr, index) = decls[1].expr().unwrap_access().operands();
        assert_eq!(expr.unwrap_name_ref().name().text(), "a");
        assert_eq!(index.text(), "foo");
    }

    #[test]
    fn strip_whitespace_on_single_line_string() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.1

task test {
    String a = "  foo  "
}"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");

        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);

        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 1);

        let expr = decls[0].expr().unwrap_literal().unwrap_string();
        assert_eq!(expr.text().unwrap().text(), "  foo  ");

        let stripped = expr.strip_whitespace();
        assert!(stripped.is_none());
    }

    #[test]
    fn strip_whitespace_on_multi_line_string_no_interpolation() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.2

task test {
    # all of these strings evaluate to "hello  world"
    String hw1 = <<<hello  world>>>
    String hw2 = <<<   hello  world   >>>
    String hw3 = <<<   
        hello  world>>>
    String hw4 = <<<   
        hello  world
        >>>
    String hw5 = <<<   
        hello  world
    >>>
    # The line continuation causes the newline and all whitespace preceding 'world' to be 
    # removed - to put two spaces between 'hello' and world' we need to put them before 
    # the line continuation.
    String hw6 = <<<
        hello  \
            world
    >>>
}"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");

        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);

        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 6);

        let expr = decls[0].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 1);
        match &stripped[0] {
            StrippedStringPart::Text(text) => assert_eq!(text.as_str(), "hello  world"),
            _ => panic!("expected text part"),
        }

        let expr = decls[1].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 1);
        match &stripped[0] {
            StrippedStringPart::Text(text) => assert_eq!(text.as_str(), "hello  world"),
            _ => panic!("expected text part"),
        }

        let expr = decls[2].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 1);
        match &stripped[0] {
            StrippedStringPart::Text(text) => assert_eq!(text.as_str(), "hello  world"),
            _ => panic!("expected text part"),
        }

        let expr = decls[3].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 1);
        match &stripped[0] {
            StrippedStringPart::Text(text) => assert_eq!(text.as_str(), "hello  world"),
            _ => panic!("expected text part"),
        }

        let expr = decls[4].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 1);
        match &stripped[0] {
            StrippedStringPart::Text(text) => assert_eq!(text.as_str(), "hello  world"),
            _ => panic!("expected text part"),
        }

        let expr = decls[5].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 1);
        match &stripped[0] {
            StrippedStringPart::Text(text) => assert_eq!(text.as_str(), "hello  world"),
            _ => panic!("expected text part"),
        }
    }

    #[test]
    fn strip_whitespace_on_multi_line_string_with_interpolation() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.2

task test {
    String hw1 = <<<
        hello  ${"world"}
    >>>
    String hw2 = <<<
        hello  ${
            "world"
        }
        my name
        is \
            Jerry\
    !
    >>>
}"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");

        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);

        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 2);

        let expr = decls[0].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 3);
        match &stripped[0] {
            StrippedStringPart::Text(text) => assert_eq!(text.as_str(), "hello  "),
            _ => panic!("expected text part"),
        }
        match &stripped[1] {
            StrippedStringPart::Placeholder(_) => {}
            _ => panic!("expected interpolated part"),
        }
        match &stripped[2] {
            StrippedStringPart::Text(text) => assert_eq!(text.as_str(), ""),
            _ => panic!("expected text part"),
        }

        let expr = decls[1].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 3);
        match &stripped[0] {
            StrippedStringPart::Text(text) => assert_eq!(text.as_str(), "hello  "),
            _ => panic!("expected text part"),
        }
        match &stripped[1] {
            StrippedStringPart::Placeholder(_) => {}
            _ => panic!("expected interpolated part"),
        }
        match &stripped[2] {
            StrippedStringPart::Text(text) => assert_eq!(text.as_str(), "\nmy name\nis Jerry!"),
            _ => panic!("expected text part"),
        }
    }

    #[test]
    fn remove_multiple_line_continuations() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.2

task test {
    String hw = <<<
    hello world \
    \
    \
    my name is Jeff.
    >>>
}"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");

        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);

        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 1);

        let expr = decls[0].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 1);
        match &stripped[0] {
            StrippedStringPart::Text(text) => {
                assert_eq!(text.as_str(), "hello world my name is Jeff.")
            }
            _ => panic!("expected text part"),
        }
    }

    #[test]
    fn strip_whitespace_with_content_on_first_line() {
        let (document, diagnostics) = Document::parse(
            r#"
version 1.2

task test {
    String hw = <<<    hello world
    my name is Jeff.
    >>>
}"#,
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");

        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);

        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 1);

        let expr = decls[0].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 1);
        match &stripped[0] {
            StrippedStringPart::Text(text) => {
                assert_eq!(text.as_str(), "hello world\n    my name is Jeff.")
            }
            _ => panic!("expected text part"),
        }
    }

    #[test]
    fn whitespace_stripping_on_windows() {
        let (document, diagnostics) = Document::parse(
            "version 1.2\r\ntask test {\r\n    String s = <<<\r\n        hello\r\n    >>>\r\n}\r\n",
            None,
        );

        assert!(diagnostics.is_empty());
        let ast = document.ast();
        let ast = ast.as_v1().expect("should be a V1 AST");

        let tasks: Vec<_> = ast.tasks().collect();
        assert_eq!(tasks.len(), 1);

        let decls: Vec<_> = tasks[0].declarations().collect();
        assert_eq!(decls.len(), 1);

        let expr = decls[0].expr().unwrap_literal().unwrap_string();
        let stripped = expr.strip_whitespace().unwrap();
        assert_eq!(stripped.len(), 1);
        match &stripped[0] {
            StrippedStringPart::Text(text) => {
                assert_eq!(text.as_str(), "hello")
            }
            _ => panic!("expected text part"),
        }
    }
}
