//! Implementation of the configuration module.

use std::borrow::Cow;
use std::env;
use std::fmt;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use clap::ValueEnum;
use indexmap::IndexMap;
use schemars::JsonSchema;
use toml_spanner::Arena;
use toml_spanner::Failed;
use toml_spanner::FromToml;
use toml_spanner::Item;
use toml_spanner::Key;
use toml_spanner::Table;
use toml_spanner::TableStyle;
use toml_spanner::ToToml;
use toml_spanner::ToTomlError;
use toml_spanner::Toml;
use toml_spanner::helper::display;
use toml_spanner::helper::parse_string;
use tracing::debug;
use tracing::warn;
use url::Url;
use wdl::ast::SupportedVersion;
use wdl::diagnostics::Mode;
use wdl::engine::BackendConfig;
use wdl::engine::EngineConfig;
use wdl::engine::EvaluationConfig;
use wdl::engine::config::default_sentinel;
use wdl::format::Config as FormatConfig;
use wdl_modules::resolver::ModulesConfig;

/// Helper functions for `IndexMap` TOML serialization.
mod index_map {
    use indexmap::IndexMap;
    use toml_spanner::Arena;
    use toml_spanner::Context;
    use toml_spanner::Failed;
    use toml_spanner::FromToml;
    use toml_spanner::Item;
    use toml_spanner::Key;
    use toml_spanner::Table;
    use toml_spanner::TableStyle;
    use toml_spanner::ToToml;
    use toml_spanner::ToTomlError;

    /// Helper function for deserializing an `IndexMap` from TOML.
    pub fn from_toml<'de, V>(
        ctx: &mut Context<'de>,
        item: &Item<'de>,
    ) -> Result<IndexMap<String, V>, Failed>
    where
        V: FromToml<'de>,
    {
        let table = item.require_table(ctx)?;
        let mut map = IndexMap::default();
        let mut had_error = false;
        for (key, item) in table {
            match V::from_toml(ctx, item) {
                Ok(v) => {
                    map.insert(key.name.into(), v);
                }
                Err(_) => had_error = true,
            }
        }

        if had_error { Err(Failed) } else { Ok(map) }
    }

    /// Helper function for serializing an `IndexMap` to TOML.
    pub fn to_toml<'a, V>(
        value: &'a IndexMap<String, V>,
        arena: &'a Arena,
    ) -> Result<Item<'a>, ToTomlError>
    where
        V: ToToml,
    {
        let Some(mut table) = Table::try_with_capacity(value.len(), arena) else {
            return Err(ToTomlError::from(
                "length of table exceeded maximum capacity",
            ));
        };

        table.set_style(TableStyle::Implicit);

        for (k, v) in value {
            table.insert_unique(Key::new(k), v.to_toml(arena)?, arena);
        }

        Ok(table.into_item())
    }
}

use crate::IGNORE_FILENAME;

/// Default host.
const fn default_host() -> &'static str {
    "127.0.0.1"
}

/// Default port.
const fn default_port() -> u16 {
    8080
}

/// Default database filename.
pub const DEFAULT_DATABASE_FILENAME: &str = "sprocket.db";

/// The name of the Sprocket configuration file.
pub(crate) const CONFIG_FILENAME: &str = "sprocket.toml";

/// Returns the user-level Sprocket configuration directory, the same root
/// `sprocket.toml` is read from. Use this anywhere a path needs to live
/// alongside the user's Sprocket config.
///
/// The `SPROCKET_CONFIG_ROOT` environment variable, when set, overrides the
/// platform-specific default (this is primarily used to isolate configuration
/// during testing).
///
/// Otherwise, on macOS this is `$HOME/.config/sprocket/`, on Linux it follows
/// `$XDG_CONFIG_HOME` (typically `~/.config/sprocket/`), on Windows it lands
/// in `%APPDATA%/sprocket/`.
///
/// Returns `None` when the underlying base directory cannot be determined (no
/// `$HOME`, etc.).
pub fn config_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("SPROCKET_CONFIG_ROOT") {
        return Some(PathBuf::from(root));
    }
    #[cfg(target_os = "macos")]
    let base = dirs::home_dir().map(|p| p.join(".config"));
    #[cfg(not(target_os = "macos"))]
    let base = dirs::config_dir();
    base.map(|d| d.join("sprocket"))
}

/// Returns the user-level Sprocket cache directory.
///
/// The `SPROCKET_CACHE_ROOT` environment variable, when set, overrides the
/// platform-specific default (this is primarily used to isolate cache
/// during testing).
///
/// Otherwise, on macOS this is `$HOME/Library/Caches/sprocket`, on Linux it
/// follows `$XDG_CACHE_HOME` (typically `~/.cache/sprocket/`), on Windows it
/// lands in `%LOCALAPPDATA%/sprocket/`.
///
/// Returns `None` when the underlying base directory cannot be determined (no
/// `$HOME`, etc.).
pub fn cache_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("SPROCKET_CACHE_ROOT") {
        return Some(PathBuf::from(root));
    }

    dirs::cache_dir().map(|p| p.join("sprocket"))
}

/// The capacity for the events channels.
///
/// This is the number of events to buffer in the events channel before
/// receivers become lagged.
///
/// As `tokio::sync::broadcast` channels are used to support multiple receivers,
/// an event is only dropped from the channel once *all* receivers have read it.
///
/// If the senders are sending events faster than all receivers can read the
/// events, the channel buffer will eventually reach capacity.
///
/// When this happens, the oldest events in the buffer are dropped and receivers
/// are notified via an error on the next read that they are lagging behind.
///
/// If the capacity is reached, Sprocket will stop displaying progress
/// statistics.
///
/// The value of `5000` was chosen as a reasonable amount to make reaching
/// capacity unlikely without allocating too much space unnecessarily.
fn default_events_channel_capacity() -> u32 {
    5000
}

/// The default number of minutes a session may go without recording a
/// heartbeat before the runs it owns are considered orphaned.
///
/// Processes heartbeat far more often than this (see
/// [`ServerConfig::heartbeat_interval`]), so five minutes tolerates several
/// missed heartbeats and some clock drift between hosts sharing a database.
fn default_orphan_timeout_minutes() -> u64 {
    5
}

/// How many heartbeats a process aims to record per orphan timeout window.
///
/// Dividing the timeout by this keeps the interval under it, so a process must
/// miss several heartbeats before its runs are swept.
const HEARTBEATS_PER_ORPHAN_TIMEOUT: u32 = 5;

/// The longest a process goes between heartbeats.
///
/// The sweep shares this interval, so a ceiling keeps it responsive however
/// long the timeout is.
const MAX_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);

/// The default parallelism for the `sprocket test` command.
const DEFAULT_TEST_PARALLELISM: u32 = 50;

/// The default throttling for the `sprocket test` command.
const DEFAULT_TEST_THROTTLE: u64 = 100;

/// Represents the supported output color modes.
#[derive(Debug, Default, Clone, ValueEnum, Copy, PartialEq, Eq, Hash, JsonSchema)]
#[schemars(rename_all = "lowercase")]
pub enum ColorMode {
    /// Automatically colorize output depending on output device.
    #[default]
    Auto,
    /// Always colorize output.
    Always,
    /// Never colorize output.
    Never,
}

impl FromStr for ColorMode {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "auto" => Ok(Self::Auto),
            "always" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            _ => bail!("invalid color mode `{s}`"),
        }
    }
}

impl std::fmt::Display for ColorMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => write!(f, "auto"),
            Self::Always => write!(f, "always"),
            Self::Never => write!(f, "never"),
        }
    }
}

/// Represents the configuration for the Sprocket CLI tool.
#[derive(Debug, Clone, Default, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct Config {
    /// Configuration for the `format` command.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub format: FormatConfig,
    /// Configuration for the `check` and `lint` commands.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub check: CheckConfig,
    /// Configuration for the `analyzer` command.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub analyzer: AnalyzerConfig,
    #[toml(default, style = Header, with = index_map)]
    #[schemars(default)]
    /// Task execution engines configuration.
    pub engines: IndexMap<String, EngineConfig>,
    #[toml(default, style = Header, with = index_map)]
    #[schemars(default)]
    /// Task execution backends configuration.
    pub backends: IndexMap<String, BackendConfig>,
    /// Configuration for the `run` command.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub run: RunConfig,
    /// Configuration for the `server` command.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub server: ServerConfig,
    /// Configuration for the `test` command.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub test: TestConfig,
    /// Configuration for the `doc` command.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub doc: DocConfig,
    /// Common configuration options for all commands.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub common: CommonConfig,
    /// Configuration for the `module` command group (`[module]` section).
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub module: ModuleConfig,
    /// Configuration for the module system (`[modules]` section).
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub modules: ModulesConfig,
    /// Configuration for the `lock` command.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub lock: LockConfig,
}

