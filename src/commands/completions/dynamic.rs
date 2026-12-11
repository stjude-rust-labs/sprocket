use std::io::Write as _;
use std::time::Duration;

use clap::Parser as _;
use wdl::ast::Severity;

use crate::Cli;
use crate::Config;
use crate::analysis::Source;
use crate::analysis::analyze_singular_source;
use crate::commands::Commands;
use crate::commands::inputs::InputProcessor;
use crate::system::v1::exec::select_target;

pub(crate) async fn complete() {
    // Analysis may block while resolving imports, so the subprocess needs its
    // own deadline.
    if std::thread::Builder::new()
        .spawn(|| {
            std::thread::sleep(Duration::from_secs(2));
            std::process::exit(0);
        })
        .is_err()
    {
        return;
    }
    if let Some(keys) = input_keys().await {
        let mut stdout = std::io::stdout().lock();
        for key in keys {
            if writeln!(stdout, "{key}=").is_err() {
                break;
            }
        }
    }
}

async fn input_keys() -> Option<Vec<String>> {
    let mut request = std::env::args().skip(2);
    let prefix = request.next()?;
    if prefix.starts_with(['-', '@']) || prefix.contains('=') {
        return None;
    }
    let line = request.next()?;
    let completed = line.strip_suffix(&prefix)?;
    if !completed.ends_with(char::is_whitespace) {
        return None;
    }
    let mut args = shlex::split(completed)?;
    const MARKER: &str = "__sprocket_input_completion__";
    args.push(MARKER.to_owned());
    let cli = crate::with_large_stack(move || Cli::try_parse_from(&args)).ok()?;
    let Commands::Run(run) = cli.command else {
        return None;
    };
    if run.help || run.inputs.last().map(String::as_str) != Some(MARKER) {
        return None;
    }
    let source = run.source.as_ref()?;
    if !matches!(source, Source::File(_)) {
        return None;
    }
    let mut config = Config::new(
        cli.config.iter().map(|path| path.as_path()),
        cli.skip_config_search,
    )
    .ok()?
    .config;
    config.common.no_ignore |= cli.no_ignore;
    let document = analyze_singular_source(
        source,
        config.common.wdl.fallback_version.into(),
        config.modules,
        config.common.wdl.feature_flags,
        config.common.ignore_filename(),
        config.common.report_mode,
        false,
    )
    .await
    .ok()?;
    if document
        .diagnostics()
        .any(|d| d.severity() == Severity::Error)
    {
        return None;
    }
    let ast = document
        .root()
        .ast_with_version_fallback(document.config().fallback_version())
        .into_v1()?;
    let target = select_target(&document, run.target.as_deref()).ok()?;
    let mut processor = InputProcessor::new(true, false, false, false);
    processor.target(&document, &ast, &target).ok()?;
    let qualified_prefix = format!("{}.", target.name());
    Some(
        processor
            .results
            .into_keys()
            .filter_map(|key| {
                let key = if run.target.is_some() {
                    key.strip_prefix(&qualified_prefix)?.to_owned()
                } else {
                    key
                };
                key.starts_with(&prefix).then_some(key)
            })
            .collect(),
    )
}
