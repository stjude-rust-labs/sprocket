//! Postprocessed tokens.
//!
//! Generally speaking, unless you are working with the internals of code
//! formatting, you're not going to be working with these.

use std::fmt::Display;
use std::rc::Rc;

use wdl_ast::DIRECTIVE_COMMENT_PREFIX;
use wdl_ast::DIRECTIVE_DELIMITER;
use wdl_ast::DOC_COMMENT_PREFIX;
use wdl_ast::Directive;
use wdl_ast::SyntaxKind;

use crate::Comment;
use crate::Config;
use crate::Indent;
use crate::PreToken;
use crate::SPACE;
use crate::Token;
use crate::TokenStream;
use crate::Trivia;
use crate::TriviaBlankLineSpacingPolicy;

/// [`PostToken`]s that precede an inline comment.
const INLINE_COMMENT_PRECEDING_TOKENS: [PostToken; 2] = [PostToken::Space, PostToken::Space];

/// A postprocessed token.
#[derive(Clone, Eq, PartialEq)]
pub enum PostToken {
    /// A space.
    Space,

    /// A newline.
    Newline,

    /// One indentation.
    Indent,

    /// A temporary indent.
    ///
    /// This is added after a [`PostToken::Indent`] during the formatting of
    /// command sections.
    TempIndent(Rc<String>),

    /// A string literal.
    Literal(Rc<String>),

    /// A doc comment block.
    Documentation {
        /// The current indent level.
        num_indents: usize,
        /// The contents of the doc comment block.
        contents: Rc<String>,
    },

    /// A directive comment.
    Directive {
        /// The current indent level.
        num_indents: usize,
        /// The directive.
        directive: Rc<Directive>,
    },
}

impl std::fmt::Debug for PostToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Space => write!(f, "<SPACE>"),
            Self::Newline => write!(f, "<NEWLINE>"),
            Self::Indent => write!(f, "<INDENT>"),
            Self::TempIndent(value) => write!(f, "<TEMP_INDENT@{value}>"),
            Self::Literal(value) => write!(f, "<LITERAL@{value}>"),
            Self::Directive { directive, .. } => write!(f, "<DIRECTIVE@{directive:?}>"),
            Self::Documentation { contents, .. } => write!(f, "<DOCUMENTATION@{contents}>"),
        }
    }
}

impl Token for PostToken {
    /// Returns a displayable version of the token.
    fn display<'a>(&'a self, config: &'a Config) -> impl Display + 'a {
        /// A displayable version of a [`PostToken`].
        struct Display<'a> {
            /// The token to display.
            token: &'a PostToken,
            /// The configuration to use.
            config: &'a Config,
        }

        fn write_indents(
            f: &mut std::fmt::Formatter<'_>,
            indent: &Indent,
            num_indents: usize,
        ) -> std::fmt::Result {
            for _ in 0usize..num_indents {
                write!(f, "{indent}")?;
            }
            Ok(())
        }

