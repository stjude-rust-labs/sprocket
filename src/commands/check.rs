//! Implementation of the `check` and `lint` subcommands.

use std::collections::BTreeSet;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use anyhow::anyhow;
use clap::Parser;
use clap::builder::PossibleValuesParser;
use ignore::WalkBuilder;
use nonempty::NonEmpty;
use tracing::debug;
use tracing::info;
use tracing::warn;
use wdl::ast::AstNode;
use wdl::ast::Severity;
use wdl::diagnostics::DiagnosticCounts;
use wdl::diagnostics::emit_diagnostics;
use wdl::lint::Baseline;
use wdl::lint::BaselineEntry;
use wdl::lint::RuleSeverity;
use wdl::lint::baseline::DEFAULT_BASELINE_FILENAME;
use wdl_modules::resolver::validate_module_content;

use super::explain::ALL_RULE_IDS;
use crate::Config;
use crate::analysis::Analysis;
use crate::analysis::Source;
use crate::commands::Action;
use crate::commands::CommandError;
use crate::commands::CommandOutput;
use crate::commands::CommandResult;

/// Baseline generation action.
const GENERATE: Action = Action::new("Generated", "generate");

/// Common arguments for the `check` and `lint` subcommands.
#[derive(Parser, Debug)]
#[command(author, version, about)]
pub struct Common {
    /// A set of source documents as files, directories, or URLs.
    #[clap(value_name = "SOURCE")]
    pub sources: Vec<Source>,

    /// Disables an analysis or lint rule if it would have been included
    /// otherwise.
    ///
    /// Repeat the flag multiple times to except multiple rules or tags. This is
    /// additive with rules turned off in config files.
    #[clap(long, value_name = "RULE",
        value_parser = PossibleValuesParser::new(ALL_RULE_IDS.iter()),
        ignore_case = true,
        action = clap::ArgAction::Append,
        num_args = 1,
        hide_possible_values = true,
    )]
    pub off: Vec<String>,

    /// Sets a rule's severity to `warning`.
    ///
    /// Repeat the flag to set multiple rules. This takes precedence over the
    /// severity in config files and over `--note`. It does not enable a
    /// rule that is disabled via `--off`.
    #[clap(long, value_name = "RULE",
        value_parser = PossibleValuesParser::new(ALL_RULE_IDS.iter()),
        ignore_case = true,
        action = clap::ArgAction::Append,
        num_args = 1,
        hide_possible_values = true,
    )]
    pub warn: Vec<String>,

    /// Sets a rule's severity to `note`.
    ///
    /// Repeat the flag to set multiple rules. This takes precedence over the
    /// severity in config files. It does not enable a rule that is
    /// disabled via `--off`.
    #[clap(long, value_name = "RULE",
        value_parser = PossibleValuesParser::new(ALL_RULE_IDS.iter()),
        ignore_case = true,
        action = clap::ArgAction::Append,
        num_args = 1,
        hide_possible_values = true,
    )]
    pub note: Vec<String>,

    /// Causes the command to fail if warnings were reported.
    #[clap(long)]
    pub deny_warnings: bool,

    /// Causes the command to fail if notes were reported.
    ///
    /// Implies `--deny-warnings`.
    #[clap(long)]
    pub deny_notes: bool,

    /// Suppress diagnostics from documents that were not explicitly provided in
    /// the sources list (i.e., were imported from a provided source).
    ///
    /// If the sources list contains a directory, an error will be raised.
    #[arg(long)]
    pub suppress_imports: bool,

    /// Show diagnostics for remote documents.
    ///
    /// By default, when checking a local document remote diagnostics are
    /// suppressed. This flag will show diagnostics for remote documents.
    /// This flag has no effect when checking a remote document.
    #[arg(long)]
    pub show_remote_diagnostics: bool,

    /// Hide diagnostics with `note` severity.
    #[arg(long, conflicts_with_all = ["deny_notes"])]
    pub hide_notes: bool,

    /// Hide diagnostics with `warning` or `note` severity.
    #[arg(long, conflicts_with_all = ["deny_warnings"])]
    pub hide_warnings: bool,

    /// Generate a baseline file from current diagnostics and exit.
    // An explicit `display_order` is set on this and the following arguments
    // (including `CheckArgs::lint`) so that they sort after the globally
    // propagated arguments in `--help`; see `run::Args::show_task_stderr`.
    #[arg(long, conflicts_with = "no_baseline", display_order = 100)]
    pub generate_baseline: bool,

    /// Ignore the baseline file for this run.
    #[arg(long, display_order = 101)]
    pub no_baseline: bool,
}