impl Config {
    /// Gets a builder for the `[Config]`.
    pub fn builder() -> wdl::engine::config::ConfigBuilder<Self> {
        Default::default()
    }

    /// Creates an [`EvaluationConfig`] from the given config, selected engine,
    /// and selected backend.
    pub async fn create_evaluation_config(
        &self,
        engine_name: &str,
        backend_name: &str,
    ) -> Result<EvaluationConfig> {
        let engine = if let Some(engine) = self.engines.get(engine_name) {
            Some(engine.clone())
        } else if self.engines.is_empty() && engine_name == default_sentinel() {
            Some(EngineConfig::default())
        } else {
            None
        };
        let backend = if let Some(backend) = self.backends.get(backend_name) {
            Some(backend.clone())
        } else if self.backends.is_empty() && backend_name == default_sentinel() {
            Some(BackendConfig::default())
        } else {
            None
        };

        match (engine, backend) {
            (Some(engine), Some(backend)) => {
                let conf = EvaluationConfig { engine, backend };
                conf.validate().await?;
                Ok(conf)
            }
            (None, Some(_)) => Err(anyhow!(
                "an engine named `{engine_name}` is not present in the configuration"
            )),
            (Some(_), None) => Err(anyhow!(
                "a backend named `{backend_name}` is not present in the configuration"
            )),
            (None, None) => Err(anyhow!(
                "neither an engine named `{engine_name}` nor a backend named `{backend_name}` are \
                 present in the configuration"
            )),
        }
    }
}

/// Configuration for the `sprocket dev module` command group.
#[derive(Debug, Default, Clone, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct ModuleConfig {
    /// Configuration for `sprocket dev module init`.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub init: ModuleInitConfig,
}

/// Configuration for `sprocket dev module init`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct ModuleInitConfig {
    /// Default module author name.
    pub author: Option<String>,
    /// Default module author email.
    pub email: Option<String>,
    /// Default SPDX license expression.
    pub license: Option<String>,
}

impl ModuleInitConfig {
    /// Validates that configured module fields are not blank.
    fn validate(&self) -> Result<()> {
        for (field, value) in [
            ("author", &self.author),
            ("email", &self.email),
            ("license", &self.license),
        ] {
            if value
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
            {
                bail!("`module.init.{field}` cannot be empty");
            }
        }
        Ok(())
    }
}

/// Represents shared configuration options for Sprocket commands.
#[derive(Debug, Default, Clone, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct CommonConfig {
    /// Display color output.
    #[toml(default, FromToml with = parse_string, ToToml with = display)]
    #[schemars(default)]
    pub color: ColorMode,
    /// Ignore `.sprocketignore` files while discovering WDL documents.
    #[toml(skip)]
    #[schemars(skip)]
    pub no_ignore: bool,
    /// The report mode.
    #[toml(default, FromToml with = parse_string, ToToml with = display)]
    #[schemars(default)]
    pub report_mode: Mode,
    /// WDL-specific configuration.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub wdl: WdlConfig,
}

impl CommonConfig {
    /// Gets the ignore filename for document discovery.
    pub fn ignore_filename(&self) -> Option<String> {
        (!self.no_ignore).then(|| IGNORE_FILENAME.to_string())
    }
}

/// Represents a fallback WDL version to use.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(with = "String")]
pub enum FallbackVersion {
    /// Do not use a fallback WDL version.
    #[default]
    None,
    /// Fallback to the specified WDL version.
    Version(SupportedVersion),
}

impl From<SupportedVersion> for FallbackVersion {
    fn from(value: SupportedVersion) -> Self {
        Self::Version(value)
    }
}

impl From<Option<SupportedVersion>> for FallbackVersion {
    fn from(value: Option<SupportedVersion>) -> Self {
        match value {
            Some(value) => Self::Version(value),
            None => Self::None,
        }
    }
}

impl From<FallbackVersion> for Option<SupportedVersion> {
    fn from(value: FallbackVersion) -> Self {
        match value {
            FallbackVersion::None => None,
            FallbackVersion::Version(value) => Some(value),
        }
    }
}

impl<'de> FromToml<'de> for FallbackVersion {
    fn from_toml(ctx: &mut toml_spanner::Context<'de>, item: &Item<'de>) -> Result<Self, Failed> {
        if let Some(s) = item.as_str() {
            match s {
                "none" => return Ok(Self::None),
                _ => {
                    if let Ok(v) = s.parse() {
                        return Ok(Self::Version(v));
                    }
                }
            }
        }

        Err(ctx.report_custom_error("expected a supported WDL version or `none`", item))
    }
}

impl fmt::Display for FallbackVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => write!(f, "none"),
            Self::Version(v) => v.fmt(f),
        }
    }
}

/// WDL-specific configuration options shared across all commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct WdlConfig {
    /// The fallback version to use when a WDL document declares an
    /// unrecognized version (e.g., `version development`).
    #[toml(default, ToToml with = display)]
    #[schemars(default)]
    pub fallback_version: FallbackVersion,
    /// Feature flags for experimental WDL versions.
    #[toml(default, ToToml with = feature_flags)]
    #[schemars(default)]
    pub feature_flags: wdl::analysis::FeatureFlags,
}

/// TOML serialization adapter for WDL analysis feature flags.
mod feature_flags {
    use super::*;

    /// Serializes feature flags as a TOML table.
    pub fn to_toml<'a>(
        value: &wdl::analysis::FeatureFlags,
        arena: &'a Arena,
    ) -> Result<Item<'a>, ToTomlError> {
        let mut table = Table::new();
        table.set_style(TableStyle::Header);
        table.insert(Key::new("wdl_1_3"), value.wdl_1_3().into(), arena);
        table.insert(Key::new("wdl_1_4"), value.wdl_1_4().into(), arena);
        Ok(table.into_item())
    }
}

/// Represents the configuration for the Sprocket `check` and `lint` commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct CheckConfig {
    /// Rule IDs to prevent from running.
    ///
    /// This list is also honored by the `analyzer` subcommand.
    #[toml(default)]
    #[schemars(default)]
    pub disable: Vec<String>,
    /// Causes the command to fail if any warnings are reported.
    #[toml(default)]
    #[schemars(default)]
    pub deny_warnings: bool,
    /// Causes the command to fail if any notes or warnings are reported.
    #[toml(default)]
    #[schemars(default)]
    pub deny_notes: bool,
    /// Hide diagnostics with `note` severity.
    #[toml(default)]
    #[schemars(default)]
    pub hide_notes: bool,
    /// Hide diagnostics with `warning` and `note` severity.
    #[toml(default)]
    #[schemars(default)]
    pub hide_warnings: bool,
    /// Path to the diagnostic baseline file.
    pub baseline: Option<PathBuf>,
    /// Per-rule configuration, keyed by rule ID.
    ///
    /// Each analysis and lint rule has a table with a `severity` (`off`,
    /// `note`, or `warning`) and any parameters specific to the rule.
    #[toml(default, style = Implicit)]
    #[schemars(default)]
    pub rules: wdl::lint::Config,
}

/// Represents the configuration for the Sprocket `analyzer` command.
#[derive(Debug, Clone, Default, Toml, PartialEq, Eq, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct AnalyzerConfig {
    /// Whether to enable lint rules.
    #[toml(default)]
    #[schemars(default)]
    pub lint: bool,
}

