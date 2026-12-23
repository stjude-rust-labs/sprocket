//! Implementation of the language server protocol (LSP) subcommand.

use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use clap::Parser;
use wdl::lint::Baseline;
use wdl::lint::baseline::DEFAULT_BASELINE_FILENAME;
use wdl::lsp::LevelFilter;
use wdl::lsp::LintOptions;
use wdl::lsp::ScopedSettings;
use wdl::lsp::Server;
use wdl::lsp::ServerOptions;
use wdl::lsp::SettingsResolver;
use wdl::lsp::UserOptions;

use crate::Config;
use crate::FilterReloadHandle;
use crate::Subscriber;
use crate::commands::CommandError;
use crate::commands::CommandResult;
use crate::config::CONFIG_FILENAME;

/// Arguments for the `analyzer` subcommand.
#[derive(Parser, Debug)]
#[command(author, version, about)]
pub struct Args {
    /// Use stdin and stdout for the RPC transport.
    #[clap(long, required = true)]
    pub stdio: bool,

    /// Whether or not to enable lint rules.
    #[clap(long)]
    pub lint: bool,
}

impl Args {
    /// Applies the given configuration to the CLI arguments.
    fn apply(&mut self, config: &Config) {
        self.lint |= config.analyzer.lint;
    }
}

/// Runs the `analyzer` command.
pub async fn analyzer(
    mut args: Args,
    config: Config,
    handle: FilterReloadHandle,
) -> CommandResult<()> {
    args.apply(&config);

    let cwd = std::env::current_dir().map_err(anyhow::Error::from)?;
    let resolution_context = crate::analysis::resolution_context_from_paths(
        &config.modules,
        std::slice::from_ref(&cwd),
    )?;

    Server::<Subscriber>::run(
        ServerOptions {
            name: "Sprocket".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            disable: config.check.disable,
            ignore_filename: config.common.ignore_filename(),
            feature_flags: config.common.wdl.feature_flags,
            resolution_context,
            baseline: {
                let baseline_is_configured = config.check.baseline.is_some();
                let path = config
                    .check
                    .baseline
                    .clone()
                    .unwrap_or_else(|| PathBuf::from(DEFAULT_BASELINE_FILENAME));
                Baseline::load_or_default(&path, baseline_is_configured)
                    .map_err(anyhow::Error::from)?
            },
            format: config.format,
            settings_resolver: Some(nested_settings_resolver(cwd)),
        },
        UserOptions {
            log_level: LevelFilter::from(
                handle
                    .clone_current()
                    .expect("should exist")
                    .max_level_hint()
                    .unwrap_or(tracing::metadata::LevelFilter::WARN),
            ),
            lint: LintOptions {
                enabled: args.lint,
                config: Arc::new(config.check.rules),
            },
        },
        Some(handle),
    )
    .await
    .map_err(CommandError::from)
}

/// Creates a resolver which applies a nested `sprocket.toml` to the documents
/// beneath it.
///
/// The nearest `sprocket.toml` found between a document and `root` (exclusive)
/// is merged over the configuration that was loaded for the server. Documents
/// without a nested file use the server's configuration.
fn nested_settings_resolver(root: PathBuf) -> SettingsResolver {
    // Cache by directory: `None` if the directory has no applicable settings.
    let cache: Mutex<HashMap<PathBuf, Option<Arc<ScopedSettings>>>> = Mutex::new(HashMap::new());

    SettingsResolver::new(move |document| {
        let dir = document.parent()?;
        if let Some(cached) = cache.lock().ok()?.get(dir) {
            return cached.clone();
        }

        let settings = load_nested_settings(&root, dir);
        cache
            .lock()
            .ok()?
            .insert(dir.to_path_buf(), settings.clone());
        settings
    })
}

/// Loads the settings from the nearest nested `sprocket.toml`, if any.
fn load_nested_settings(root: &Path, dir: &Path) -> Option<Arc<ScopedSettings>> {
    let path = dir
        .ancestors()
        .take_while(|ancestor| *ancestor != root && ancestor.starts_with(root))
        .map(|ancestor| ancestor.join(CONFIG_FILENAME))
        .find(|candidate| candidate.is_file())?;

    match Config::new([path.as_path()], false) {
        Ok(built) => {
            let config = built.config;
            Some(Arc::new(ScopedSettings {
                feature_flags: config.common.wdl.feature_flags,
                disable: config.check.disable,
                rules: Arc::new(config.check.rules),
                format: config.format,
            }))
        }
        Err(e) => {
            tracing::warn!(
                "ignoring invalid configuration `{path}`: {e}",
                path = path.display()
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn nearest_nested_config_wins_and_root_is_excluded() {
        let root = TempDir::new().unwrap();
        let nested = root.path().join("experimental");
        let deeper = nested.join("deeper");
        fs::create_dir_all(&deeper).unwrap();

        fs::write(root.path().join(CONFIG_FILENAME), "").unwrap();
        fs::write(
            nested.join(CONFIG_FILENAME),
            "[format]\nmax_line_length = 100\n",
        )
        .unwrap();

        // The root config is already loaded by the server, so it is not
        // treated as nested.
        assert!(load_nested_settings(root.path(), root.path()).is_none());

        let settings = load_nested_settings(root.path(), &nested).expect("should find config");
        assert_eq!(settings.format.max_line_length.get(), Some(100));

        // Directories beneath the nested config inherit it.
        let inherited = load_nested_settings(root.path(), &deeper).expect("should inherit");
        assert_eq!(inherited.format.max_line_length.get(), Some(100));

        // Directories outside of the root are never configured.
        let outside = TempDir::new().unwrap();
        assert!(load_nested_settings(root.path(), outside.path()).is_none());
    }
}
