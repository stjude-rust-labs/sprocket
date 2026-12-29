//! A lint rule for running shellcheck against command sections.
use std::collections::HashMap;
use std::collections::HashSet;
use std::io::Write;
use std::ops::Range;
use std::process;
use std::process::Stdio;
use std::sync::OnceLock;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use ftree::FenwickTree;
use rand::distr::Alphanumeric;
use rand::distr::SampleString;
use rowan::ast::support;
use serde::Deserialize;
use serde_json;
use tracing::debug;
use wdl_analysis::Diagnostics;
use wdl_analysis::Document;
use wdl_analysis::Example;
use wdl_analysis::LabeledSnippet;
use wdl_analysis::VisitReason;
use wdl_analysis::Visitor;
use wdl_analysis::types::PrimitiveType;
use wdl_analysis::types::Type;
use wdl_analysis::types::v1::ExprTypeEvaluator;
use wdl_analysis::util::lines_with_offset;
use wdl_ast::AstNode;
use wdl_ast::AstToken;
use wdl_ast::Diagnostic;
use wdl_ast::Severity;
use wdl_ast::Span;
use wdl_ast::SupportedVersion;
use wdl_ast::SyntaxKind;
use wdl_ast::v1::CommandPart;
use wdl_ast::v1::CommandSection;
use wdl_ast::v1::Expr;
use wdl_ast::v1::LiteralExpr;
use wdl_ast::v1::Placeholder;
use wdl_ast::v1::StrippedCommandPart;
use wdl_ast::v1::TaskDefinition;

use crate::Config;
use crate::Rule;
use crate::Tag;
use crate::TagSet;
use crate::fix::Fixer;
use crate::fix::InsertionPoint;
use crate::fix::Replacement;
use crate::rules::shell_splitting::scanner::ShellState;
use crate::util::CommandContext;
use crate::util::program_exists;

/// The shellcheck executable
const SHELLCHECK_BIN: &str = "shellcheck";

/// Shellcheck lints that we want to always suppress.
// TODO: move 2050 into conditional suppress. Not trivially possible due to the
// "off target" span reported by shellcheck. The reported span does not overlap
// with our substituted text.
const SHELLCHECK_SUPPRESS: &[&str] = &[
    "1009", // the mentioned parser error was in... (unhelpful commentary)
    "1072", // Unexpected eof (unhelpful commentary)
    "2050", // This expression is constant
];

/// Shellcheck lints that we only want to suppress when they apply to a WDL
/// placeholder.
///
/// Word splitting lints are handled by our `ShellSplitting` rule when they
/// appear in placeholders.
const SHELLCHECK_CONDITIONAL_SUPPRESS: &[usize] = &[
    2043, // This loop will only ever run once for a constant value
    2086, // double quote to prevent globbing and word splitting
    2157, // Argument to -n is always true due to literal strings
    2206, // quote to prevent word splitting in an array
    2231, // quote expansions in a `for` loop glob
];

/// Shellcheck lints that we want to keep, but ignore the fix suggestion.
// NOTE: intentionally empty after `ShellSplitting` rule was implemented
const SHELLCHECK_IGNORE_FIX: &[&str] = &[];

/// ShellCheck: var is referenced but not assigned.
const SHELLCHECK_REFERENCED_UNASSIGNED: usize = 2154;

/// ShellCheck wiki base url.
const SHELLCHECK_WIKI: &str = "https://www.shellcheck.net/wiki";

/// Whether or not shellcheck exists on the system
static SHELLCHECK_EXISTS: OnceLock<bool> = OnceLock::new();

/// The identifier for the command section ShellCheck rule.
const ID: &str = "ShellCheck";

/// Suggested fix for a ShellCheck diagnostic.
#[derive(Clone, Debug, Deserialize)]
struct ShellCheckFix {
    /// The replacements to perform.
    pub replacements: Vec<ShellCheckReplacement>,
}