/// Arguments for the `check` subcommand.
#[derive(Parser, Debug)]
#[command(author, version, about)]
pub struct CheckArgs {
    /// The common command line arguments.
    #[command(flatten)]
    pub common: Common,

    /// Enable lint checks in addition to validation errors.
    // See `Common::generate_baseline` for why an explicit `display_order` is
    // set.
    #[arg(short, long, display_order = 102)]
    pub lint: bool,
}

/// Arguments for the `lint` subcommand.
#[derive(Parser, Debug)]
#[command(author, version, about)]
pub struct LintArgs {
    /// The command command line arguments.
    #[command(flatten)]
    pub common: Common,
}

/// Finds the roots of all modules at or below the given directory sources.
///
/// Directories matched by the ignore file are skipped, as they are for WDL
/// document discovery.
fn find_module_roots(
    sources: &[Source],
    ignore_filename: Option<&str>,
) -> anyhow::Result<BTreeSet<PathBuf>> {
    let mut roots = BTreeSet::new();
    for source in sources {
        let Source::Directory(dir) = source else {
            continue;
        };

        let mut walker = WalkBuilder::new(dir);
        if let Some(ignore_filename) = ignore_filename {
            walker.add_custom_ignore_filename(ignore_filename);
        }
        walker
            .standard_filters(false)
            .parents(true)
            .filter_entry(|entry| entry.file_name() != ".git" && entry.file_name() != ".sprocket");

        for entry in walker.build() {
            let entry =
                entry.with_context(|| format!("failed to read directory `{}`", dir.display()))?;
            if entry.file_type().is_some_and(|t| t.is_dir())
                && wdl_modules::module::is_module_root(entry.path())
            {
                roots.insert(entry.into_path());
            }
        }
    }

    Ok(roots)
}

/// Validates every module found in the given directory sources, returning one
/// error per invalid module.
fn validate_modules(
    sources: &[Source],
    ignore_filename: Option<&str>,
) -> anyhow::Result<Vec<Arc<anyhow::Error>>> {
    let cwd = std::env::current_dir().context("failed to get the current directory")?;

    Ok(find_module_roots(sources, ignore_filename)?
        .into_iter()
        .filter_map(|root| {
            let error = validate_module_content(&root).err()?;
            let path = pathdiff::diff_paths(&root, &cwd)
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| PathBuf::from("."));
            Some(Arc::new(
                anyhow::Error::new(error)
                    .context(format!("invalid module at `{}`", path.display())),
            ))
        })
        .collect())
}

