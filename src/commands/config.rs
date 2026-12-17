//! Implementation of the config command.

use anyhow::Context;
use clap::Parser;
use clap::Subcommand;
use wdl::engine::BackendConfig;
use wdl::engine::EngineConfig;
use wdl::engine::config::default_sentinel;

use crate::commands::CommandError;
use crate::commands::CommandOutput;
use crate::commands::CommandResult;
use crate::config::Config;

/// The [Taplo schema directive] for `sprocket.toml`.
///
/// [Taplo schema directive]: https://taplo.tamasfe.dev/configuration/directives.html#the-schema-directive
const SCHEMA_DIRECTIVE: &str = "#:schema https://raw.githubusercontent.com/stjude-rust-labs/sprocket/refs/heads/main/jsonschemas/sprocket.toml.json";

/// Arguments for the `config` subcommand.
#[derive(Parser, Debug, Clone)]
pub struct Args {
    /// Subcommand for the `config` command.
    #[command(subcommand)]
    command: ConfigSubcommand,
}

impl Args {
    /// Returns `true` if the subcommand is 'Default'.
    pub fn is_default(&self) -> bool {
        matches!(self.command, ConfigSubcommand::Default)
    }
}

/// Subcommands for the `config` command.
#[derive(Subcommand, Debug, Clone)]
pub enum ConfigSubcommand {
    /// Print the JSON schema for `sprocket.toml` to stdout.
    Schema,

    /// Generates a default configuration file.
    Default,

    /// Displays the current configuration.
    Resolve(ResolveArgs),
}

/// Arguments for the `config resolve` subcommand.
#[derive(Parser, Debug, Clone)]
pub struct ResolveArgs {
    /// Unredacts any redacted secrets in the configuration.
    #[clap(long)]
    unredact: bool,
}

/// Runs the `config` command.
pub fn config(args: Args, mut config: Config, output: CommandOutput) -> CommandResult<()> {
    let mut include_schema_directive = false;
    let config = match args.command {
        ConfigSubcommand::Schema => {
            let schema = schemars::schema_for!(Config);
            let schema_pretty =
                serde_json::to_string_pretty(&schema).context("serializing config schema")?;
            output.payload(schema_pretty);
            return Ok(());
        }
        ConfigSubcommand::Default => {
            include_schema_directive = true;
            let mut config = Config::default();
            // Insert default values into tables so they serialize out
            config
                .engines
                .insert(default_sentinel().to_owned(), EngineConfig::default());
            config
                .backends
                .insert(default_sentinel().to_owned(), BackendConfig::default());
            config
        }
        ConfigSubcommand::Resolve(args) => {
            // Redact any secrets unless explicitly requested not to
            if !args.unredact {
                for engine in config.engines.values_mut() {
                    engine.redact();
                }
                for backend in config.backends.values_mut() {
                    backend.redact();
                }
            }

            config
        }
    };

    output.payload(format!(
        "{}{}",
        if include_schema_directive {
            format!("{SCHEMA_DIRECTIVE}\n\n")
        } else {
            String::new()
        },
        toml_spanner::to_string(&config)
            .context("failed to serialize configuration")
            .map_err(CommandError::Single)?
    ));
    Ok(())
}