/// A ShellCheck replacement.
///
/// This differs from a [`Replacement`] in that
///
/// 1) columns are 1-indexed
/// 2) it may span multiple lines and thus cannot be directly passed to a
///    [`Fixer`].
///
/// It must be normalized with `normalize_replacements` before use.
#[derive(Clone, Debug, Deserialize)]
struct ShellCheckReplacement {
    /// Line number replacement occurs on.
    pub line: usize,
    /// Line number replacement ends on.
    #[serde(rename = "endLine")]
    pub end_line: usize,
    /// Order in which replacements should happen. Highest precedence first.
    pub precedence: usize,
    /// An `InsertionPoint`.
    #[serde(rename = "insertionPoint")]
    pub insertion_point: InsertionPoint,
    /// Column replacement occurs on.
    pub column: usize,
    /// Column replacements ends on.
    #[serde(rename = "endColumn")]
    pub end_column: usize,
    /// Replacement text.
    #[serde(rename = "replacement")]
    pub value: String,
}

/// A ShellCheck diagnostic.
///
/// The `file` field is omitted as we have no use for it.
#[derive(Clone, Debug, Deserialize)]
struct ShellCheckDiagnostic {
    /// Line number comment starts on.
    pub line: usize,
    /// Line number comment ends on.
    #[serde(rename = "endLine")]
    pub end_line: usize,
    /// Column comment starts on.
    pub column: usize,
    /// Column comment ends on.
    #[serde(rename = "endColumn")]
    pub end_column: usize,
    /// Severity of the comment.
    pub level: String,
    /// ShellCheck error code.
    pub code: usize,
    /// Message associated with the comment.
    pub message: String,
    /// Optional fixes to apply.
    pub fix: Option<ShellCheckFix>,
}

/// Convert [`ShellCheckReplacement`]s into [`Replacement`]s.
///
/// Column indices are shifted to 0-based.
/// Multi-line replacements are normalized so that column indices are
/// as though the string is on a single line.
fn normalize_replacements(
    replacements: &[ShellCheckReplacement],
    shift_tree: &FenwickTree<usize>,
) -> Vec<Replacement> {
    replacements
        .iter()
        .map(|r| {
            Replacement::new(
                r.column + shift_tree.prefix_sum(r.line - 1, 0) - 1,
                r.end_column + shift_tree.prefix_sum(r.end_line - 1, 0) - 1,
                r.insertion_point,
                r.value.clone(),
                r.precedence,
            )
        })
        .collect()
}