        impl std::fmt::Display for Display<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self.token {
                    PostToken::Space => write!(f, "{SPACE}"),
                    PostToken::Newline => write!(f, "{}", self.config.newline_style.as_str()),
                    PostToken::Indent => {
                        write!(f, "{indent}", indent = self.config.indent)
                    }
                    PostToken::TempIndent(value) => write!(f, "{value}"),
                    PostToken::Literal(value) => write!(f, "{value}"),
                    PostToken::Documentation {
                        num_indents,
                        contents: markdown,
                    } => {
                        let prefix = DOC_COMMENT_PREFIX;
                        write!(f, "{prefix}")?;
                        let mut lines = markdown.lines().peekable();
                        while let Some(cur) = lines.next() {
                            write!(f, "{cur}")?;
                            if lines.peek().is_some() {
                                write!(f, "{}", self.config.newline_style.as_str())?;
                                write_indents(f, &self.config.indent, *num_indents)?;
                                write!(f, "{prefix}")?;
                            }
                        }
                        Ok(())
                    }
                    PostToken::Directive {
                        num_indents,
                        directive,
                    } => {
                        let mut prefix = format!("{} ", DIRECTIVE_COMMENT_PREFIX);
                        match &**directive {
                            Directive::Except(exceptions) => {
                                prefix.push_str("except");
                                prefix.push_str(DIRECTIVE_DELIMITER);
                                prefix.push(' ');
                                let mut rules: Vec<String> =
                                    exceptions.iter().map(|e| e.name.clone()).collect();
                                rules.sort();
                                write!(f, "{prefix}")?;
                                if let Some(max) = self.config.max_line_length.get() {
                                    let indent_width = self.config.indent.num() * num_indents;
                                    let start_width = indent_width + prefix.len();
                                    let mut remaining = max.saturating_sub(start_width);
                                    let mut written_to_cur_line = 0usize;
                                    for rule in rules {
                                        let cur_len = rule.len();
                                        if written_to_cur_line == 0 {
                                            write!(f, "{rule}")?;
                                            remaining = remaining.saturating_sub(cur_len);
                                            written_to_cur_line += 1;
                                        } else if remaining.saturating_sub(cur_len + 2) > 0 {
                                            // NOTE: the `+ 2` accounts for
                                            // the `", "` separator written
                                            // before each subsequent rule.
                                            write!(f, ", {rule}")?;
                                            remaining = remaining.saturating_sub(cur_len + 2);
                                            written_to_cur_line += 1;
                                        } else {
                                            // Current rule does not fit
                                            write!(f, "{}", self.config.newline_style.as_str())?;
                                            write_indents(f, &self.config.indent, *num_indents)?;
                                            write!(f, "{prefix}{rule}")?;
                                            written_to_cur_line = 1;
                                            remaining = max.saturating_sub(start_width + cur_len);
                                        }
                                    }
                                    Ok(())
                                } else {
                                    write!(f, "{rules}", rules = rules.join(", "))
                                }
                            }
                        }
                    }
                }
            }
        }

        Display {
            token: self,
            config,
        }
    }
}

impl PostToken {
    /// Gets the width of the [`PostToken`].
    ///
    /// This is used to determine how much space the token takes up _within a
    /// single line_ for the purposes of respecting the maximum line length.
    /// As such, newlines are considered zero-width tokens. Similarly, doc
    /// comments and directive comments are considered zero-width as they always
    /// appear on their own lines.
    fn width(&self, config: &crate::Config) -> usize {
        match self {
            Self::Space => SPACE.len(), // 1 character
            Self::Newline => 0,
            Self::Indent => config.indent.num(),
            Self::TempIndent(value) => value.len(),
            Self::Literal(value) => value.len(),
            Self::Directive { .. } => 0,
            Self::Documentation { .. } => 0,
        }
    }
}

impl TokenStream<PostToken> {
    /// Gets the maximum width of the [`TokenStream`].
    ///
    /// This is suitable to call if the stream represents multiple lines.
    #[expect(dead_code)]
    fn max_width(&self, config: &Config) -> usize {
        let mut max: usize = 0;
        let mut cur_width: usize = 0;
        for token in self.iter() {
            cur_width += token.width(config);
            if token == &PostToken::Newline {
                max = max.max(cur_width);
                cur_width = 0;
            }
        }
        max.max(cur_width)
    }

    /// Gets the width of the last line of the [`TokenStream`].
    fn last_line_width(&self, config: &Config) -> usize {
        let mut width = 0;
        for token in self.iter().rev() {
            if token == &PostToken::Newline {
                break;
            }
            width += token.width(config);
        }
        width
    }
}

/// A line break.
enum LineBreak {
    /// A line break that can be inserted before a token.
    Before,
    /// A line break that can be inserted after a token.
    After,
}

