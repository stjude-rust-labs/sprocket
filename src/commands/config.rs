//! Implementation of the config command.

use anyhow::Context;
use clap::Parser;
use clap::Subcommand;
use serde_json::Value;
use toml_edit::DocumentMut;
use toml_edit::Item;
use toml_edit::Table;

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

/// Finds the schema for `key` in an object schema.
///
/// Nested objects are stored as a `$ref` into `$defs`, so `schema` is resolved
/// against `root` before looking up the key.
fn property<'a>(root: &'a Value, schema: &'a Value, key: &str) -> Option<&'a Value> {
    let schema = match schema.get("$ref").and_then(Value::as_str) {
        Some(reference) => root.pointer(reference.strip_prefix('#')?)?,
        None => schema,
    };

    schema.get("properties")?.get(key)
}

/// Formats the description of a schema as TOML comment lines.
fn comment(schema: &Value) -> String {
    schema
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .lines()
        .map(|line| format!("# {line}").trim_end().to_string() + "\n")
        .collect()
}

/// Adds the schema description of every entry in `table` as a comment above it.
fn document_table(root: &Value, schema: &Value, table: &mut Table) {
    for (mut key, item) in table.iter_mut() {
        let Some(schema) = property(root, schema, key.get()) else {
            continue;
        };

        let comment = comment(schema);
        if let Item::Table(table) = item {
            // Keep the blank line before the table header
            let prefix = table.decor().prefix().and_then(|p| p.as_str());
            let prefix = format!("{}{comment}", prefix.unwrap_or_default());
            table.decor_mut().set_prefix(prefix);
            document_table(root, schema, table);
        } else {
            key.leaf_decor_mut().set_prefix(comment);
        }
    }
}

/// Serializes the default configuration with each entry documented.
fn documented_default() -> anyhow::Result<String> {
    let mut document = toml_spanner::to_string(&Config::default())
        .context("failed to serialize configuration")?
        .parse::<DocumentMut>()
        .context("failed to parse the default configuration")?;

    let schema = schemars::schema_for!(Config).to_value();
    document_table(&schema, &schema, document.as_table_mut());
    Ok(format!("{SCHEMA_DIRECTIVE}\n\n{document}"))
}

/// Runs the `config` command.
pub fn config(args: Args, mut config: Config, output: CommandOutput) -> CommandResult<()> {
    match args.command {
        ConfigSubcommand::Schema => {
            let schema = schemars::schema_for!(Config);
            let schema_pretty =
                serde_json::to_string_pretty(&schema).context("serializing config schema")?;
            output.payload(schema_pretty);
        }
        ConfigSubcommand::Default => {
            output.payload(documented_default()?);
        }
        ConfigSubcommand::Resolve(args) => {
            // Redact any secrets unless explicitly requested not to
            if !args.unredact {
                config.run.engine.redact();
                config.server.engine.redact();
            }

            output.payload(
                toml_spanner::to_string(&config)
                    .context("failed to serialize configuration")
                    .map_err(CommandError::Single)?,
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asserts that every entry in `table` has a comment above it.
    fn assert_documented(table: &Table, path: &str) {
        for (name, item) in table.iter() {
            let path = format!("{path}.{name}");
            let decor = match item {
                Item::Table(table) => {
                    assert_documented(table, &path);
                    // Implicit tables have no header to put a comment above
                    if table.is_implicit() {
                        continue;
                    }
                    table.decor()
                }
                _ => table.key(name).unwrap().leaf_decor(),
            };

            let prefix = decor.prefix().and_then(|p| p.as_str()).unwrap_or_default();
            assert!(prefix.contains("# "), "`{path}` is not documented");
        }
    }

    #[test]
    fn default_config_documents_every_entry() {
        let document = documented_default().unwrap();
        // Skip the schema directive, as it would count as a comment
        let document = document.strip_prefix(SCHEMA_DIRECTIVE).unwrap();
        let document = toml_edit::Document::parse(document).unwrap().into_mut();
        assert_documented(document.as_table(), "config");
    }

    #[test]
    fn comments_do_not_change_the_default_config() {
        let plain = toml_spanner::to_string(&Config::default()).unwrap();
        let documented = documented_default().unwrap();
        assert_eq!(
            toml::from_str::<toml::Table>(&documented).unwrap(),
            toml::from_str::<toml::Table>(&plain).unwrap()
        );
    }
}