/// Represents the configuration for the Sprocket `run` command.
#[derive(Debug, Clone, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct RunConfig {
    /// The name of the engine to use.
    #[toml(default = String::from(default_sentinel()))]
    #[schemars(default = "default_sentinel")]
    pub engine: String,
    /// The name of the backend to use.
    #[toml(default = String::from(default_sentinel()))]
    #[schemars(default = "default_sentinel")]
    pub backend: String,

    /// The capacity of the events channel used to display progress statistics.
    ///
    /// If the number of progress events being generated outpaces Sprocket's
    /// ability to read the events for displaying the progress statistics and
    /// the channel reaches its capacity, Sprocket will stop displaying progress
    /// statistics. This is most likely to occur when Sprocket has concurrently
    /// queued up a large number of tasks.
    ///
    /// Increasing the capacity will increase the size of the memory allocation
    /// made by the events channel.
    ///
    /// The default is `5000`.
    #[toml(default = default_events_channel_capacity())]
    #[schemars(default = "default_events_channel_capacity")]
    pub events_capacity: u32,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            engine: default_sentinel().into(),
            backend: default_sentinel().into(),
            events_capacity: default_events_channel_capacity(),
        }
    }
}

/// Database configuration.
#[derive(Debug, Clone, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct DatabaseConfig {
    /// Database URL (e.g., `sqlite://sprocket.db`). Defaults to `sprocket.db`
    /// in the output directory. in the output directory.
    #[toml(default = String::from(default_sentinel()))]
    #[schemars(default = "default_sentinel")]
    pub url: String,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: default_sentinel().into(),
        }
    }
}

impl DatabaseConfig {
    /// Resolves the database URL for the given output directory.
    pub(crate) fn resolve_url(&self, output_dir: &Path) -> String {
        if self.url == default_sentinel() {
            output_dir
                .join(DEFAULT_DATABASE_FILENAME)
                .to_string_lossy()
                .to_string()
        } else {
            self.url.clone()
        }
    }
}

/// Represents the maximum concurrent runs for the server.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(rename_all = "lowercase")]
pub enum MaxConcurrentRuns {
    /// Do not limit the number of concurrent runs.
    #[default]
    Unlimited,
    /// Use the specified maximum number of concurrent runs.
    #[schemars(untagged)]
    Limited(usize),
}

impl From<usize> for MaxConcurrentRuns {
    fn from(value: usize) -> Self {
        Self::Limited(value)
    }
}

impl From<Option<usize>> for MaxConcurrentRuns {
    fn from(value: Option<usize>) -> Self {
        match value {
            Some(value) => Self::Limited(value),
            None => Self::Unlimited,
        }
    }
}

impl From<MaxConcurrentRuns> for Option<usize> {
    fn from(value: MaxConcurrentRuns) -> Self {
        match value {
            MaxConcurrentRuns::Unlimited => None,
            MaxConcurrentRuns::Limited(value) => Some(value),
        }
    }
}

impl<'de> FromToml<'de> for MaxConcurrentRuns {
    fn from_toml(ctx: &mut toml_spanner::Context<'de>, item: &Item<'de>) -> Result<Self, Failed> {
        if let Some("unlimited") = item.as_str() {
            return Ok(Self::Unlimited);
        }

        if let Some(n) = item.as_u64().and_then(|n| usize::try_from(n).ok())
            && n > 0
        {
            return Ok(Self::Limited(n));
        }

        Err(ctx.report_custom_error(
            "expected a positive integer or `unlimited` for maximum concurrent runs",
            item,
        ))
    }
}

impl ToToml for MaxConcurrentRuns {
    fn to_toml<'a>(&'a self, _: &'a Arena) -> Result<Item<'a>, ToTomlError> {
        match self {
            Self::Unlimited => Ok(Item::string("unlimited")),
            Self::Limited(n) => Ok(i64::try_from(*n)
                .map_err(|e| ToTomlError {
                    message: format!("invalid maximum concurrent runs: {e}").into(),
                })?
                .into()),
        }
    }
}

/// Helper module for parsing `Vec<T>` from TOML.
mod parse_string_array {
    use toml_spanner::Context;
    use toml_spanner::Error;
    use toml_spanner::Failed;
    use toml_spanner::Item;

    /// Parses a list of TOML string values into a `Vec<T>` via [`FromStr`] for
    /// each item.
    ///
    /// Returns [`Failed`] when the item is not an array of strings or when the
    /// an item fails to parse.
    ///
    /// [`FromStr`]: std::str::FromStr
    pub fn from_toml<'de, T>(ctx: &mut Context<'de>, item: &Item<'de>) -> Result<Vec<T>, Failed>
    where
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
    {
        let Some(list) = item.as_array() else {
            return Err(ctx.report_expected_but_found(&"an array of strings", item));
        };

        list.iter()
            .map(|i| match i.parse::<T>() {
                Ok(val) => Ok(val),
                Err(e) => Err(ctx.push_error(Error::custom(e, item.span()))),
            })
            .collect()
    }
}

/// Helper module for converting `Vec<T>` to TOML.
mod display_array {
    use toml_spanner::Arena;
    use toml_spanner::Array;
    use toml_spanner::Item;
    use toml_spanner::ToTomlError;

    /// Converts a slice of values to a TOML array of strings via [`Display`].
    ///
    /// Each element in the array is formatted as a string that is allocated in
    /// the arena so it lives as long as other parsed data.
    ///
    /// [`Display`]: std::fmt::Display
    pub fn to_toml<'a, T>(values: &[T], arena: &'a Arena) -> Result<Item<'a>, ToTomlError>
    where
        T: std::fmt::Display,
    {
        let mut array = Array::new();

        for value in values {
            array.push(Item::string(arena.alloc_str(&value.to_string())), arena);
        }

        Ok(array.into_item())
    }
}

/// Server configuration.
#[derive(Debug, Clone, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct ServerConfig {
    /// Host to bind to.
    #[toml(default = String::from(default_host()))]
    #[schemars(default = "default_host")]
    pub host: String,
    /// Port to bind to.
    #[toml(default = default_port())]
    #[schemars(default = "default_port")]
    pub port: u16,
    /// Allowed CORS origins.
    #[toml(default)]
    #[schemars(default)]
    pub allowed_origins: Vec<String>,
    /// Database configuration.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub database: DatabaseConfig,
    /// Allowed file paths for file-based workflows.
    #[toml(default)]
    #[schemars(default)]
    pub allowed_file_paths: Vec<PathBuf>,
    /// Allowed URL prefixes for URL-based workflows.
    #[toml(default, FromToml with = parse_string_array, ToToml with = display_array)]
    #[schemars(default)]
    pub allowed_urls: Vec<Url>,
    /// Maximum concurrent workflows.
    #[toml(default)]
    #[schemars(default)]
    pub max_concurrent_runs: MaxConcurrentRuns,
    /// The name of the engine to use.
    #[toml(default = String::from(default_sentinel()))]
    #[schemars(default = "default_sentinel")]
    pub engine: String,
    /// The name of the backend to use.
    #[toml(default = String::from(default_sentinel()))]
    #[schemars(default = "default_sentinel")]
    pub backend: String,
    /// How many minutes a session may go without recording a heartbeat before
    /// the runs it owns are marked `orphaned`. Applies to `sprocket run`
    /// invocations as well as servers.
    #[toml(default = default_orphan_timeout_minutes())]
    #[schemars(default = "default_orphan_timeout_minutes")]
    pub orphan_timeout_minutes: u64,
    /// Minutes to wait, after a shutdown signal, for running tasks to finish
    /// before canceling them. Unset waits until a second signal. Has no effect
    /// in fast failure mode.
    pub shutdown_timeout_minutes: Option<u64>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host().into(),
            port: default_port(),
            allowed_origins: Vec::new(),
            database: DatabaseConfig::default(),
            allowed_file_paths: Vec::new(),
            allowed_urls: Vec::new(),
            max_concurrent_runs: Default::default(),
            engine: default_sentinel().into(),
            backend: default_sentinel().into(),
            orphan_timeout_minutes: default_orphan_timeout_minutes(),
            shutdown_timeout_minutes: None,
        }
    }
}

impl ServerConfig {
    /// The interval at which a process records a liveness heartbeat on the
    /// session it owns, and a server re-sweeps for sessions that have stopped
    /// recording one.
    ///
    /// Derived from [`Self::orphan_timeout_minutes`] rather than configured
    /// separately: an interval at or above the timeout would let a server
    /// declare its own live runs orphaned. [`Self::validate`] rejects a zero
    /// timeout, which `tokio::time::interval` would panic on.
    pub fn heartbeat_interval(&self) -> Duration {
        (self.orphan_timeout() / HEARTBEATS_PER_ORPHAN_TIMEOUT).min(MAX_HEARTBEAT_INTERVAL)
    }