/// Returns whether a token can be line broken.
///
/// Note that this function only returns `true` for tokens that do not otherwise
/// get linebroken. Tokens which are either always or sometimes linebroken
/// should be handled during [`PreToken`] processing.
fn can_be_line_broken(kind: SyntaxKind) -> Option<LineBreak> {
    match kind {
        SyntaxKind::CloseBracket
        | SyntaxKind::CloseParen
        | SyntaxKind::Assignment
        | SyntaxKind::Plus
        | SyntaxKind::Minus
        | SyntaxKind::Asterisk
        | SyntaxKind::Slash
        | SyntaxKind::Percent
        | SyntaxKind::Exponentiation
        | SyntaxKind::Equal
        | SyntaxKind::NotEqual
        | SyntaxKind::Less
        | SyntaxKind::LessEqual
        | SyntaxKind::Greater
        | SyntaxKind::GreaterEqual
        | SyntaxKind::LogicalAnd
        | SyntaxKind::LogicalOr
        | SyntaxKind::AfterKeyword
        | SyntaxKind::AsKeyword => Some(LineBreak::Before),
        SyntaxKind::OpenBracket
        | SyntaxKind::OpenParen
        | SyntaxKind::Colon
        | SyntaxKind::PlaceholderOpen
        | SyntaxKind::Comma => Some(LineBreak::After),
        _ => None,
    }
}

/// Gets the corresponding [`SyntaxKind`] that should be line broken in tandem
/// with the provided [`SyntaxKind`].
fn tandem_line_break(kind: SyntaxKind) -> Option<SyntaxKind> {
    match kind {
        SyntaxKind::OpenBrace => Some(SyntaxKind::CloseBrace),
        SyntaxKind::OpenBracket => Some(SyntaxKind::CloseBracket),
        SyntaxKind::OpenParen => Some(SyntaxKind::CloseParen),
        SyntaxKind::OpenHeredoc => Some(SyntaxKind::CloseHeredoc),
        SyntaxKind::PlaceholderOpen => Some(SyntaxKind::CloseBrace),
        _ => None,
    }
}

/// Tokens that should be allowed to be interrupted.
///
/// If one of these tokens comes after an interruption, the typical extra level
/// of indentation that appears after interrupts won't be inserted.
fn allow_interruption(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::OpenBrace
            | SyntaxKind::OpenBracket
            | SyntaxKind::OpenParen
            | SyntaxKind::OpenHeredoc
            | SyntaxKind::CloseBrace
            | SyntaxKind::CloseBracket
            | SyntaxKind::CloseParen
            | SyntaxKind::CloseHeredoc
            | SyntaxKind::IfKeyword
            | SyntaxKind::ElseKeyword
    )
}

/// Tracks a tandem break.
struct TandemBreak {
    /// The [`SyntaxKind`] which opened this tandem break.
    pub open: SyntaxKind,
    /// The [`SyntaxKind`] which will close this tandem break.
    pub close: SyntaxKind,
    /// Token depth since opening the break.
    ///
    /// The close break is only added when `depth == 0`.
    /// This is incremented by one for every token matching `open` after the
    /// break is initiated. It is decremented by one for every token
    /// matching `close` after the break is initiated.
    pub depth: usize,
}

/// Current position in a line.
#[derive(Copy, Clone, Default, Eq, PartialEq)]
enum LinePosition {
    /// The start of a line.
    #[default]
    StartOfLine,

    /// The middle of a line.
    MiddleOfLine,
}

/// A postprocessor of [tokens](PreToken).
#[derive(Clone, Default)]
pub struct Postprocessor {
    /// The current position in the line.
    position: LinePosition,

    /// The current indentation level.
    indent_level: usize,

    /// Whether the current line has been interrupted by trivia.
    interrupted: bool,

    /// The current trivial blank line spacing policy.
    line_spacing_policy: TriviaBlankLineSpacingPolicy,

    /// Temporary indentation to add.
    temp_indent: Option<Rc<String>>,

    /// Whether potential splits should be linebroken or not.
    fit_potential_splits: bool,

    /// The delimiter to use when "fitting" a potential split.
    fit_delimiter: Option<Rc<String>>,

    /// The depth level of nested fit or split blocks being processed.
    fit_or_split_depth: usize,
}

impl Postprocessor {
    /// Runs the postprocessor.
    pub fn run(&mut self, input: TokenStream<PreToken>, config: &Config) -> TokenStream<PostToken> {
        let mut output = TokenStream::<PostToken>::default();
        let mut buffer = TokenStream::<PreToken>::default();

        for token in input {
            if matches!(token, PreToken::LineEnd) {
                buffer.push(token);
                self.flush(&buffer, &mut output, config);
                self.trim_whitespace(&mut output);
                output.push(PostToken::Newline);

                buffer.clear();
                self.interrupted = false;
            } else {
                buffer.push(token);
            }
        }

        output
    }