/// Run shellcheck on a command.
///
/// writes command text to stdin of shellcheck process
/// and returns parsed `ShellCheckDiagnostic`s
fn run_shellcheck(command: &str) -> Result<Vec<ShellCheckDiagnostic>> {
    let mut sc_proc = process::Command::new(SHELLCHECK_BIN)
        .args([
            "-s", // bash shell
            "bash",
            "-f", // output JSON
            "json",
            "-e", // errors to suppress
            &SHELLCHECK_SUPPRESS.join(","),
            "-S", // set minimum lint level to style
            "style",
            "-", // input is piped to STDIN
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("spawning the `shellcheck` process")?;
    debug!("`shellcheck` process id: {}", sc_proc.id());
    {
        let mut proc_stdin = sc_proc
            .stdin
            .take()
            .context("obtaining the STDIN handle of the `shellcheck` process")?;
        proc_stdin.write_all(command.as_bytes())?;
    }

    let output = sc_proc
        .wait_with_output()
        .context("waiting for the `shellcheck` process to complete")?;

    // shellcheck returns exit code 1 if
    // any checked files result in comments
    // so cannot check with status.success()
    match output.status.code() {
        Some(0) | Some(1) => serde_json::from_slice::<Vec<ShellCheckDiagnostic>>(&output.stdout)
            .context("deserializing STDOUT from `shellcheck` process"),
        Some(code) => bail!("unexpected `shellcheck` exit code: {}", code),
        None => bail!("the `shellcheck` process appears to have been interrupted"),
    }
}

/// Runs ShellCheck on a command section and reports diagnostics.
#[derive(Debug, Clone)]
pub struct ShellCheckRule {
    /// The severity of the rule's diagnostics.
    severity: Severity,
    /// The document being linted.
    document: Option<Document>,
}

impl ShellCheckRule {
    /// Creates a new instance of the rule.
    pub fn new(config: &Config) -> Self {
        Self {
            severity: config.shellcheck.diagnostic_severity(),
            document: Default::default(),
        }
    }
}

impl Rule for ShellCheckRule {
    fn id(&self) -> &'static str {
        ID
    }

    fn description(&self) -> &'static str {
        "Ensures that command blocks are free of ShellCheck violations."
    }

    fn explanation(&self) -> &'static str {
        "[ShellCheck](https://shellcheck.net) is a static analysis tool and linter for sh / bash. \
         The lints provided by ShellCheck help prevent common errors and pitfalls in your scripts. \
         Following its recommendations will increase the robustness of your command sections. \
         Placeholders are replaced with shell variables or literals before ShellCheck runs. \
         ShellCheck's word splitting diagnostics (SC2086, SC2206, and SC2231) are not reported for \
         placeholders, because the `ShellSplitting` rule reports those using the types of the \
         placeholder expressions."
    }

    fn examples(&self) -> &'static [Example] {
        &[Example {
            negative: LabeledSnippet {
                label: None,
                snippet: r#"version 1.2

task say_hello {
    # Triggers SC2154
    command <<<
        echo "Hello $name"
    >>>
}
"#,
            },
            revised: Some(LabeledSnippet {
                label: None,
                snippet: r#"version 1.2

task say_hello {
    command <<<
        name=World
        echo "Hello $name"
    >>>
}
"#,
            }),
        }]
    }

    fn tags(&self) -> TagSet {
        TagSet::new(&[Tag::Correctness])
    }

    fn exceptable_nodes(&self) -> Option<&'static [SyntaxKind]> {
        Some(&[
            SyntaxKind::VersionStatementNode,
            SyntaxKind::CommandSectionNode,
        ])
    }

    fn related_rules(&self) -> &'static [&'static str] {
        &["ShellSplitting"]
    }
}

/// Create an appropriate 'fix' message.
///
/// Returns the following range of text:
/// start = min(diagnostic highlight start, left-most replacement start)
/// end = max(diagnostic highlight end, right-most replacement end)
/// start..end
fn create_fix_message(
    replacements: Vec<Replacement>,
    command_text: &str,
    diagnostic_span: Span,
) -> String {
    let mut fixer = Fixer::new(command_text.to_owned());
    // Get the original left-most and right-most replacement indices.
    let rep_start = replacements
        .iter()
        .map(|r| r.start())
        .min()
        .expect("replacements is non-empty");
    let rep_end = replacements
        .iter()
        .map(|r| r.end())
        .max()
        .expect("replacements is non-empty");
    let start = rep_start.min(diagnostic_span.start());
    let end = rep_end.max(diagnostic_span.end());
    fixer.apply_replacements(replacements);
    // Adjust start and end based on final tree.
    let adj_range = {
        let range = fixer.adjust_range(start..end);
        // the prefix sum does not include the value at
        // the actual index. But, we want this value because
        // we may have inserted text at the very end.
        // ftree provides no method to get this value, so
        // we must calculate it.
        let max_pos = (end + 1).min(fixer.value().len());
        let extend_by = (fixer.transform(max_pos) - fixer.transform(max_pos - 1)).saturating_sub(1);
        range.start..(range.end + extend_by)
    };
    format!("did you mean `{}`?", &fixer.value()[adj_range])
}