    /// The duration a session may go without a heartbeat before the runs it
    /// owns are considered orphaned.
    pub fn orphan_timeout(&self) -> Duration {
        Duration::from_mins(self.orphan_timeout_minutes)
    }

    /// Validates and normalizes the server configuration.
    ///
    /// This method:
    ///
    /// - Validates that all allowed URLs can be parsed as URLs
    /// - Canonicalizes all allowed file paths
    /// - Deduplicates and sorts allowed file paths
    /// - Deduplicates and sorts allowed URL prefixes
    ///
    /// # Errors
    ///
    /// Returns an error if any URL cannot be parsed or any path cannot be
    /// canonicalized.
    pub fn validate(&mut self) -> Result<()> {
        // Validate max concurrent workflows is at least 1
        if let MaxConcurrentRuns::Limited(max) = self.max_concurrent_runs
            && max == 0
        {
            bail!("`max_concurrent_runs` must be at least 1");
        }

        // Validate that all allowed URLs are based
        for url in &self.allowed_urls {
            if url.cannot_be_a_base() {
                bail!("invalid URL in `allowed_urls`: `{url}`");
            }
        }

        // Validate the orphan timeout is at least a minute
        if self.orphan_timeout_minutes == 0 {
            bail!("`orphan_timeout_minutes` must be at least 1");
        }

        // Validate the shutdown timeout is at least a minute, if set
        if self.shutdown_timeout_minutes == Some(0) {
            bail!("`shutdown_timeout_minutes` must be at least 1");
        }

        // Canonicalize file paths
        self.allowed_file_paths = self
            .allowed_file_paths
            .iter()
            .map(|p| {
                p.canonicalize().with_context(|| {
                    format!(
                        "failed to canonicalize path in `allowed_file_paths`: `{}`",
                        p.display()
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        // Add file URLs to allowed file paths
        // The inverse isn't required as `file://` URLs aren't checked against the allowed URLs list.
        let file_paths = self
            .allowed_urls
            .iter()
            .filter_map(|url| {
                if url.scheme() == "file" {
                    match url.to_file_path() {
                        Ok(path) => Some(Ok(path)),
                        Err(_) => Some(Err(anyhow!(
                            "failed to convert allowed URL to file path: `{url}`"
                        ))),
                    }
                } else {
                    None
                }
            })
            .collect::<Result<Vec<_>, _>>()?;

        self.allowed_file_paths.extend(file_paths);

        // Deduplicate and sort file paths
        self.allowed_file_paths.sort();
        self.allowed_file_paths.dedup();

        // Remove `file://` URLs, deduplicate, and sort
        self.allowed_urls.retain(|url| url.scheme() != "file");
        self.allowed_urls.sort();
        self.allowed_urls.dedup();

        Ok(())
    }
}

/// `test` command configuration.
#[derive(Debug, Clone, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct TestConfig {
    /// Number of test executions to run in parallel.
    ///
    /// The default is `50`.
    #[toml(default = DEFAULT_TEST_PARALLELISM)]
    pub parallelism: u32,
    /// Delay between submitting initial test executions, in milliseconds.
    ///
    /// Once the `parallelism` permits are exhausted, this throttle delay is
    /// ignored and new tests are submitted eagerly as prior tests complete and
    /// free permits.
    ///
    /// The default is `100` milliseconds.
    #[toml(default = DEFAULT_TEST_THROTTLE)]
    pub throttle: u64,
    /// Directory containing test fixture files.
    ///
    /// If not set, fixtures are resolved from `<workspace>/test/fixtures`.
    pub fixtures_dir: Option<PathBuf>,
    /// Directory containing executable files to run for custom assertions.
    ///
    /// If not set, executables are resolved from `<workspace>/test/bin`.
    pub bin_dir: Option<PathBuf>,
    /// Directory to use for executing tests.
    ///
    /// If not set, runs are written to `<workspace>/test/runs`.
    pub run_dir: Option<PathBuf>,
    /// Whether to enable arbitrary code execution for custom test assertions.
    ///
    /// **Warning:** this may run arbitrary user code on the host machine!
    #[toml(default)]
    #[schemars(default)]
    pub enable_custom_assertions: bool,
}

impl Default for TestConfig {
    fn default() -> Self {
        Self {
            parallelism: DEFAULT_TEST_PARALLELISM,
            throttle: DEFAULT_TEST_THROTTLE,
            fixtures_dir: None,
            bin_dir: None,
            run_dir: None,
            enable_custom_assertions: false,
        }
    }
}

impl TestConfig {
    /// Validates the configuration.
    fn validate(&self) -> Result<()> {
        if self.parallelism == 0 {
            return Err(anyhow!("`parallelism` must be greater than `0`"));
        }
        Ok(())
    }
}

/// Sentinel value used throughout `DocConfig`.
fn sentinel_doc_config_value() -> &'static str {
    "none"
}

/// `doc` command configuration.
#[derive(Debug, Clone, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct DocConfig {
    /// Path to a Markdown file to embed in the `<output>/index.html` file.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub index_page: String,
    /// Path to an SVG logo to embed on each page.
    ///
    /// If not supplied, the default Sprocket logo will be used.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub logo: String,
    /// Path to an alternate light mode SVG logo to embed on each page.
    ///
    /// If not supplied, the `logo` SVG will be used; or if that is also not
    /// supplied, the default Sprocket logo will be used.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub alt_light_logo: String,
    /// An optional link to the project's homepage.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub homepage_url: String,
    /// An optional link to the project's GitHub repository.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub github_url: String,
    /// An optional link to the project's Slack workspace.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub slack_url: String,
    /// Initialize pages in light mode instead of the default dark mode.
    #[toml(default)]
    #[schemars(default)]
    pub light_mode: bool,
    /// Configuration for custom HTML to embed in generated pages.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub extra_html: DocExtraHtmlConfig,
    /// Search-engine-optimization metadata embedded in each page's `<head>`.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub seo: DocSeoConfig,
}

impl Default for DocConfig {
    fn default() -> Self {
        Self {
            index_page: sentinel_doc_config_value().into(),
            logo: sentinel_doc_config_value().into(),
            alt_light_logo: sentinel_doc_config_value().into(),
            homepage_url: sentinel_doc_config_value().into(),
            github_url: sentinel_doc_config_value().into(),
            slack_url: sentinel_doc_config_value().into(),
            light_mode: false,
            extra_html: DocExtraHtmlConfig::default(),
            seo: DocSeoConfig::default(),
        }
    }
}

impl DocConfig {
    /// Get the path to the Markdown file to be embedded in the root index page,
    /// if configured.
    pub fn index_page(&self) -> Option<PathBuf> {
        if self.index_page == sentinel_doc_config_value() {
            None
        } else {
            Some(PathBuf::from(&self.index_page))
        }
    }

    /// Get the path to the logo file, if configured.
    pub fn logo(&self) -> Option<PathBuf> {
        if self.logo == sentinel_doc_config_value() {
            None
        } else {
            Some(PathBuf::from(&self.logo))
        }
    }

    /// Get the path to the alternate light mode logo file, if configured.
    pub fn alt_light_logo(&self) -> Option<PathBuf> {
        if self.alt_light_logo == sentinel_doc_config_value() {
            None
        } else {
            Some(PathBuf::from(&self.alt_light_logo))
        }
    }

    /// Get the URL to the project's homepage, if configured.
    pub fn homepage_url(&self) -> Option<Url> {
        if self.homepage_url == sentinel_doc_config_value() {
            None
        } else {
            Some(Url::from_str(&self.homepage_url).expect("validated already"))
        }
    }

    /// Get the URL to the project's GitHub, if configured.
    pub fn github_url(&self) -> Option<Url> {
        if self.github_url == sentinel_doc_config_value() {
            None
        } else {
            Some(Url::from_str(&self.github_url).expect("validated already"))
        }
    }

    /// Get the URL to the project's Slack workspace, if configured.
    pub fn slack_url(&self) -> Option<Url> {
        if self.slack_url == sentinel_doc_config_value() {
            None
        } else {
            Some(Url::from_str(&self.slack_url).expect("validated already"))
        }
    }

    /// Validates the configuration.
    pub fn validate(&self) -> Result<()> {
        if self.homepage_url != sentinel_doc_config_value() {
            match Url::from_str(&self.homepage_url) {
                Ok(_) => Ok(()),
                Err(e) => Err(anyhow!("error while parsing configured homepage URL: {e}")),
            }?;
        }
        if self.github_url != sentinel_doc_config_value() {
            match Url::from_str(&self.github_url) {
                Ok(_) => Ok(()),
                Err(e) => Err(anyhow!("error while parsing configured GitHub URL: {e}")),
            }?;
        }
        if self.slack_url != sentinel_doc_config_value() {
            match Url::from_str(&self.slack_url) {
                Ok(_) => Ok(()),
                Err(e) => Err(anyhow!("error while parsing configured slack url: {e}")),
            }?;
        }
        self.seo.validate()?;
        Ok(())
    }
}

/// `doc.extra_html` command configuration.
#[derive(Debug, Clone, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct DocExtraHtmlConfig {
    /// Path to an HTML file that should have its contents embedded in each HTML
    /// page, immediately before the closing `<head>` tag.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub head: String,
    /// Path to an HTML file that should have its contents embedded in each HTML
    /// page, immediately after the opening `<body>` tag.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub body_open: String,
    /// Path to an HTML file that should have its contents embedded in each HTML
    /// page, immediately before the closing `<body>` tag.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub body_close: String,
}

impl DocExtraHtmlConfig {
    /// Get the path to the head open HTML file, if configured.
    pub fn head(&self) -> Option<PathBuf> {
        if self.head == sentinel_doc_config_value() {
            None
        } else {
            Some(PathBuf::from(&self.head))
        }
    }