    /// Takes a step of a [`PreToken`] stream and processes the appropriate
    /// [`PostToken`]s.
    fn step(
        &mut self,
        token: PreToken,
        next: Option<&PreToken>,
        stream: &mut TokenStream<PostToken>,
    ) {
        if stream.is_empty() {
            self.indent(stream);
        }
        match token {
            PreToken::BlankLine => {
                self.blank_line(stream);
            }
            PreToken::LineEnd => {
                self.interrupted = false;
                self.end_line(stream);
            }
            PreToken::WordEnd => {
                stream.trim_end(&PostToken::Space);

                if self.position == LinePosition::MiddleOfLine {
                    stream.push(PostToken::Space);
                } else {
                    // We're at the start of a line, so we don't need to add a
                    // space.
                }
            }
            PreToken::IndentStart => {
                self.indent_level += 1;
            }
            PreToken::IndentEnd => {
                self.indent_level = self.indent_level.saturating_sub(1);
            }
            PreToken::LineSpacingPolicy(policy) => {
                self.line_spacing_policy = policy;
            }
            PreToken::Literal(value, kind) => {
                assert!(!kind.is_trivia());

                // This is special handling for inserting the empty string.
                // We remove any indentation or spaces from the end of the
                // stream before adding the empty string as a literal.
                if value.is_empty() {
                    self.trim_last_line(stream);
                }

                if self.interrupted && allow_interruption(kind) {
                    self.pop_indent(stream);
                }

                stream.push(PostToken::Literal(value));
                self.position = LinePosition::MiddleOfLine;
            }
            PreToken::Trivia(trivia) => match trivia {
                Trivia::BlankLine if self.fit_or_split_depth > 0 => {}
                Trivia::BlankLine => match self.line_spacing_policy {
                    TriviaBlankLineSpacingPolicy::Always => {
                        self.blank_line(stream);
                    }
                    TriviaBlankLineSpacingPolicy::IgnoreSeparatingBlanks => {
                        if matches!(next, Some(&PreToken::Trivia(Trivia::Comment(_)))) {
                            self.blank_line(stream);
                        }
                    }
                },
                Trivia::Comment(comment) => {
                    match comment {
                        Comment::Preceding(value) => {
                            if self.position == LinePosition::MiddleOfLine {
                                self.interrupted = true;
                                self.end_line(stream);
                                if let Some(PreToken::Literal(_, next_kind)) = next
                                    && allow_interruption(*next_kind)
                                {
                                    self.pop_indent(stream);
                                }
                            }
                            stream.push(PostToken::Literal(value));
                        }
                        Comment::Inline(value) => {
                            assert!(self.position == LinePosition::MiddleOfLine);
                            if let Some(next) = next
                                && !matches!(next, &PreToken::LineEnd)
                            {
                                self.interrupted = true;
                            }
                            self.trim_last_line(stream);
                            for token in INLINE_COMMENT_PRECEDING_TOKENS.iter() {
                                stream.push(token.clone());
                            }
                            stream.push(PostToken::Literal(value));
                        }
                        Comment::Documentation(contents) => {
                            if self.position == LinePosition::MiddleOfLine {
                                self.interrupted = true;
                                self.end_line(stream);
                            }
                            stream.push(PostToken::Documentation {
                                num_indents: self.indent_level,
                                contents,
                            });
                        }
                        Comment::Directive(directive) => {
                            if self.position == LinePosition::MiddleOfLine {
                                self.interrupted = true;
                                self.end_line(stream);
                            }
                            stream.push(PostToken::Directive {
                                num_indents: self.indent_level,
                                directive,
                            });
                        }
                    }
                    self.position = LinePosition::MiddleOfLine;
                    self.end_line(stream);
                }
            },
            PreToken::TempIndentStart(bash_indent) => {
                self.temp_indent = Some(bash_indent);
            }
            PreToken::TempIndentEnd => {
                self.temp_indent = None;
            }
            PreToken::FitOrSplitStart {
                fit_start,
                fit_delimiter,
                split_end_line,
            } => {
                self.fit_or_split_depth += 1;
                if self.fit_potential_splits {
                    stream.push(PostToken::Literal(fit_start));
                    self.fit_delimiter = Some(fit_delimiter);
                } else if split_end_line {
                    self.end_line(stream);
                }
            }
            PreToken::PotentialSplit => {
                if self.fit_potential_splits
                    && let Some(delim) = &self.fit_delimiter
                {
                    self.trim_last_line(stream);
                    stream.push(PostToken::Literal(delim.clone()));
                } else {
                    self.end_line(stream);
                }
            }
            PreToken::FitOrSplitEnd {
                fit_end,
                split_end,
                split_end_line,
            } => {
                if self.fit_potential_splits {
                    if fit_end.is_empty() {
                        self.trim_last_line(stream);
                    }
                    stream.push(PostToken::Literal(fit_end));
                } else {
                    if split_end.is_empty() {
                        self.trim_last_line(stream);
                    }
                    stream.push(PostToken::Literal(split_end));
                    if split_end_line {
                        self.end_line(stream);
                    }
                }
                self.fit_delimiter = None;
                self.fit_or_split_depth = self.fit_or_split_depth.saturating_sub(1);
            }
        }
    }