/// Creates a "ShellCheck lint" diagnostic from a [ShellCheckDiagnostic]
fn shellcheck_lint(
    severity: Severity,
    shellcheck_diagnostic: &ShellCheckDiagnostic,
    command_text: &str,
    line_map: &HashMap<usize, Span>,
    shift_tree: &FenwickTree<usize>,
) -> Diagnostic {
    let label = format!(
        "SC{}[{}]: {}",
        shellcheck_diagnostic.code, shellcheck_diagnostic.level, shellcheck_diagnostic.message
    );
    // This span is relative to the entire document.
    let span = calculate_span(shellcheck_diagnostic, line_map);
    let fix_msg = match shellcheck_diagnostic.fix {
        Some(ref fix)
            if !SHELLCHECK_IGNORE_FIX
                .iter()
                .any(|code| code == &shellcheck_diagnostic.code.to_string()) =>
        {
            let reps = normalize_replacements(&fix.replacements, shift_tree);
            // This span is relative to the command text.
            let diagnostic_span = {
                let start = shellcheck_diagnostic.column
                    + shift_tree.prefix_sum(shellcheck_diagnostic.line - 1, 0)
                    - 1;
                let end = shellcheck_diagnostic.end_column
                    + shift_tree.prefix_sum(shellcheck_diagnostic.end_line - 1, 0)
                    - 1;
                Span::new(start, end - start)
            };
            create_fix_message(reps, command_text, diagnostic_span)
        }
        Some(_) | None => String::from("address the diagnostic as recommended in the message"),
    };
    Diagnostic::new(severity, &shellcheck_diagnostic.message)
        .with_rule(ID)
        .with_label(label, span)
        .with_label(
            format!(
                "more info: {SHELLCHECK_WIKI}/SC{}",
                shellcheck_diagnostic.code
            ),
            span,
        )
        .with_fix(fix_msg)
}

/// Determines whether an expression is a string literal without placeholders.
fn is_plain_string(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(LiteralExpr::String(s)) => s.text().is_some(),
        Expr::Parenthesized(p) => is_plain_string(&p.expr()),
        _ => false,
    }
}

/// Convert a WDL placeholder to a bash variable or literal.
///
/// The boolean returned indicates whether the placeholder was replaced with a
/// literal (true) or a bash variable (false).
/// If the placeholder is an integer, float, or boolean, or a string literal
/// without placeholders, it is replaced with a literal value. Otherwise, it is
/// replaced with a bash variable.
fn to_bash_var(placeholder: &Placeholder, ty: Option<Type>) -> (String, bool) {
    let placeholder_len: usize = placeholder.inner().text_range().len().into();

    if let Some(Type::Primitive(pty, _)) = ty {
        match pty {
            PrimitiveType::Integer | PrimitiveType::Float => {
                return ("4".repeat(placeholder_len), true);
            }
            PrimitiveType::Boolean => {
                return (
                    format!("true{}", " ".repeat(placeholder_len.saturating_sub(4))),
                    true,
                );
            }
            PrimitiveType::String if is_plain_string(&placeholder.expr()) => {
                return ("a".repeat(placeholder_len), true);
            }
            _ => {}
        }
    };

    // Don't start variable with numbers. This is lowercase to avoid triggering
    // Shellcheck's misspelling rule: https://www.shellcheck.net/wiki/SC2153
    let mut bash_var = String::from("wdl");
    bash_var
        .push_str(&Alphanumeric.sample_string(&mut rand::rng(), placeholder_len.saturating_sub(3)));
    (bash_var, false)
}

/// A command section that has been prepared for ShellCheck.
struct SanitizedCommand {
    /// The command text with placeholders replaced.
    text: String,
    /// The names of the bash variables that replaced placeholders.
    decls: HashSet<String>,
    /// The ranges of `text` occupied by those bash variables.
    var_ranges: Vec<Range<usize>>,
    /// The ranges of `text` occupied by substituted literal text.
    literal_ranges: Vec<Range<usize>>,
    /// The amount of leading whitespace stripped from each line.
    amount_stripped: usize,
}