/// Performs the `check` subcommand.
pub async fn check(args: CheckArgs, config: Config, output: CommandOutput) -> CommandResult<()> {
    let mut disabled = args.common.off;
    disabled.extend(config.check.disable.iter().cloned());

    let deny_notes = args.common.deny_notes || config.check.deny_notes;
    let deny_warnings = args.common.deny_warnings || config.check.deny_warnings || deny_notes;
    let hide_warnings = args.common.hide_warnings || config.check.hide_warnings;
    let hide_notes = args.common.hide_notes || config.check.hide_notes || hide_warnings;
    let report_mode = config.common.report_mode;

    let lint = args.lint;

    let mut sources = args.common.sources;
    if sources.is_empty() {
        sources.push(Source::default());
    }

    if args.common.suppress_imports {
        for source in sources.iter() {
            if let Source::Directory(dir) = source {
                return Err(anyhow!(
                    "`--suppress-imports` was specified but the provided inputs contain a \
                     directory: `{dir}`",
                    dir = dir.display()
                )
                .into());
            }
        }
    }

    let show_remote_diagnostics = {
        let any_remote_sources = sources
            .iter()
            .any(|source| matches!(source, Source::File(url) if url.scheme() != "file"));

        if any_remote_sources {
            info!("remote source detected, showing all remote diagnostics");
        }

        any_remote_sources || args.common.show_remote_diagnostics
    };

    let baseline_is_configured = config.check.baseline.is_some();
    let baseline_path = config
        .check
        .baseline
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_BASELINE_FILENAME));

    let baseline = if args.common.no_baseline || args.common.generate_baseline {
        None
    } else {
        Baseline::load_or_default(&baseline_path, baseline_is_configured)
            .map_err(anyhow::Error::from)?
    };
    let mut matcher = baseline.as_ref().map(|b| b.matcher());

    let provided_source_uris = sources
        .iter()
        .flat_map(|s| s.as_url())
        .cloned()
        .collect::<HashSet<_>>();

    let mut rules_config = config.check.rules;
    for rule in &args.common.note {
        rules_config.set_severity(rule, RuleSeverity::Note);
    }
    for rule in &args.common.warn {
        rules_config.set_severity(rule, RuleSeverity::Warning);
    }
    for exception in disabled {
        rules_config.set_severity(&exception, RuleSeverity::Off);
    }

    let module_errors = validate_modules(&sources, config.common.ignore_filename().as_deref())?;

    let results = Analysis::default()
        .extend_sources(sources)
        .rules_config(rules_config.clone())
        .linting(lint)
        .fallback_version(config.common.wdl.fallback_version.into())
        .modules_config(config.modules.clone())
        .feature_flags(config.common.wdl.feature_flags)
        .ignore_filename(config.common.ignore_filename())
        .run(report_mode, output.colorize())
        .await
        .map_err(CommandError::from)?;

    if args.common.generate_baseline {
        let mut baseline_entries: Vec<BaselineEntry> = Vec::new();
        let baseline_dir = std::fs::canonicalize(
            baseline_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new(".")),
        )
        .unwrap_or_else(|_| {
            baseline_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf()
        });

        for result in results.as_slice() {
            let uri = result.document().uri();
            let entry_path = match uri.scheme() {
                "file" => {
                    let doc_path = match uri.to_file_path() {
                        Ok(p) => std::fs::canonicalize(&p).unwrap_or(p),
                        Err(()) => {
                            warn!("skipping source `{uri}` with unparsable file path");
                            continue;
                        }
                    };
                    pathdiff::diff_paths(&doc_path, &baseline_dir)
                        .and_then(|p| p.to_str().map(String::from))
                        .unwrap_or_else(|| uri.to_string())
                }
                "http" | "https" => {
                    if !show_remote_diagnostics {
                        continue;
                    }
                    uri.to_string()
                }
                scheme => {
                    warn!(
                        "skipping source `{uri}` with unknown scheme `{scheme}` during baseline \
                         generation"
                    );
                    continue;
                }
            };

            for d in result.document().diagnostics() {
                if matches!(d.severity(), Severity::Warning | Severity::Note)
                    && args.common.suppress_imports
                    && !provided_source_uris.contains(&uri)
                {
                    continue;
                }

                if d.severity() == Severity::Error {
                    continue;
                }

                if let Some(rule) = d.rule()
                    && let Some(label) = d.labels().next()
                    && let Some(hash) = result.document().hash_span(label.span())
                {
                    baseline_entries.push(BaselineEntry::new(rule, &entry_path, hash));
                }
            }
        }

        let mut new_baseline = Baseline::new(baseline_entries);
        new_baseline.sort();
        new_baseline
            .write(&baseline_path)
            .context("failed to write baseline file")?;
        output.completed_stderr(
            GENERATE,
            format!(
                "baseline with {} diagnostic(s) at `{}`",
                new_baseline.entries().len(),
                baseline_path.display()
            ),
        );
        return Ok(());
    }

    let mut counts = DiagnosticCounts::default();

    for result in results {
        let uri = &result.document().uri();

        match uri.scheme() {
            "file" => {}
            "http" | "https" => {
                if !show_remote_diagnostics {
                    continue;
                }
            }
            scheme => {
                warn!("skipping source `{uri}` with unknown scheme `{scheme}`");
                continue;
            }
        };

        let mut diagnostics = result.document().diagnostics().peekable();

        if diagnostics.peek().is_some() {
            let path = result.document().path().to_string();
            let source = result.document().root().text().to_string();

            emit_diagnostics(
                &path,
                &source,
                diagnostics.filter(|d| {
                    if matches!(d.severity(), Severity::Warning | Severity::Note)
                        && args.common.suppress_imports
                        && !provided_source_uris.contains(uri)
                    {
                        return false;
                    }

                    let matched = d.severity() != Severity::Error
                        && matcher
                            .as_mut()
                            .is_some_and(|m| m.is_suppressed(d, result.document()));

                    let hidden = match d.severity() {
                        Severity::Error => false,
                        Severity::Warning => hide_warnings,
                        Severity::Note => hide_notes,
                    };
                    if hidden {
                        return false;
                    }

                    if matched {
                        return false;
                    }

                    match d.severity() {
                        Severity::Error => counts.errors += 1,
                        Severity::Warning => counts.warnings += 1,
                        Severity::Note => counts.notes += 1,
                    }
                    true
                }),
                report_mode,
                output.colorize(),
            )
            .context("failed to emit diagnostics")?;
        }
    }

    if let Some(matcher) = &matcher {
        let mut has_excepted_rules = false;
        let mut has_lint_rules = false;

        let mut groups = std::collections::BTreeMap::new();
        let mut stale_count = 0usize;
        for entry in matcher.stale_entries() {
            // <https://github.com/stjude-rust-labs/sprocket/issues/1378>:
            //
            // Don't report stale entries for:
            // * Excepted rules
            // * Or lint rules generally if we aren't linting
            if !lint && wdl::lint::ALL_RULE_IDS.contains(&entry.rule()) {
                has_lint_rules = true;
                continue;
            }
            if rules_config
                .severity(entry.rule())
                .is_some_and(|severity| severity == RuleSeverity::Off)
            {
                has_excepted_rules = true;
                continue;
            }

            debug!(
                rule = entry.rule(),
                path = entry.path(),
                "stale baseline entry"
            );
            *groups.entry((entry.rule(), entry.path())).or_insert(0usize) += 1;
            stale_count += 1;
        }

        if has_lint_rules {
            warn!("baseline was generated with `--lint`");
        }

        if has_excepted_rules {
            warn!("baseline contains excepted rules");
        }

        if !groups.is_empty() {
            let mut listing = String::new();
            for ((rule, path), count) in &groups {
                listing.push_str(&format!(
                    "\n  - {count} stale `{rule}` diagnostic{plural} from `{path}`",
                    plural = if *count == 1 { "" } else { "s" },
                ));
            }
            return Err(anyhow!(
                "the baseline contains {stale_count} stale entr{plural} for diagnostics that no \
                 longer exist:{listing}\nrerun with `--generate-baseline` to update it",
                plural = if stale_count == 1 { "y" } else { "ies" },
            )
            .into());
        }
    }

    if let Some(mut errors) = NonEmpty::from_vec(module_errors) {
        if let Some(e) = counts.verify_no_errors() {
            errors.push(Arc::new(e));
        }
        return Err(errors.into());
    }

    if let Some(e) = counts.verify_no_errors() {
        return Err(e.into());
    } else if deny_warnings && let Some(e) = counts.verify_no_warnings(true) {
        return Err(e.into());
    } else if deny_notes && let Some(e) = counts.verify_no_notes(true) {
        return Err(e.into());
    }

    Ok(())
}

/// Performs the `lint` subcommand.
pub async fn lint(args: LintArgs, config: Config, output: CommandOutput) -> CommandResult<()> {
    check(
        CheckArgs {
            common: args.common,
            lint: true,
        },
        config,
        output,
    )
    .await
}