    /// Flushes the `in_stream` buffer to the `out_stream`.
    fn flush(
        &mut self,
        in_stream: &TokenStream<PreToken>,
        out_stream: &mut TokenStream<PostToken>,
        config: &Config,
    ) {
        assert!(!self.interrupted);
        assert!(
            self.position == LinePosition::StartOfLine,
            "`flush()` must be called from the start of a line"
        );
        let init_self = self.clone();

        let max_length = config.max_line_length.get();

        let mut break_stack: Vec<TandemBreak> = Vec::new();
        let mut prev_kind = None;

        let mut pre_buffer = in_stream.iter().enumerate().peekable();
        let mut post_buffer = TokenStream::<PostToken>::default();

        // If we encounter any potential splits, we use the first iteration to
        // find any spans that will fit. If we don't find any potential
        // splits, we can just push the result of the first iteration to
        // the out stream and be done.
        self.fit_potential_splits = true;
        let mut fit_spans = Vec::new();
        let mut fit_start = None;
        let mut reprocess_needed = false;

        // First iteration
        while let Some((i, token)) = pre_buffer.next() {
            match token {
                PreToken::FitOrSplitStart { .. } => {
                    reprocess_needed = true;
                    // overwrite any prior start. Only the innermost span is a
                    // candidate for fitting.
                    fit_start = Some(i);
                }
                PreToken::PotentialSplit => {
                    reprocess_needed = true;
                }
                PreToken::FitOrSplitEnd { .. } => {
                    if let Some(start) = fit_start.take()
                        && max_length.is_none_or(|max| post_buffer.last_line_width(config) < max)
                        && !self.interrupted
                    {
                        fit_spans.push((start, i));
                    }
                    reprocess_needed = true;
                }
                _ => {}
            }

            let mut cache = None;
            let mut cached_self = None;
            let mut cached_on = None;

            if let Some(max) = max_length
                && !reprocess_needed
            {
                if let PreToken::Literal(_, kind) = token {
                    // Check if we need a break to match a prior tandem break
                    if let Some(top_of_stack) = break_stack.last_mut() {
                        if *kind == top_of_stack.close {
                            if top_of_stack.depth > 0 {
                                top_of_stack.depth -= 1;
                            } else {
                                break_stack.pop();
                                self.indent_level -= 1;
                                self.end_line(&mut post_buffer);
                            }
                        } else if *kind == top_of_stack.open {
                            top_of_stack.depth += 1;
                        }
                    }
                    if let Some(LineBreak::Before) = can_be_line_broken(*kind) {
                        if post_buffer.last_line_width(config) > max {
                            // the line is already too long
                            self.interrupted = true;
                            self.end_line(&mut post_buffer);
                            if let Some(also_break_on) = tandem_line_break(*kind) {
                                self.indent_level += 1;
                                self.interrupted = false;
                                let tandem_break = TandemBreak {
                                    open: *kind,
                                    close: also_break_on,
                                    depth: 0,
                                };
                                break_stack.push(tandem_break);
                            }
                        } else {
                            // cache the current state so we can revert to it if
                            // the line is too long after the next step.
                            cache = Some(post_buffer.clone());
                            cached_self = Some(self.clone());
                            cached_on = Some(*kind);
                        }
                    } else if let Some(k) = prev_kind.take()
                        && matches!(can_be_line_broken(k), Some(LineBreak::After))
                    {
                        cache = Some(post_buffer.clone());
                        cached_self = Some(self.clone());
                        cached_on = Some(k);
                    }
                }
                prev_kind = None;
            }

            let next = pre_buffer.peek().map(|(_, n)| *n);
            self.step(token.clone(), next, &mut post_buffer);

            // If we cached before the step and the line is now too long,
            // revert, line break, then repeat the step we just
            // took.
            if max_length.is_some_and(|max| post_buffer.last_line_width(config) > max)
                && let Some(cache) = cache.take()
                && let Some(cached_self) = cached_self.take()
                && let Some(cached_on) = cached_on.take()
                && !reprocess_needed
            {
                // revert
                post_buffer = cache;
                // reset self
                *self = cached_self;

                // line break
                self.interrupted = true;
                self.end_line(&mut post_buffer);
                if let Some(also_break_on) = tandem_line_break(cached_on) {
                    self.indent_level += 1;
                    self.interrupted = false;
                    let tandem_break = TandemBreak {
                        open: cached_on,
                        close: also_break_on,
                        depth: 0,
                    };
                    break_stack.push(tandem_break);
                }

                // repeat step
                self.step(token.clone(), next, &mut post_buffer);
            }

            // check if we should line break now, after the step has been taken
            if let Some(max) = max_length
                && let PreToken::Literal(_, kind) = token
                && !reprocess_needed
            {
                // will be cleared to `None` if a linebreak is added this pass
                prev_kind = Some(*kind);

                // Check if we need a break to match a prior tandem break
                if let Some(top_of_stack) = break_stack.last_mut() {
                    if *kind == top_of_stack.close {
                        if top_of_stack.depth > 0 {
                            top_of_stack.depth -= 1;
                        } else {
                            break_stack.pop();
                            self.indent_level -= 1;
                            self.end_line(&mut post_buffer);

                            prev_kind = None;
                        }
                    } else if *kind == top_of_stack.open {
                        top_of_stack.depth += 1;
                    }
                }

                if let Some(LineBreak::After) = can_be_line_broken(*kind)
                    && post_buffer.last_line_width(config) > max
                {
                    self.interrupted = true;
                    self.end_line(&mut post_buffer);
                    if let Some(also_break_on) = tandem_line_break(*kind) {
                        self.indent_level += 1;
                        self.interrupted = false;
                        let tandem_break = TandemBreak {
                            open: *kind,
                            close: also_break_on,
                            depth: 0,
                        };
                        break_stack.push(tandem_break);
                    }

                    prev_kind = None;
                }
            }
        }

        // Any tandem break still open at the end of the flush will never be
        // closed, so unwind the indentation it introduced.
        self.indent_level = self.indent_level.saturating_sub(break_stack.len());

        if !reprocess_needed {
            out_stream.extend(post_buffer);
            return;
        }

        *self = init_self;

        break_stack.clear();
        prev_kind = None;

        pre_buffer = in_stream.iter().enumerate().peekable();
        post_buffer.clear();

        self.fit_potential_splits = false;
        let mut fit_spans = fit_spans.into_iter();
        let mut fit_span = fit_spans.next();
        let mut indent_on_first_split = false;

        // Second iteration
        while let Some((i, token)) = pre_buffer.next() {
            let mut cache = None;
            let mut cached_self = None;
            let mut cached_on = None;

            if fit_span.is_some_and(|(start, _end)| start == i) {
                self.fit_potential_splits = true;
            } else if let PreToken::FitOrSplitStart { split_end_line, .. } = token {
                if *split_end_line {
                    self.indent_level += 1;
                    self.interrupted = false;
                } else {
                    indent_on_first_split = true;
                }
            }
            if !self.fit_potential_splits && matches!(token, PreToken::PotentialSplit) {
                self.interrupted = false;
                if indent_on_first_split {
                    self.indent_level += 1;
                    indent_on_first_split = false;
                }
            }
            if !self.fit_potential_splits
                && let PreToken::FitOrSplitEnd { split_end_line, .. } = token
            {
                self.indent_level -= 1;
                if *split_end_line {
                    self.interrupted = false;
                }
            }

            if let Some(max) = max_length
                && !self.fit_potential_splits
            {
                if let PreToken::Literal(_, kind) = token {
                    // Check if we need a break to match a prior tandem break
                    if let Some(top_of_stack) = break_stack.last_mut() {
                        if *kind == top_of_stack.close {
                            if top_of_stack.depth > 0 {
                                top_of_stack.depth -= 1;
                            } else {
                                break_stack.pop();
                                self.indent_level -= 1;
                                self.end_line(&mut post_buffer);
                            }
                        } else if *kind == top_of_stack.open {
                            top_of_stack.depth += 1;
                        }
                    }
                    if let Some(LineBreak::Before) = can_be_line_broken(*kind) {
                        if post_buffer.last_line_width(config) > max {
                            // the line is already too long
                            self.interrupted = true;
                            self.end_line(&mut post_buffer);
                            if let Some(also_break_on) = tandem_line_break(*kind) {
                                self.indent_level += 1;
                                self.interrupted = false;
                                let tandem_break = TandemBreak {
                                    open: *kind,
                                    close: also_break_on,
                                    depth: 0,
                                };
                                break_stack.push(tandem_break);
                            }
                        } else {
                            // cache the current state so we can revert to it if
                            // the line is too long after the next step.
                            cache = Some(post_buffer.clone());
                            cached_self = Some(self.clone());
                            cached_on = Some(*kind);
                        }
                    } else if let Some(k) = prev_kind.take()
                        && matches!(can_be_line_broken(k), Some(LineBreak::After))
                    {
                        cache = Some(post_buffer.clone());
                        cached_self = Some(self.clone());
                        cached_on = Some(k);
                    }
                }
                prev_kind = None;
            }

            let next = pre_buffer.peek().map(|(_, n)| *n);
            self.step(token.clone(), next, &mut post_buffer);

            if fit_span.is_some_and(|(_start, end)| end == i) {
                fit_span = fit_spans.next();
                self.fit_potential_splits = false;
            }
            // If we cached before the step and the line is now too long,
            // revert, line break, then repeat the step we just
            // took.
            if max_length.is_some_and(|max| post_buffer.last_line_width(config) > max)
                && let Some(cache) = cache.take()
                && let Some(cached_self) = cached_self.take()
                && let Some(cached_on) = cached_on.take()
            {
                // revert
                post_buffer = cache;
                // reset self
                *self = cached_self;

                // line break
                self.interrupted = true;
                self.end_line(&mut post_buffer);
                if let Some(also_break_on) = tandem_line_break(cached_on) {
                    self.indent_level += 1;
                    self.interrupted = false;
                    let tandem_break = TandemBreak {
                        open: cached_on,
                        close: also_break_on,
                        depth: 0,
                    };
                    break_stack.push(tandem_break);
                }

                // repeat step
                self.step(token.clone(), next, &mut post_buffer);
            }

            // check if we should line break now, after the step has been taken
            if let Some(max) = max_length
                && let PreToken::Literal(_, kind) = token
                && !self.fit_potential_splits
            {
                // will be cleared to `None` if a linebreak is added this pass
                prev_kind = Some(*kind);

                // Check if we need a break to match a prior tandem break
                if let Some(top_of_stack) = break_stack.last_mut() {
                    if *kind == top_of_stack.close {
                        if top_of_stack.depth > 0 {
                            top_of_stack.depth -= 1;
                        } else {
                            break_stack.pop();
                            self.indent_level -= 1;
                            self.end_line(&mut post_buffer);

                            prev_kind = None;
                        }
                    } else if *kind == top_of_stack.open {
                        top_of_stack.depth += 1;
                    }
                }

                if let Some(LineBreak::After) = can_be_line_broken(*kind)
                    && post_buffer.last_line_width(config) > max
                {
                    self.interrupted = true;
                    self.end_line(&mut post_buffer);
                    if let Some(also_break_on) = tandem_line_break(*kind) {
                        self.indent_level += 1;
                        self.interrupted = false;
                        let tandem_break = TandemBreak {
                            open: *kind,
                            close: also_break_on,
                            depth: 0,
                        };
                        break_stack.push(tandem_break);
                    }

                    prev_kind = None;
                }
            }
        }

        // Any tandem break still open at the end of the flush will never be
        // closed, so unwind the indentation it introduced.
        self.indent_level = self.indent_level.saturating_sub(break_stack.len());

        out_stream.extend(post_buffer);
    }

