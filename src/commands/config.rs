//! Implementation of the config command.

use anyhow::Context;
use clap::Parser;
use clap::Subcommand;

use crate::commands::CommandError;
use crate::commands::CommandOutput;
use crate::commands::CommandResult;
use crate::config::Config;

/// The [Taplo schema directive] for `sprocket.toml`.
///
/// [Taplo schema directive]: https://taplo.tamasfe.dev/configuration/directives.html#the-schema-directive
const SCHEMA_DIRECTIVE: &str = concat!(
    "#:schema https://raw.githubusercontent.com/stjude-rust-labs/sprocket/refs/tags/v",
    env!("CARGO_PKG_VERSION"),
    "/jsonschemas/sprocket.toml.json"
);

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
            Config::default()
        }
        ConfigSubcommand::Resolve(args) => {
            // Redact any secrets unless explicitly requested not to
            if !args.unredact {
                config.run.engine.redact();
                config.server.engine.redact();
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

#[cfg(test)]
mod tests {
    use super::SCHEMA_DIRECTIVE;

    #[test]
    fn schema_directive_uses_release_tag() {
        assert_eq!(
            SCHEMA_DIRECTIVE,
            format!(
                "#:schema https://raw.githubusercontent.com/stjude-rust-labs/sprocket/refs/tags/v{}/jsonschemas/sprocket.toml.json",
                env!("CARGO_PKG_VERSION")
            )
        );
    }
}