    /// Get the path to the body open HTML file, if configured.
    pub fn body_open(&self) -> Option<PathBuf> {
        if self.body_open == sentinel_doc_config_value() {
            None
        } else {
            Some(PathBuf::from(&self.body_open))
        }
    }

    /// Get the path to the body close HTML file, if configured.
    pub fn body_close(&self) -> Option<PathBuf> {
        if self.body_close == sentinel_doc_config_value() {
            None
        } else {
            Some(PathBuf::from(&self.body_close))
        }
    }
}

impl Default for DocExtraHtmlConfig {
    fn default() -> Self {
        Self {
            head: sentinel_doc_config_value().into(),
            body_open: sentinel_doc_config_value().into(),
            body_close: sentinel_doc_config_value().into(),
        }
    }
}

/// `doc.seo` command configuration.
///
/// Site-level search-engine-optimization metadata embedded into each page's
/// `<head>`. Every field is optional.
#[derive(Debug, Clone, PartialEq, Eq, Toml, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct DocSeoConfig {
    /// Site title. When set, each page's `<title>` becomes `"<page> | <title>"`
    /// and drives `og:site_name`.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub title: String,
    /// Default page description (`<meta name="description">` and the Open Graph
    /// and Twitter Card descriptions).
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub description: String,
    /// Content author (`<meta name="author">`).
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub author: String,
    /// Keywords (`<meta name="keywords">`).
    #[toml(default)]
    #[schemars(default)]
    pub keywords: Vec<String>,
    /// Absolute site base URL used to build per-page `<link rel="canonical">`
    /// and `og:url` values.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub base_url: String,
    /// Social-preview image URL (`og:image`, `twitter:image`).
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub image_url: String,
    /// Open Graph locale (`og:locale`); defaults to `en_US` when unset.
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub locale: String,
    /// Twitter handle, including the leading `@` (`twitter:site`,
    /// `twitter:creator`).
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub twitter_handle: String,
    /// Robots directive (`<meta name="robots">`, e.g. `index, follow`).
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub robots: String,
    /// Browser theme color (`<meta name="theme-color">`).
    #[toml(default = String::from(sentinel_doc_config_value()))]
    #[schemars(default = "sentinel_doc_config_value")]
    pub theme_color: String,
}

impl DocSeoConfig {
    /// Returns the value unless it is the unset sentinel.
    fn present(value: &str) -> Option<String> {
        if value == sentinel_doc_config_value() {
            None
        } else {
            Some(value.to_string())
        }
    }

    /// Get the configured site title, if any.
    pub fn title(&self) -> Option<String> {
        Self::present(&self.title)
    }

    /// Get the configured page description, if any.
    pub fn description(&self) -> Option<String> {
        Self::present(&self.description)
    }

    /// Get the configured author, if any.
    pub fn author(&self) -> Option<String> {
        Self::present(&self.author)
    }

    /// Get the configured keywords.
    pub fn keywords(&self) -> Vec<String> {
        self.keywords.clone()
    }

    /// Get the configured base URL, if any.
    pub fn base_url(&self) -> Option<Url> {
        Self::present(&self.base_url).map(|u| Url::from_str(&u).expect("validated already"))
    }

    /// Get the configured social-preview image URL, if any.
    pub fn image_url(&self) -> Option<Url> {
        Self::present(&self.image_url).map(|u| Url::from_str(&u).expect("validated already"))
    }

    /// Get the configured Open Graph locale, if any.
    pub fn locale(&self) -> Option<String> {
        Self::present(&self.locale)
    }

    /// Get the configured Twitter handle, if any.
    pub fn twitter_handle(&self) -> Option<String> {
        Self::present(&self.twitter_handle)
    }

    /// Get the configured robots directive, if any.
    pub fn robots(&self) -> Option<String> {
        Self::present(&self.robots)
    }

    /// Get the configured theme color, if any.
    pub fn theme_color(&self) -> Option<String> {
        Self::present(&self.theme_color)
    }

    /// Validates the SEO configuration.
    pub fn validate(&self) -> Result<()> {
        if self.base_url != sentinel_doc_config_value() {
            Url::from_str(&self.base_url)
                .map_err(|e| anyhow!("error while parsing configured SEO base URL: {e}"))?;
        }
        if self.image_url != sentinel_doc_config_value() {
            Url::from_str(&self.image_url)
                .map_err(|e| anyhow!("error while parsing configured SEO image URL: {e}"))?;
        }
        Ok(())
    }
}

impl Default for DocSeoConfig {
    fn default() -> Self {
        Self {
            title: sentinel_doc_config_value().into(),
            description: sentinel_doc_config_value().into(),
            author: sentinel_doc_config_value().into(),
            keywords: Vec::new(),
            base_url: sentinel_doc_config_value().into(),
            image_url: sentinel_doc_config_value().into(),
            locale: sentinel_doc_config_value().into(),
            twitter_handle: sentinel_doc_config_value().into(),
            robots: sentinel_doc_config_value().into(),
            theme_color: sentinel_doc_config_value().into(),
        }
    }
}

/// Configuration for the `lock` subcommand.
#[derive(Default, Debug, Clone, Toml, PartialEq, Eq, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct LockConfig {
    /// Configuration for locking [Library API](https://singularityhub.github.io/library-api) images.
    #[toml(default, style = Header)]
    #[schemars(default)]
    pub library: LibraryLockConfig,
}

/// Configuration for locking [Library API](https://singularityhub.github.io/library-api) images.
#[derive(Default, Debug, Clone, Toml, PartialEq, Eq, JsonSchema)]
#[toml(Toml, rename_all = "snake_case", warn_unknown_fields)]
#[schemars(rename_all = "snake_case", deny_unknown_fields)]
pub struct LibraryLockConfig {
    /// The default registry to download images from.
    ///
    /// For `library://` container images that *don't* specify a registry (e.g.,
    /// `library://sylabs/default/alpine:3.18`), this is the registry that will
    /// be used.
    #[toml(default)]
    #[schemars(default)]
    pub registry: Option<String>,
}