/// Sanitize a [CommandSection].
///
/// Removes all leading whitespace, replaces placeholders
/// with dummy bash variables or literals.
///
/// If the section contains mixed indentation, returns None.
fn sanitize_command(
    section: &CommandSection,
    context: &mut CommandContext<'_>,
) -> Option<SanitizedCommand> {
    let amount_stripped = section.count_whitespace()?;
    let mut sanitized_command = String::new();
    let mut decls = HashSet::new();
    let mut var_ranges = Vec::new();
    let mut literal_ranges = Vec::new();
    let mut shell = ShellState::default();

    let mut evaluator = ExprTypeEvaluator::new(context);

    match section.strip_whitespace() {
        Some(cmd_parts) => {
            cmd_parts.iter().for_each(|part| match part {
                StrippedCommandPart::Text(text) => {
                    sanitized_command.push_str(text);
                    shell.feed(text);
                }
                StrippedCommandPart::Placeholder(placeholder) => {
                    let ty = evaluator.evaluate_expr(&placeholder.expr());
                    let (substitution, literal_inserted) = to_bash_var(placeholder, ty);

                    let in_single_quotes = shell.in_single_quotes();
                    shell.insert();
                    let start = sanitized_command.len();
                    if literal_inserted || in_single_quotes {
                        sanitized_command.push_str(&substitution);
                        literal_ranges.push(start..sanitized_command.len());
                    } else {
                        let substitution = substitution
                            .chars()
                            .take(substitution.len().saturating_sub(3))
                            .collect::<String>();
                        decls.insert(substitution.clone());
                        sanitized_command.push_str(&format!("${{{substitution}}}"));
                        var_ranges.push(start..sanitized_command.len());
                    }
                }
            });
            Some(SanitizedCommand {
                text: sanitized_command,
                decls,
                var_ranges,
                literal_ranges,
                amount_stripped,
            })
        }
        _ => None,
    }
}

/// Gets the names of the `env` declarations in the task that contains the
/// given command section.
///
/// These become environment variables when the command runs, but
/// ShellCheck has no way of knowing that.
fn env_decl_names(section: &CommandSection) -> HashSet<String> {
    let Some(task) = section.inner().parent().and_then(TaskDefinition::cast) else {
        return HashSet::new();
    };

    let inputs = task
        .input()
        .into_iter()
        .flat_map(|input| input.declarations().collect::<Vec<_>>())
        .filter(|decl| decl.env().is_some())
        .map(|decl| decl.name().text().to_string());
    let privates = task
        .declarations()
        .filter(|decl| decl.env().is_some())
        .map(|decl| decl.name().text().to_string());

    inputs.chain(privates).collect()
}

/// Converts a 1-based ShellCheck line and column into a byte offset in the
/// checked script.
///
/// ShellCheck counts each character as one column and expands tabs to the
/// next multiple of eight columns.
fn byte_offset(lines: &[(&str, usize)], line: usize, column: usize) -> Option<usize> {
    let (text, start) = lines.get(line.checked_sub(1)?)?;
    let mut current = 1;
    for (offset, c) in text.char_indices() {
        if current >= column {
            return Some(start + offset);
        }

        current = if c == '\t' {
            (current - 1) / 8 * 8 + 9
        } else {
            current + 1
        };
    }

    Some(start + text.len())
}

/// Maps each line as shellcheck sees it to its corresponding span in the
/// source.
fn map_shellcheck_lines(
    section: &CommandSection,
    leading_whitespace: usize,
) -> HashMap<usize, Span> {
    let mut line_map = HashMap::new();
    let mut line_num = 1;
    let mut skip_next_line = false;
    let mut skipped_first_line = false;
    for part in section.parts() {
        match part {
            CommandPart::Text(ref text) => {
                for (line, line_start, _) in lines_with_offset(text.text()) {
                    // this occurs after encountering a placeholder
                    if skip_next_line {
                        skip_next_line = false;
                        continue;
                    }

                    // The first line is removed entirely, UNLESS there is
                    // content on it.
                    if !skipped_first_line && line.is_empty() {
                        skipped_first_line = true;
                        continue;
                    }

                    skipped_first_line = true;

                    // Add back the leading whitespace that was stripped.
                    let adjusted_start = text.span().start() + line_start + leading_whitespace;
                    line_map.insert(line_num, Span::new(adjusted_start, line.len()));
                    line_num += 1;
                }
            }
            CommandPart::Placeholder(_) => {
                skip_next_line = true;
            }
        }
    }
    line_map
}