    /// Trims any and all whitespace from the end of the stream.
    fn trim_whitespace(&self, stream: &mut TokenStream<PostToken>) {
        stream.trim_while(|token| {
            matches!(
                token,
                PostToken::Space
                    | PostToken::Newline
                    | PostToken::Indent
                    | PostToken::TempIndent(_)
            )
        });
    }

    /// Trims spaces and indents (and not newlines) from the end of the stream.
    fn trim_last_line(&self, stream: &mut TokenStream<PostToken>) {
        stream.trim_while(|token| {
            matches!(
                token,
                PostToken::Space | PostToken::Indent | PostToken::TempIndent(_)
            )
        });
    }

    /// Ends the current line without resetting the interrupted flag.
    ///
    /// Removes any trailing spaces or indents and adds a newline only if state
    /// is not [`LinePosition::StartOfLine`]. State is then set to
    /// [`LinePosition::StartOfLine`]. Finally, indentation is added. Safe to
    /// call multiple times in a row.
    fn end_line(&mut self, stream: &mut TokenStream<PostToken>) {
        self.trim_last_line(stream);
        if self.position != LinePosition::StartOfLine {
            stream.push(PostToken::Newline);
        }
        self.position = LinePosition::StartOfLine;
        self.indent(stream);
    }

    /// Pushes the current indentation level to the stream.
    ///
    /// This should only be called when the state is
    /// [`LinePosition::StartOfLine`]. This does not change the state
    /// and is safe to call multiple times in a row.
    fn indent(&self, stream: &mut TokenStream<PostToken>) {
        assert!(self.position == LinePosition::StartOfLine);

        self.trim_last_line(stream);

        let level = if self.interrupted {
            self.indent_level + 1
        } else {
            self.indent_level
        };

        for _ in 0..level {
            stream.push(PostToken::Indent);
        }

        if let Some(ref temp_indent) = self.temp_indent {
            stream.push(PostToken::TempIndent(temp_indent.clone()));
        }
    }

    /// Creates a blank line and then indents.
    fn blank_line(&mut self, stream: &mut TokenStream<PostToken>) {
        self.trim_whitespace(stream);
        self.position = LinePosition::StartOfLine;
        if !stream.is_empty() {
            stream.push(PostToken::Newline);
        }
        stream.push(PostToken::Newline);
        self.indent(stream);
    }

    /// Pop exactly one indent off the end of the stream.
    ///
    /// If the last token is not [`PostToken::Indent`] or
    /// [`PostToken::TempIndent`], this is a no-op.
    fn pop_indent(&mut self, stream: &mut TokenStream<PostToken>) {
        if matches!(
            stream.0.last(),
            Some(&PostToken::Indent) | Some(&PostToken::TempIndent(_))
        ) {
            let popped = stream.0.pop().unwrap();
            // We don't actually want to pop the TempIndent token,
            // but rather a regular Indent token before the temp indent.
            if matches!(popped, PostToken::TempIndent(_)) {
                stream.0.pop_if(|t| matches!(t, PostToken::Indent));
                // Restore the popped TempIndent
                stream.0.push(popped);
            }
        }
    }
}