impl Config {
    /// Create a new config instance by reading potential configurations.
    ///
    /// This will try to read and build each configuration source eagerly in
    /// order to provide clear error diagnostics complete with path information.
    /// This requires intermediate clones and disk reads that could be avoided.
    pub fn new<'a>(
        paths: impl IntoIterator<Item = &'a Path>,
        skip_config_search: bool,
    ) -> Result<wdl::engine::config::BuiltConfig<Self>, wdl::engine::config::BuilderError> {
        let mut builder = Config::builder();

        if !skip_config_search {
            // Start with a configuration file next to the `sprocket` executable
            if let Ok(path) = std::env::current_exe()
                && let Some(parent) = path.parent()
            {
                let path = parent.join(CONFIG_FILENAME);
                if path.exists() {
                    debug!("using configuration from `{path}`", path = path.display());
                    builder = builder.with_file_source(path);
                }
            }

            // Check the user-level Sprocket config directory.
            if let Some(dir) = config_root() {
                let path = dir.join(CONFIG_FILENAME);
                if path.exists() {
                    debug!("using configuration from `{path}`", path = path.display());
                    builder = builder.with_file_source(path);
                }
            }

            // Check PWD for a config file
            let path = Path::new(CONFIG_FILENAME);
            if path.exists() {
                debug!("using configuration from `{path}`", path = path.display());
                builder = builder.with_file_source(path);
            }

            // If provided, check config file from environment
            if let Ok(path) = env::var("SPROCKET_CONFIG")
                && !path.is_empty()
            {
                let path = Path::new(&path);
                if !path.exists() {
                    warn!(
                        "configuration file `{path}` specified with environment variable \
                         `SPROCKET_CONFIG` does not exist",
                        path = path.display()
                    );
                } else {
                    debug!("using configuration from `{path}`", path = path.display());
                    builder = builder.with_file_source(path);
                }
            }
        }

        // Merge the given files
        for path in paths {
            debug!("using configuration from `{path}`", path = path.display());
            builder = builder.with_file_source(path);
        }

        builder.try_build()
    }

    /// Validate a configuration.
    pub fn validate(&mut self) -> Result<()> {
        self.module.init.validate()?;

        if self
            .check
            .rules
            .flagged_comment
            .keywords
            .iter()
            .any(|keyword| keyword.trim().is_empty())
        {
            bail!("`check.rules.FlaggedComment.keywords` cannot contain empty keywords");
        }

        if self.run.events_capacity == 0 {
            bail!("`events_capacity` must be at least 1")
        }

        // Perform shell expansion for the given path.
        fn expand(path: &mut PathBuf) -> Result<()> {
            match shellexpand::path::full(path) {
                Ok(Cow::Borrowed(_)) => Ok(()),
                Ok(Cow::Owned(expanded)) => {
                    *path = expanded;
                    Ok(())
                }
                Err(e) => {
                    bail!(
                        "failed to expand `{var}` in path `{path}`: {cause}",
                        var = e.var_name.display(),
                        path = path.display(),
                        cause = e.cause
                    );
                }
            }
        }

        // Expand paths in the configuration for both the `run` and `server`
        // sections
        for engine in self.engines.values_mut() {
            engine.for_each_path_mut(expand)?;
        }
        for backend in self.backends.values_mut() {
            backend.for_each_path_mut(expand)?;
        }

        // Validate inner configs
        self.server.validate()?;
        self.doc.validate()?;
        self.test.validate()?;

        Ok(())
    }

    /// Attempt to convert the `Config` into a TOML string.
    pub fn to_toml_string(&self) -> std::result::Result<String, ToTomlError> {
        toml_spanner::to_string(self)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use schemars::schema_for;
    use toml_spanner::ValueMut;
    use wdl::engine::config::BackendConfig;
    use wdl::engine::config::BuiltConfig;

    use super::*;

    #[test]
    fn max_concurrent_runs_serialization() {
        let map: HashMap<&str, MaxConcurrentRuns> =
            HashMap::from_iter([("value", MaxConcurrentRuns::Unlimited)]);
        assert_eq!(
            toml_spanner::to_string(&map).unwrap(),
            "value = \"unlimited\"\n"
        );

        let map: HashMap<&str, MaxConcurrentRuns> =
            HashMap::from_iter([("value", MaxConcurrentRuns::Limited(123))]);
        assert_eq!(toml_spanner::to_string(&map).unwrap(), "value = 123\n");
    }

    #[test]
    fn max_concurrent_runs_deserialization() {
        let map: HashMap<String, MaxConcurrentRuns> =
            toml_spanner::from_str("value = 'unlimited'").unwrap();
        assert_eq!(map["value"], MaxConcurrentRuns::Unlimited);

        let map: HashMap<String, MaxConcurrentRuns> = toml_spanner::from_str("value = 12").unwrap();
        assert_eq!(map["value"], MaxConcurrentRuns::Limited(12));

        let expected_error =
            "expected a positive integer or `unlimited` for maximum concurrent runs at `value`";

        let error = toml_spanner::from_str::<HashMap<String, MaxConcurrentRuns>>("value = 'wrong'")
            .unwrap_err();
        assert_eq!(error.to_string(), expected_error);

        let error =
            toml_spanner::from_str::<HashMap<String, MaxConcurrentRuns>>("value = 0").unwrap_err();
        assert_eq!(error.to_string(), expected_error);

        let error = toml_spanner::from_str::<HashMap<String, MaxConcurrentRuns>>("value = -10")
            .unwrap_err();
        assert_eq!(error.to_string(), expected_error);
    }

    #[test]
    fn color_mode_parsing_and_display() -> Result<()> {
        assert_eq!(<ColorMode as FromStr>::from_str("auto")?, ColorMode::Auto);
        assert_eq!(
            <ColorMode as FromStr>::from_str("always")?,
            ColorMode::Always
        );
        assert_eq!(<ColorMode as FromStr>::from_str("never")?, ColorMode::Never);
        assert_eq!(ColorMode::Always.to_string(), "always");
        assert_eq!(ColorMode::Never.to_string(), "never");

        let Err(error) = <ColorMode as FromStr>::from_str("sometimes") else {
            panic!("invalid color mode should error");
        };
        assert_eq!(error.to_string(), "invalid color mode `sometimes`");

        Ok(())
    }

    #[test]
    fn fallback_version_conversions_and_toml() -> Result<()> {
        let version = SupportedVersion::V1(wdl::ast::version::V1::Zero);

        assert_eq!(
            FallbackVersion::from(version),
            FallbackVersion::Version(version)
        );
        assert_eq!(
            FallbackVersion::from(Some(version)),
            FallbackVersion::Version(version)
        );
        assert_eq!(FallbackVersion::from(None), FallbackVersion::None);

        let converted: Option<SupportedVersion> = FallbackVersion::Version(version).into();
        assert_eq!(converted, Some(version));
        let converted: Option<SupportedVersion> = FallbackVersion::None.into();
        assert_eq!(converted, None);

        let map: HashMap<String, FallbackVersion> = toml_spanner::from_str("value = 'none'")?;
        assert_eq!(map["value"], FallbackVersion::None);
        let map: HashMap<String, FallbackVersion> = toml_spanner::from_str("value = '1.0'")?;
        assert_eq!(map["value"], FallbackVersion::Version(version));
        assert_eq!(FallbackVersion::Version(version).to_string(), "1.0");
        assert_eq!(FallbackVersion::None.to_string(), "none");

        let Err(error) =
            toml_spanner::from_str::<HashMap<String, FallbackVersion>>("value = 'development'")
        else {
            panic!("invalid fallback version should error");
        };
        assert_eq!(
            error.to_string(),
            "expected a supported WDL version or `none` at `value`"
        );

        Ok(())
    }

    #[test]
    fn max_concurrent_runs_conversions() {
        assert_eq!(MaxConcurrentRuns::from(3), MaxConcurrentRuns::Limited(3));
        assert_eq!(
            MaxConcurrentRuns::from(Some(4)),
            MaxConcurrentRuns::Limited(4)
        );
        assert_eq!(MaxConcurrentRuns::from(None), MaxConcurrentRuns::Unlimited);

        let converted: Option<usize> = MaxConcurrentRuns::Limited(5).into();
        assert_eq!(converted, Some(5));
        let converted: Option<usize> = MaxConcurrentRuns::Unlimited.into();
        assert_eq!(converted, None);
    }

    #[test]
    fn database_url_uses_output_dir_for_default() {
        let config = DatabaseConfig::default();
        assert_eq!(
            PathBuf::from(config.resolve_url(Path::new("custom-output"))),
            PathBuf::from("custom-output").join("sprocket.db")
        );

        let config = DatabaseConfig {
            url: "sqlite://custom.db".to_string(),
        };
        assert_eq!(
            config.resolve_url(Path::new("ignored")),
            "sqlite://custom.db"
        );
    }

    #[test]
    fn server_validate_normalizes_allowed_locations() -> Result<()> {
        let tempdir = tempfile::TempDir::new()?;
        let allowed = tempdir.path().join("allowed");
        std::fs::create_dir(&allowed)?;
        let file_url = Url::from_directory_path(&allowed)
            .map_err(|_| anyhow!("failed to convert temp directory to URL"))?;

        let mut config = ServerConfig {
            allowed_file_paths: vec![allowed.clone(), allowed.clone()],
            allowed_urls: vec![
                "https://example.com/workflows/".parse().unwrap(),
                file_url.clone(),
                "https://example.com/workflows/".parse().unwrap(),
            ],
            ..Default::default()
        };

        config.validate()?;

        let canonical = allowed.canonicalize()?;
        let file_url_path = file_url
            .to_file_path()
            .map_err(|_| anyhow!("failed to convert file URL to path"))?;
        let mut expected_file_paths = vec![canonical.clone(), file_url_path];
        expected_file_paths.sort();
        expected_file_paths.dedup();
        assert_eq!(config.allowed_file_paths, expected_file_paths);
        let mut expected_urls = vec!["https://example.com/workflows/".parse().unwrap()];
        expected_urls.sort();
        expected_urls.dedup();
        assert_eq!(config.allowed_urls, expected_urls);

        Ok(())
    }

    #[test]
    fn flagged_comment_rejects_empty_keywords() {
        for keyword in ["", "  "] {
            let mut config = Config::default();
            config.check.rules.flagged_comment.keywords = vec![String::from(keyword)];
            let error = config.validate().unwrap_err().to_string();
            assert_eq!(
                error,
                "`check.rules.FlaggedComment.keywords` cannot contain empty keywords"
            );
        }

        let mut config = Config::default();
        config.check.rules.flagged_comment.keywords = vec![String::from("FIXME")];
        config.validate().unwrap();
    }

    #[test]
    fn server_validate_reports_bad_locations() {
        let mut config = ServerConfig {
            allowed_urls: vec!["data:text/plain,HelloWorld".parse().unwrap()],
            ..Default::default()
        };
        let Err(error) = config.validate() else {
            panic!("invalid allowed URL should error");
        };
        assert_eq!(
            error.to_string(),
            "invalid URL in `allowed_urls`: `data:text/plain,HelloWorld`"
        );

        let mut config = ServerConfig {
            allowed_file_paths: vec![PathBuf::from("does-not-exist")],
            ..Default::default()
        };
        let Err(error) = config.validate() else {
            panic!("invalid allowed file path should error");
        };
        assert_eq!(
            error.to_string(),
            "failed to canonicalize path in `allowed_file_paths`: `does-not-exist`"
        );
    }

    #[test]
    fn zero_shutdown_timeout_is_rejected() {
        let mut config = ServerConfig {
            shutdown_timeout_minutes: Some(0),
            ..Default::default()
        };
        let Err(error) = config.validate() else {
            panic!("a zero shutdown timeout should error");
        };
        assert_eq!(
            error.to_string(),
            "`shutdown_timeout_minutes` must be at least 1"
        );
    }

    fn json_schema_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("jsonschemas")
            .join("sprocket.toml.json")
    }

    fn json_schema() -> String {
        std::fs::read_to_string(json_schema_path()).unwrap()
    }

    #[test]
    fn public_schema_up_to_date() {
        let current_schema = schema_for!(Config);
        let current_schema_pretty = serde_json::to_string_pretty(&current_schema).unwrap();

        pretty_assertions::assert_eq!(
            current_schema_pretty,
            json_schema().trim(),
            "The sprocket.toml schema at `{}` is out of date! Update it with the output of \
             `sprocket config schema`.",
            json_schema_path().display()
        );
    }

    #[test]
    fn schema_matches_config() {
        let config_str = toml_spanner::to_string(&Config::default()).unwrap();

        let schema = serde_json::from_str::<serde_json::Value>(&json_schema()).unwrap();
        let toml_data = toml::from_str::<serde_json::Value>(&config_str).unwrap();

        let mut failed = false;
        let validator = jsonschema::draft202012::new(&schema).unwrap();
        for error in validator.iter_errors(&toml_data) {
            failed = true;
            eprintln!("{error}");
        }
        assert!(
            !failed,
            "the generated schema does not match the current `sprocket.toml`!"
        );
    }

    #[test]
    fn module_init_config_parses() {
        let config = toml_spanner::from_str::<Config>(
            "[module.init]\nauthor = \"Jane Doe\"\nemail = \"jane@example.com\"\nlicense = \
             \"MIT\"\n",
        )
        .unwrap();

        assert_eq!(config.module.init.author.as_deref(), Some("Jane Doe"));
        assert_eq!(
            config.module.init.email.as_deref(),
            Some("jane@example.com")
        );
        assert_eq!(config.module.init.license.as_deref(), Some("MIT"));
    }

    #[test]
    fn module_init_config_rejects_blank_fields() {
        for (field, value) in [("author", "   "), ("email", "\t"), ("license", "\n")] {
            let source = format!("[module.init]\n{field} = {value:?}\n");
            let mut config = toml_spanner::from_str::<Config>(&source).unwrap();
            let error = config.validate().unwrap_err();

            assert_eq!(
                error.to_string(),
                format!("`module.init.{field}` cannot be empty")
            );
        }
    }

    #[test]
    fn doc_slack_url_is_optional_and_validated() {
        let mut config = DocConfig::default();
        assert_eq!(config.slack_url(), None);

        config.slack_url = "https://example.slack.com".to_string();
        assert_eq!(
            config.slack_url().as_ref().map(Url::as_str),
            Some("https://example.slack.com/")
        );
        assert!(config.validate().is_ok());

        config.slack_url = "not a url".to_string();
        // SAFETY: the configured value is deliberately invalid.
        let error = config.validate().unwrap_err().to_string();
        assert!(
            error.contains("configured slack url"),
            "unexpected validation error: {error}"
        );
    }

    #[test]
    fn doc_config_accessors_and_validation() -> Result<()> {
        let default = DocConfig::default();
        assert_eq!(default.index_page(), None);
        assert_eq!(default.logo(), None);
        assert_eq!(default.alt_light_logo(), None);
        assert_eq!(default.homepage_url(), None);
        assert_eq!(default.github_url(), None);
        default.validate()?;

        let config = DocConfig {
            index_page: "index.md".to_string(),
            logo: "logo.svg".to_string(),
            alt_light_logo: "light.svg".to_string(),
            homepage_url: "https://sprocket.bio/".to_string(),
            github_url: "https://github.com/stjude-rust-labs/sprocket".to_string(),
            ..Default::default()
        };

        assert_eq!(config.index_page(), Some(PathBuf::from("index.md")));
        assert_eq!(config.logo(), Some(PathBuf::from("logo.svg")));
        assert_eq!(config.alt_light_logo(), Some(PathBuf::from("light.svg")));
        assert_eq!(
            config.homepage_url(),
            Some(Url::parse("https://sprocket.bio/")?)
        );
        assert_eq!(
            config.github_url(),
            Some(Url::parse("https://github.com/stjude-rust-labs/sprocket")?)
        );
        config.validate()?;

        let config = DocConfig {
            homepage_url: "not a url".to_string(),
            ..Default::default()
        };
        let Err(error) = config.validate() else {
            panic!("invalid homepage URL should error");
        };
        assert_eq!(
            error.to_string(),
            "error while parsing configured homepage URL: relative URL without a base"
        );

        let config = DocConfig {
            github_url: "not a url".to_string(),
            ..Default::default()
        };
        let Err(error) = config.validate() else {
            panic!("invalid GitHub URL should error");
        };
        assert_eq!(
            error.to_string(),
            "error while parsing configured GitHub URL: relative URL without a base"
        );

        Ok(())
    }

    #[test]
    fn doc_extra_html_accessors() {
        let default = DocExtraHtmlConfig::default();
        assert_eq!(default.head(), None);
        assert_eq!(default.body_open(), None);
        assert_eq!(default.body_close(), None);

        let config = DocExtraHtmlConfig {
            head: "head.html".to_string(),
            body_open: "open.html".to_string(),
            body_close: "close.html".to_string(),
        };
        assert_eq!(config.head(), Some(PathBuf::from("head.html")));
        assert_eq!(config.body_open(), Some(PathBuf::from("open.html")));
        assert_eq!(config.body_close(), Some(PathBuf::from("close.html")));
    }

    #[test]
    fn config_read_write_new_and_validate() -> Result<()> {
        let tempdir = tempfile::TempDir::new()?;
        let config_path = tempdir.path().join("sprocket.toml");

        let config = Config {
            server: ServerConfig {
                host: "0.0.0.0".to_string(),
                port: 9090,
                ..Default::default()
            },
            ..Default::default()
        };
        let config_str = config.to_toml_string()?;
        std::fs::write(&config_path, &config_str)?;

        let BuiltConfig {
            config: from_builder,
            ..
        } = Config::new([config_path.as_path()], true)?;
        assert_eq!(from_builder.server.host, "0.0.0.0");
        assert_eq!(from_builder.server.port, 9090);

        let mut config = Config::default();
        config.validate()?;

        let mut config = Config::default();
        config.run.events_capacity = 0;
        let Err(error) = config.validate() else {
            panic!("zero events capacity should error");
        };
        assert_eq!(error.to_string(), "`events_capacity` must be at least 1");

        Ok(())
    }

    #[test]
    fn rule_tables_merge_across_files() -> Result<()> {
        let tempdir = tempfile::TempDir::new()?;
        let first = tempdir.path().join("first.toml");
        let second = tempdir.path().join("second.toml");
        std::fs::write(
            &first,
            r#"
[check.rules.NamingConvention]
allowed_names = ["Foo"]

[check.rules.UnusedInput]
severity = "off"
"#,
        )?;
        std::fs::write(
            &second,
            "[check.rules.NamingConvention]\nseverity = \"note\"\n",
        )?;

        let BuiltConfig { config, warnings } = Config::new([&*first, &*second], true)?;
        assert!(warnings.is_empty());

        let rules = &config.check.rules;
        assert_eq!(
            rules.naming_convention.severity,
            wdl::lint::RuleSeverity::Note
        );
        assert_eq!(rules.naming_convention.allowed_names, ["Foo"]);
        assert_eq!(rules.unused_input.severity, wdl::lint::RuleSeverity::Off);
        assert_eq!(rules.diagnostics_config().unused_input, None);

        // Rules that aren't configured keep their defaults.
        let defaults = wdl::lint::Config::default();
        assert_eq!(rules.declaration_name, defaults.declaration_name);
        assert_eq!(rules.unused_import, defaults.unused_import);

        Ok(())
    }

    #[test]
    fn unknown_rules_and_parameters_warn() -> Result<()> {
        let tempdir = tempfile::TempDir::new()?;
        let path = tempdir.path().join("sprocket.toml");
        std::fs::write(
            &path,
            r#"
[check.rules.NotARule]
severity = "note"

[check.rules.NamingConvention]
not_a_param = true
allowed_names = ["Foo"]
"#,
        )?;

        let BuiltConfig { warnings, .. } = Config::new([&*path], true)?;
        assert_eq!(warnings.len(), 2, "{warnings:?}");

        Ok(())
    }

    #[test]
    fn naming_convention_styles() -> Result<()> {
        use wdl::lint::rules::CaseStyle;

        let tempdir = tempfile::TempDir::new()?;
        let path = tempdir.path().join("sprocket.toml");
        std::fs::write(
            &path,
            r#"
[check.rules.NamingConvention]
task = "pascal_case"
workflow = "camel_case"
variable = "screaming_snake_case"
type = "snake_case"
"#,
        )?;

        let BuiltConfig { config, warnings } = Config::new([&*path], true)?;
        assert!(warnings.is_empty(), "{warnings:?}");

        let naming = &config.check.rules.naming_convention;
        assert_eq!(naming.task, CaseStyle::PascalCase);
        assert_eq!(naming.workflow, CaseStyle::CamelCase);
        assert_eq!(naming.variable, CaseStyle::ScreamingSnakeCase);
        assert_eq!(naming.r#type, CaseStyle::SnakeCase);
        assert_eq!(naming.struct_member, CaseStyle::SnakeCase);

        Ok(())
    }

    #[test]
    fn naming_convention_rejects_unknown_styles() -> Result<()> {
        let tempdir = tempfile::TempDir::new()?;
        let path = tempdir.path().join("sprocket.toml");
        for style in ["PascalCase", "kebab-case"] {
            std::fs::write(
                &path,
                format!("[check.rules.NamingConvention]\ntask = \"{style}\"\n"),
            )?;

            assert!(Config::new([&*path], true).is_err(), "{style}");
        }

        Ok(())
    }

    #[test]
    fn error_severity_is_rejected() -> Result<()> {
        let tempdir = tempfile::TempDir::new()?;
        let path = tempdir.path().join("sprocket.toml");
        std::fs::write(
            &path,
            "[check.rules.NamingConvention]\nseverity = \"error\"\n",
        )?;

        assert!(Config::new([&*path], true).is_err());

        Ok(())
    }

    #[test]
    fn unknown_fields_are_ignored() -> Result<()> {
        // Every table in the config should ignore unknown keys

        fn populate_table<'a>(
            table: &mut Table<'a>,
            arena: &'a Arena,
            skip: bool,
            count: &mut usize,
        ) {
            if !skip {
                table.insert(Key::new("unknown_key"), Item::string("foo_bar"), arena);
                *count += 1;
            }

            for entry in table.entries_mut() {
                // Special case since values in
                // `backends` are tagged
                if entry.0.name == "backends" {
                    for variant in ["local", "docker", "tes", "lsf_apptainer", "slurm_apptainer"] {
                        // Update the list above when extending this
                        match BackendConfig::default() {
                            BackendConfig::Local { .. }
                            | BackendConfig::Docker { .. }
                            | BackendConfig::Tes { .. }
                            | BackendConfig::LsfApptainer { .. }
                            | BackendConfig::SlurmApptainer { .. } => {}
                        }
                        let ValueMut::Table(table) = entry.1.value_mut() else {
                            panic!("should be a table");
                        };
                        let mut backend_config = Table::new();
                        backend_config.insert(Key::new("type"), Item::string(variant), arena);

                        if variant == "tes" {
                            // Write the required fields for the TES backend
                            // configuration
                            backend_config.insert(
                                Key::new("service"),
                                Item::string("https://example.com"),
                                arena,
                            );
                            backend_config.insert(
                                Key::new("inputs"),
                                Item::string("https://example.com/inputs/"),
                                arena,
                            );
                            backend_config.insert(
                                Key::new("outputs"),
                                Item::string("https://example.com/outputs/"),
                                arena,
                            );
                        }

                        populate_table(&mut backend_config, arena, false, count);

                        table.insert(Key::new(variant), backend_config.into_item(), arena);
                    }
                    continue;
                } else if entry.0.name == "engines" {
                    let ValueMut::Table(table) = entry.1.value_mut() else {
                        panic!("should be a table");
                    };
                    let mut engine_config = Table::new();
                    populate_table(&mut engine_config, arena, false, count);
                    table.insert(Key::new("my-engine"), engine_config.into_item(), arena);
                    continue;
                }

                let ValueMut::Table(table) = entry.1.value_mut() else {
                    continue;
                };

                populate_table(table, arena, false, count);
            }
        }

        let tempdir = tempfile::TempDir::new()?;
        let config_path = tempdir.path().join("sprocket.toml");

        let expected_config = Config::default();

        let arena = Arena::new();
        let mut toml_item = expected_config.to_toml(&arena)?;
        let ValueMut::Table(table) = toml_item.value_mut() else {
            panic!("should be a table");
        };

        let mut unknown_entry_count = 0;
        populate_table(table, &arena, true, &mut unknown_entry_count);

        let new_config_str = toml_spanner::to_string(&toml_item)?;
        std::fs::write(&config_path, &new_config_str)?;

        let BuiltConfig { warnings, .. } = Config::new([&*config_path], true)?;
        assert_eq!(warnings.len(), unknown_entry_count);

        Ok(())
    }
}