/// Calculates the correct [Span] for a [ShellCheckDiagnostic] relative to the
/// source.
fn calculate_span(diagnostic: &ShellCheckDiagnostic, line_map: &HashMap<usize, Span>) -> Span {
    // shellcheck 1-indexes columns, so subtract 1.
    let start = line_map
        .get(&diagnostic.line)
        .expect("shellcheck line corresponds to command line")
        .start()
        + diagnostic.column
        - 1;
    let len = if diagnostic.end_line > diagnostic.line {
        // this is a multiline diagnostic
        let end_line_end = line_map
            .get(&diagnostic.end_line)
            .expect("shellcheck line corresponds to command line")
            .start()
            + diagnostic.end_column
            - 1;
        end_line_end.saturating_sub(start)
    } else {
        // single line diagnostic
        (diagnostic.end_column).saturating_sub(diagnostic.column)
    };
    Span::new(start, len)
}

impl Visitor for ShellCheckRule {
    fn reset(&mut self) {
        self.document = Default::default();
    }

    fn document(
        &mut self,
        _: &mut Diagnostics,
        reason: VisitReason,
        document: &Document,
        _: SupportedVersion,
    ) {
        if reason == VisitReason::Exit {
            return;
        }

        self.document = Some(document.clone());
    }

    fn command_section(
        &mut self,
        diagnostics: &mut Diagnostics,
        reason: VisitReason,
        section: &CommandSection,
    ) {
        if reason == VisitReason::Exit {
            return;
        }

        if !SHELLCHECK_EXISTS.get_or_init(|| {
            if !program_exists(SHELLCHECK_BIN) {
                let command_keyword = support::token(section.inner(), SyntaxKind::CommandKeyword)
                    .expect(
                        "should have a
                command keyword token",
                    );
                diagnostics.exceptable_add(
                    Diagnostic::new(self.severity, "running `shellcheck` on command section")
                        .with_label(
                            "could not find `shellcheck` executable.",
                            command_keyword.text_range(),
                        )
                        .with_rule(ID)
                        .with_fix(
                            "install shellcheck (https://www.shellcheck.net) or disable this lint.",
                        ),
                    section.inner(),
                    &self.exceptable_nodes(),
                );
                return false;
            }
            true
        }) {
            return;
        }

        // Replace all placeholders in the command with dummy bash variables
        let doc = self.document.clone().expect("should have a document");
        let Some(scope) = doc.find_scope_by_position(section.inner().text_range().start().into())
        else {
            // This is the case where the command section has not been analyzed
            // e.g. it is in a task that has not been analyzed because it is a
            // duplicate.
            return;
        };
        let mut context = CommandContext::new(doc.clone(), scope);
        let Some(SanitizedCommand {
            text: sanitized_command,
            decls: cmd_decls,
            var_ranges,
            literal_ranges,
            amount_stripped,
        }) = sanitize_command(section, &mut context)
        else {
            // This is the case where the command section contains
            // mixed indentation. We silently return and allow
            // the mixed indentation lint to report this.
            return;
        };
        let env_decls = env_decl_names(section);
        let line_map = map_shellcheck_lines(section, amount_stripped);

        // create a Fenwick tree where each index is a line number
        // and each value is the length of the line.
        // For efficiency, we do this only once.
        let shift_values = lines_with_offset(&sanitized_command)
            .map(|(_, line_start, next_start)| next_start - line_start);
        let shift_tree = FenwickTree::from_iter(shift_values);
        let lines: Vec<_> = lines_with_offset(&sanitized_command)
            .map(|(line, start, _)| (line, start))
            .collect();

        match run_shellcheck(&sanitized_command) {
            Ok(sc_diagnostics) => {
                for sc_diagnostic in sc_diagnostics {
                    // Skip declarations that shellcheck is unaware of: the
                    // variables that replaced placeholders and the task's
                    // `env` declarations. ShellCheck's message always starts
                    // with the variable name that is unassigned.
                    let target_variable = sc_diagnostic
                        .message
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    if sc_diagnostic.code == SHELLCHECK_REFERENCED_UNASSIGNED
                        && (cmd_decls.contains(target_variable)
                            || env_decls.contains(target_variable))
                    {
                        continue;
                    }

                    if SHELLCHECK_CONDITIONAL_SUPPRESS.contains(&sc_diagnostic.code)
                        && let (Some(sc_start), Some(sc_end)) = (
                            byte_offset(&lines, sc_diagnostic.line, sc_diagnostic.column),
                            byte_offset(&lines, sc_diagnostic.end_line, sc_diagnostic.end_column),
                        )
                        && var_ranges.iter().chain(literal_ranges.iter()).any(|r| {
                            (r.start >= sc_start && r.end <= sc_end) // replacement within SC lint
                            || (r.start <= sc_start && r.end >= sc_end) // SC lint within replacement
                        })
                    {
                        continue;
                    }

                    diagnostics.exceptable_add(
                        shellcheck_lint(
                            self.severity,
                            &sc_diagnostic,
                            &sanitized_command,
                            &line_map,
                            &shift_tree,
                        ),
                        section.inner(),
                        &self.exceptable_nodes(),
                    )
                }
            }
            Err(e) => {
                let command_keyword = support::token(section.inner(), SyntaxKind::CommandKeyword)
                    .expect("should have a command keyword token");
                diagnostics.exceptable_add(
                    Diagnostic::new(self.severity, "running `shellcheck` on command section")
                        .with_label(e.to_string(), command_keyword.text_range())
                        .with_rule(ID)
                        .with_fix("address reported error."),
                    section.inner(),
                    &self.exceptable_nodes(),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ftree::FenwickTree;
    use pretty_assertions::assert_eq;
    use wdl_analysis::util::lines_with_offset;

    use super::ShellCheckReplacement;
    use super::normalize_replacements;
    use crate::fix;
    use crate::fix::Fixer;

    #[test]
    fn test_byte_offset() {
        let script = "echo\t$x\necho ☺ $y\n";
        let lines: Vec<_> = lines_with_offset(script)
            .map(|(line, start, _)| (line, start))
            .collect();
        assert_eq!(super::byte_offset(&lines, 1, 9), Some(5));
        assert_eq!(super::byte_offset(&lines, 1, 11), Some(7));
        assert_eq!(super::byte_offset(&lines, 2, 8), Some(17));
        assert_eq!(super::byte_offset(&lines, 2, 10), Some(19));
        assert_eq!(super::byte_offset(&lines, 3, 1), None);
    }

    #[test]
    fn test_normalize_replacements() {
        // shellcheck would see this as
        // ABBBB
        // BBBA
        let ref_str = String::from("ABBBB\nBBBA");
        let expected = String::from("AAAAA");
        let sc_rep = ShellCheckReplacement {
            line: 1,
            end_line: 2,
            column: 2,
            end_column: 4,
            precedence: 1,
            insertion_point: fix::InsertionPoint::AfterEnd,
            value: String::from("AAA"),
        };
        let shift_values =
            lines_with_offset(&ref_str).map(|(_, line_start, next_start)| next_start - line_start);
        let shift_tree = FenwickTree::from_iter(shift_values);
        let normalized = normalize_replacements(&[sc_rep], &shift_tree);
        let rep = &normalized[0];

        assert_eq!(rep.start(), 1);
        assert_eq!(rep.end(), 9);

        let mut fixer = Fixer::new(ref_str);
        fixer.apply_replacement(rep);
        assert_eq!(fixer.value(), expected);
    }

    #[test]
    fn test_normalize_replacements2() {
        let ref_str = String::from("ABBBBBBBA");
        let expected = String::from("AAAAA");
        let sc_rep = ShellCheckReplacement {
            line: 1,
            end_line: 1,
            column: 2,
            end_column: 9,
            precedence: 1,
            insertion_point: fix::InsertionPoint::AfterEnd,
            value: String::from("AAA"),
        };
        let shift_values =
            lines_with_offset(&ref_str).map(|(_, line_start, next_start)| next_start - line_start);
        let shift_tree = FenwickTree::from_iter(shift_values);
        let normalized = normalize_replacements(&[sc_rep], &shift_tree);
        let rep = &normalized[0];

        assert_eq!(rep.start(), 1);
        assert_eq!(rep.end(), 8);

        let mut fixer = Fixer::new(ref_str);
        fixer.apply_replacement(rep);
        assert_eq!(fixer.value(), expected);
    }
}
