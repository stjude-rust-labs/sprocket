//! Implementation of the LSP server.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt::Formatter;
use std::mem;
use std::ops::ControlFlow;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::path::Prefix;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::OnceLock;

use async_lsp::ClientSocket;
use async_lsp::ErrorCode;
use async_lsp::LanguageClient;
use async_lsp::LanguageServer;
use async_lsp::ResponseError;
use async_lsp::client_monitor::ClientProcessMonitorLayer;
use async_lsp::concurrency::ConcurrencyLayer;
use async_lsp::lsp_types::notification::Progress;
use async_lsp::lsp_types::request::GotoTypeDefinitionParams;
use async_lsp::lsp_types::request::GotoTypeDefinitionResponse;
use async_lsp::lsp_types::request::WorkDoneProgressCreate;
use async_lsp::lsp_types::request::WorkspaceConfiguration;
use async_lsp::lsp_types::*;
use async_lsp::panic::CatchUnwindLayer;
use async_lsp::router::Router;
use async_lsp::server::LifecycleLayer;
use async_lsp::tracing::TracingLayer;
use futures::future::BoxFuture;
use indexmap::IndexSet;
use serde::Deserialize;
use serde::Deserializer;
use serde_json::Value;
use serde_json::to_value;
use struct_patch::Patch;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot::Sender;
use tower::ServiceBuilder;
use tracing::debug;
use tracing::debug_span;
use tracing::error;
use tracing::info;
use tracing::trace;
use tracing::warn;
use tracing_subscriber::EnvFilter;
use url::Url;
use uuid::Uuid;
use wdl_analysis::Analyzer;
use wdl_analysis::Config as AnalysisConfig;
use wdl_analysis::DocumentRename;
use wdl_analysis::FeatureFlags;
use wdl_analysis::FormatConfig;
use wdl_analysis::IncrementalChange;
use wdl_analysis::SourceEdit;
use wdl_analysis::SourcePosition;
use wdl_analysis::SourcePositionEncoding;
use wdl_analysis::Validator;
use wdl_analysis::handlers::WDL_SEMANTIC_TOKEN_MODIFIERS;
use wdl_analysis::handlers::WDL_SEMANTIC_TOKEN_TYPES;
use wdl_analysis::path_to_uri;
use wdl_lint::Linter;
use wdl_lint::Rule;
use wdl_lint::RuleSeverity;

use crate::handlers;
use crate::proto;
use crate::test::SprocketTestCache;
use crate::test::possible_associated_wdl_paths;
use crate::test::to_yaml_file_path;

/// Normalizes the path of a URI.
///
/// If the path contains percent encoded sequences, the sequences are decoded.
///
/// Additionally, on Windows, this will normalize the drive letter to uppercase.
fn normalize_uri_path(uri: &mut Url) {
    if uri.scheme() != "file" {
        return;
    }

    // Call `to_file_path` which will automatically decode any encoded sequences
    if let Ok(path) = uri.to_file_path() {
        // On windows we need to normalize any drive letter prefixes to
        // uppercase
        let path = if cfg!(windows) {
            let mut comps = path.components();
            match comps.next() {
                Some(Component::Prefix(prefix)) => match prefix.kind() {
                    Prefix::Disk(d) => {
                        let mut path = PathBuf::new();
                        path.push(format!("{}:", d.to_ascii_uppercase() as char));
                        path.extend(comps);
                        path
                    }
                    Prefix::VerbatimDisk(d) => {
                        let mut path = PathBuf::new();
                        path.push(format!(r"\\?\{}:", d.to_ascii_uppercase() as char));
                        path.extend(comps);
                        path
                    }
                    _ => path,
                },
                _ => path,
            }
        } else {
            path
        };

        if let Ok(u) = Url::from_file_path(path) {
            *uri = u;
        }
    }
}

/// LSP features supported by the client.
#[derive(Clone, Copy, Debug, Default)]
struct ClientSupport {
    /// Whether or not the client supports dynamic registration of watched
    /// files.
    pub watched_files: bool,
    /// Whether or not the client supports pull diagnostics (workspace and text
    /// document).
    pub pull_diagnostics: bool,
    /// Whether or not the client supports registering work done progress
    /// tokens.
    pub work_done_progress: bool,
    /// Whether or not the client supports configuration change notifications.
    pub did_change_configuration: bool,
    /// Whether or not the client supports `textDocument/prepareRename`
    /// requests.
    pub prepare_rename: bool,
    /// Whether or not the client supports versioned document changes in
    /// workspace edits.
    pub document_changes: bool,
}

impl ClientSupport {
    /// Creates a new client features from the given client capabilities.
    pub fn new(capabilities: &ClientCapabilities) -> Self {
        Self {
            watched_files: capabilities
                .workspace
                .as_ref()
                .map(|c| {
                    c.did_change_watched_files
                        .as_ref()
                        .map(|c| c.dynamic_registration == Some(true))
                        .unwrap_or(false)
                })
                .unwrap_or(false),
            pull_diagnostics: capabilities
                .text_document
                .as_ref()
                .map(|c| c.diagnostic.is_some())
                .unwrap_or(false),
            work_done_progress: capabilities
                .window
                .as_ref()
                .map(|c| c.work_done_progress == Some(true))
                .unwrap_or(false),
            did_change_configuration: capabilities
                .workspace
                .as_ref()
                .map(|c| {
                    c.did_change_configuration
                        .as_ref()
                        .map(|c| c.dynamic_registration == Some(true))
                        .unwrap_or(false)
                })
                .unwrap_or(false),
            prepare_rename: capabilities
                .text_document
                .as_ref()
                .and_then(|c| c.rename.as_ref())
                .and_then(|c| c.prepare_support)
                .unwrap_or(false),
            document_changes: capabilities
                .workspace
                .as_ref()
                .and_then(|c| c.workspace_edit.as_ref())
                .and_then(|c| c.document_changes)
                .unwrap_or(false),
        }
    }
}

/// Represents a progress token for displaying work progress in the client.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProgressToken(Option<String>);

impl ProgressToken {
    /// Constructs a new progress token.
    ///
    /// If progress tokens aren't supported by the client, this will return a
    /// no-op token.
    pub async fn new(client: &ClientSocket, client_supported: bool) -> Self {
        if !client_supported {
            return Self(None);
        }

        let token = Uuid::new_v4().to_string();
        if client
            .request::<WorkDoneProgressCreate>(WorkDoneProgressCreateParams {
                token: NumberOrString::String(token.clone()),
            })
            .await
            .is_err()
        {
            return Self(None);
        }

        Self(Some(token))
    }

    /// Starts the work progress.
    pub fn start(
        &self,
        client: &ClientSocket,
        title: impl Into<String>,
        message: impl Into<String>,
    ) -> async_lsp::Result<()> {
        let Some(token) = &self.0 else {
            return Ok(());
        };

        client.notify::<Progress>(ProgressParams {
            token: NumberOrString::String(token.clone()),
            value: ProgressParamsValue::WorkDone(WorkDoneProgress::Begin(WorkDoneProgressBegin {
                title: title.into(),
                cancellable: None,
                message: Some(message.into()),
                percentage: Some(0),
            })),
        })
    }

    /// Updates the work progress.
    pub fn update(
        &self,
        client: &ClientSocket,
        message: impl Into<String>,
        percentage: u32,
    ) -> async_lsp::Result<()> {
        let Some(token) = &self.0 else {
            return Ok(());
        };

        client.notify::<Progress>(ProgressParams {
            token: NumberOrString::String(token.clone()),
            value: ProgressParamsValue::WorkDone(WorkDoneProgress::Report(
                WorkDoneProgressReport {
                    cancellable: None,
                    message: Some(message.into()),
                    percentage: Some(percentage),
                },
            )),
        })
    }

    /// Completes the work progress.
    pub fn complete(
        self,
        client: &ClientSocket,
        message: impl Into<String>,
    ) -> async_lsp::Result<()> {
        let Some(token) = self.0 else {
            return Ok(());
        };

        client.notify::<Progress>(ProgressParams {
            token: NumberOrString::String(token),
            value: ProgressParamsValue::WorkDone(WorkDoneProgress::End(WorkDoneProgressEnd {
                message: Some(message.into()),
            })),
        })
    }
}

// NOTE: Renamed camelCase to make it play nicely with the vscode extension.
/// Represents options for running the LSP server.
#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// The name of the server.
    ///
    /// Defaults to `wdl-lsp` crate name.
    pub name: String,

    /// The version of the server.
    ///
    /// Defaults to the version of the `wdl-lsp` crate.
    pub version: String,

    /// Feature flags for enabling experimental features.
    pub feature_flags: FeatureFlags,

    /// Context for resolving symbolic module imports.
    pub resolution_context: wdl_analysis::ResolutionContext,

    /// Analysis or lint rule IDs to disable.
    pub disable: Vec<String>,

    /// Basename for any ignorefiles which should be respected.
    pub ignore_filename: Option<String>,

    /// The diagnostic baseline for suppressing known diagnostics.
    pub baseline: Option<wdl_lint::Baseline>,

    /// The formatting configuration to use.
    pub format: FormatConfig,
}

impl ServerOptions {
    /// Get info about the server.
    fn info(&self) -> ServerInfo {
        ServerInfo {
            name: self.name.clone(),
            version: Some(self.version.clone()),
        }
    }
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            name: String::from(env!("CARGO_CRATE_NAME")),
            version: String::from(env!("CARGO_PKG_VERSION")),
            disable: Vec::new(),
            ignore_filename: None,
            feature_flags: Default::default(),
            resolution_context: Default::default(),
            baseline: None,
            format: FormatConfig::default(),
        }
    }
}

/// User-controlled options for the server.
#[derive(Debug, Clone, Patch)]
#[patch(attribute(derive(Debug, Default, Deserialize)))]
#[patch(attribute(serde(rename_all = "camelCase")))]
#[patch(attribute(allow(missing_docs)))]
pub struct UserOptions {
    /// The verbosity level of the server.
    pub log_level: LevelFilter,

    /// The options for linting.
    #[patch(nesting)]
    pub lint: LintOptions,
}

impl Default for UserOptions {
    fn default() -> Self {
        Self {
            log_level: LevelFilter(tracing::metadata::LevelFilter::ERROR),
            lint: Default::default(),
        }
    }
}

/// Options for the external linter.
#[derive(Debug, Default, Clone, PartialEq, Patch)]
#[patch(attribute(derive(Debug, Default, Deserialize)))]
#[patch(attribute(allow(missing_docs)))]
pub struct LintOptions {
    /// Whether or not linting is enabled.
    pub enabled: bool,
    /// The rule configuration.
    ///
    /// This applies to analysis rules even when linting is disabled.
    #[patch(skip)]
    pub config: Arc<wdl_lint::Config>,
}

/// Wrapper for [`tracing::metadata::LevelFilter`] to support deserialization.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct LevelFilter(
    #[serde(deserialize_with = "deserialize_level_filter")] pub tracing::metadata::LevelFilter,
);

impl From<tracing::metadata::LevelFilter> for LevelFilter {
    fn from(level: tracing::metadata::LevelFilter) -> Self {
        Self(level)
    }
}

/// Deserializer for [`tracing::metadata::LevelFilter`].
fn deserialize_level_filter<'de, D>(
    deserializer: D,
) -> Result<tracing::metadata::LevelFilter, D::Error>
where
    D: Deserializer<'de>,
{
    struct LevelFilterVisitor;

    impl<'de> serde::de::Visitor<'de> for LevelFilterVisitor {
        type Value = tracing::metadata::LevelFilter;

        fn expecting(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "a level filter string")
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            tracing::metadata::LevelFilter::from_str(v).map_err(serde::de::Error::custom)
        }
    }

    deserializer.deserialize_str(LevelFilterVisitor)
}

/// Reload handle for dynamic level filter setting.
pub type FilterReloadHandle<S> = tracing_subscriber::reload::Handle<EnvFilter, S>;

/// Mutable server state.
#[derive(Debug)]
pub(crate) struct ServerState<S> {
    /// The current set of workspace folders.
    folders: Vec<WorkspaceFolder>,
    /// Mutable configuration fields.
    pub(crate) config: ServerConfig,
    /// Level filter reload handle.
    log_handle: Option<FilterReloadHandle<S>>,
    /// Known `sprocket test` YAML files.
    pub(crate) test_yamls: SprocketTestCache,
    /// Manually opened WDL documents.
    ///
    /// See [`Server::did_open()`]
    pub(crate) open_wdls: HashSet<Url>,
}

impl<S> ServerState<S> {
    /// Patch the config with the new values from the client.
    async fn apply_config_patch(&mut self, options: &ServerOptions, patch: UserOptionsPatch) {
        if let Some(log_level) = patch.log_level
            && let Some(reload_handle) = self.log_handle.as_ref()
            && let Err(e) = reload_handle.modify(|filter| {
                *filter = filter.clone().add_directive(log_level.0.into());
            })
        {
            error!("failed to set log level: {e:?}");
        }

        self.config.options.apply(patch);

        if let Err(e) = self
            .config
            .analyzer
            .swap_validator(validator(options, &self.config.options.lint))
            .await
        {
            error!("failed to update analyzer validator: {e}");
        }
    }
}

/// Represents an LSP server for analyzing WDL documents.
#[derive(Debug)]
pub struct Server<S> {
    /// The LSP client connected to the server.
    client: ClientSocket,
    /// The features supported by the LSP client.
    client_support: Arc<OnceLock<ClientSupport>>,
    /// Static server options.
    options: Arc<ServerOptions>,
    /// Mutable server state.
    state: Arc<tokio::sync::RwLock<ServerState<S>>>,
    /// Sender for client [`Message`]s.
    message_tx: Option<tokio::sync::mpsc::UnboundedSender<Message>>,
    /// Task handle for the message loop.
    _message_loop_handle: Option<tokio::task::JoinHandle<()>>,
}

/// The server config and dependent fields.
#[derive(Debug)]
pub(crate) struct ServerConfig {
    /// User-controlled options for the server.
    options: UserOptions,
    /// The analyzer used to analyze documents.
    pub(crate) analyzer: Analyzer<ProgressToken>,
}

/// Gets the rule configuration with the server's excepted rules turned off.
fn rules_config(options: &ServerOptions, lint_options: &LintOptions) -> wdl_lint::Config {
    let mut config = (*lint_options.config).clone();
    for disable in &options.disable {
        config.set_severity(disable, RuleSeverity::Off);
    }
    config
}

/// Create an [`Analyzer`] validator for the current LSP configuration.
fn validator(
    options: &ServerOptions,
    lint_options: &LintOptions,
) -> impl Fn() -> Validator + Send + Sync + 'static {
    let linting_enabled = lint_options.enabled;
    let rules_config = rules_config(options, lint_options);

    move || {
        let mut validator = Validator::default();
        if linting_enabled {
            validator.add_visitor(Linter::new(
                wdl_lint::rules(&rules_config)
                    .into_iter()
                    .map(|r| r as Box<dyn Rule>),
            ));
        }

        // Even if linting isn't enabled, we need to make the validator aware of
        // `wdl-lint` rules for `KnownRules`.
        validator.extend_rules(wdl_lint::RULE_MAP.clone());
        validator
    }
}

impl ServerOptions {
    /// Create an [`Analyzer`] based on this config.
    fn analyzer(
        &self,
        client: ClientSocket,
        lint_options: &LintOptions,
    ) -> Analyzer<ProgressToken> {
        let ignore_name = self.ignore_filename.clone();
        let analyzer_client = client.clone();

        let mut all_rules: Vec<_> = wdl_analysis::ALL_RULE_IDS
            .iter()
            .chain(wdl_lint::ALL_RULE_IDS.iter())
            .map(ToString::to_string)
            .collect();
        all_rules.sort_unstable();
        all_rules.dedup();

        // TODO ACF 2025-07-07: add configurability around the fallback
        // behavior; see https://github.com/stjude-rust-labs/wdl/issues/517
        let analyzer_config = AnalysisConfig::default()
            .with_fallback_version(Some(Default::default()))
            .with_diagnostics_config(rules_config(self, lint_options).diagnostics_config())
            .with_ignore_filename(ignore_name)
            .with_all_rules(all_rules)
            .with_feature_flags(self.feature_flags)
            .with_format_config(self.format);

        Analyzer::<ProgressToken>::new_with_validator_and_resolution(
            analyzer_config,
            self.resolution_context.clone(),
            move |token, kind, current, total| {
                let client = analyzer_client.clone();
                async move {
                    let message = format!(
                        "{kind} {current}/{total} file{s}",
                        s = if total > 1 { "s" } else { "" }
                    );
                    let percentage = ((current * 100) as f64 / total as f64) as u32;
                    let _ = token.update(&client, message, percentage);
                }
            },
            validator(self, lint_options),
        )
    }
}

/// LSP notifications sent from the client.
#[derive(Debug)]
#[allow(clippy::enum_variant_names)]
enum Notification {
    /// A document was opened.
    DidOpen(DidOpenTextDocumentParams),
    /// A document changed.
    DidChange(DidChangeTextDocumentParams),
    /// A document was closed.
    DidClose(DidCloseTextDocumentParams),
    /// The workspace folders changed.
    DidChangeWorkspaceFolders(DidChangeWorkspaceFoldersParams),
    /// Documents were created.
    DidCreate(CreateFilesParams),
    /// Documents were renamed.
    DidRenameFiles(RenameFilesParams),
    /// Documents were deleted.
    DidDelete(DeleteFilesParams),
    /// The [`UserOptions`] changed.
    DidChangeConfiguration(DidChangeConfigurationParams),
    /// A watched file/folder was changed.
    DidChangeWatchedFiles(DidChangeWatchedFilesParams),
}

/// LSP requests sent from the client.
#[derive(Debug)]
#[allow(clippy::enum_variant_names, clippy::missing_docs_in_private_items)]
enum Request {
    /// `textDocument/codeAction`
    CodeAction {
        params: CodeActionParams,
        tx: RequestResponseSender<Option<CodeActionResponse>>,
    },
    /// `textDocument/codeLens`
    CodeLens {
        params: CodeLensParams,
        tx: RequestResponseSender<Option<Vec<CodeLens>>>,
    },
    /// `textDocument/completion`
    Completion {
        params: CompletionParams,
        tx: RequestResponseSender<Option<CompletionResponse>>,
    },
    /// `textDocument/definition`
    Definition {
        params: GotoDefinitionParams,
        tx: RequestResponseSender<Option<GotoDefinitionResponse>>,
    },
    /// `textDocument/diagnostic`
    DocumentDiagnostic {
        params: DocumentDiagnosticParams,
        tx: RequestResponseSender<DocumentDiagnosticReportResult>,
    },
    /// `textDocument/documentLink`
    DocumentLink {
        params: DocumentLinkParams,
        tx: RequestResponseSender<Option<Vec<DocumentLink>>>,
    },
    /// `textDocument/symbol`
    DocumentSymbol {
        params: DocumentSymbolParams,
        tx: RequestResponseSender<Option<DocumentSymbolResponse>>,
    },
    /// `textDocument/foldingRange`
    FoldingRange {
        params: FoldingRangeParams,
        tx: RequestResponseSender<Option<Vec<FoldingRange>>>,
    },
    /// `textDocument/formatting`
    Formatting {
        params: DocumentFormattingParams,
        tx: RequestResponseSender<Option<Vec<TextEdit>>>,
    },
    /// `textDocument/hover`
    Hover {
        params: HoverParams,
        tx: RequestResponseSender<Option<Hover>>,
    },
    /// `callHierarchy/incomingCalls`
    IncomingCalls {
        params: CallHierarchyIncomingCallsParams,
        tx: RequestResponseSender<Option<Vec<CallHierarchyIncomingCall>>>,
    },
    /// `textDocument/inlayHint`
    InlayHint {
        params: InlayHintParams,
        tx: RequestResponseSender<Option<Vec<InlayHint>>>,
    },
    /// `textDocument/typeDefinition`
    TypeDefinition {
        params: GotoTypeDefinitionParams,
        tx: RequestResponseSender<Option<GotoTypeDefinitionResponse>>,
    },
    /// `callHierarchy/outgoingCalls`
    OutgoingCalls {
        params: CallHierarchyOutgoingCallsParams,
        tx: RequestResponseSender<Option<Vec<CallHierarchyOutgoingCall>>>,
    },
    /// `textDocument/prepareCallHierarchy`
    PrepareCallHierarchy {
        params: CallHierarchyPrepareParams,
        tx: RequestResponseSender<Option<Vec<CallHierarchyItem>>>,
    },
    /// `textDocument/references`
    References {
        params: ReferenceParams,
        tx: RequestResponseSender<Option<Vec<Location>>>,
    },
    /// `textDocument/rename`
    Rename {
        params: RenameParams,
        tx: RequestResponseSender<Option<WorkspaceEdit>>,
    },
    /// `textDocument/prepareRename`
    PrepareRename {
        params: TextDocumentPositionParams,
        tx: RequestResponseSender<Option<PrepareRenameResponse>>,
    },
    /// `textDocument/semanticTokens/full`
    SemanticTokensFull {
        params: SemanticTokensParams,
        tx: RequestResponseSender<Option<SemanticTokensResult>>,
    },
    /// `workspace/willRenameFiles`
    WillRenameFiles {
        params: RenameFilesParams,
        tx: RequestResponseSender<Option<WorkspaceEdit>>,
    },
    /// `textDocument/signatureHelp`
    SignatureHelp {
        params: SignatureHelpParams,
        tx: RequestResponseSender<Option<SignatureHelp>>,
    },
    /// `workspace/symbol`
    Symbol {
        params: WorkspaceSymbolParams,
        tx: RequestResponseSender<Option<WorkspaceSymbolResponse>>,
    },
    /// `workspace/diagnostic`
    WorkspaceDiagnostic {
        params: WorkspaceDiagnosticParams,
        tx: RequestResponseSender<WorkspaceDiagnosticReportResult>,
    },
}

/// A message from the client.
enum Message {
    /// A notification.
    Notification(Notification),
    /// A request.
    Request(Request),
}

/// Server-defined commands to send to the client.
pub(crate) enum Command {
    /// Run a single test.
    TestIndividual {
        /// The source WDL file URI.
        source: Url,
        /// The entrypoint the test lives under.
        target: String,
        /// The filter to apply when running the test.
        filter: String,
    },
    /// Run all tests under an entrypoint.
    TestEntrypoint {
        /// The source WDL file URI.
        source: Url,
        /// The test entrypoint to run.
        target: String,
    },
}

impl Command {
    /// Get the title of the command, shown to the user by the client.
    fn title(&self) -> String {
        match self {
            Command::TestIndividual { filter, .. } => format!("Run test '{filter}'"),
            Command::TestEntrypoint { target, .. } => format!("Run '{target}' tests"),
        }
    }

    /// Get the command to run.
    fn command(&self) -> &'static str {
        match self {
            Command::TestEntrypoint { .. } => "sprocket.testTarget",
            Command::TestIndividual { .. } => "sprocket.testSingle",
        }
    }

    /// Get the command's arguments.
    fn args(&self) -> Vec<Value> {
        match self {
            Command::TestIndividual {
                source,
                target,
                filter,
            } => {
                vec![
                    Value::String(source.to_string()),
                    Value::String(target.clone()),
                    Value::String(filter.clone()),
                ]
            }
            Command::TestEntrypoint { source, target } => {
                vec![
                    Value::String(source.to_string()),
                    Value::String(target.clone()),
                ]
            }
        }
    }
}

impl From<Command> for async_lsp::lsp_types::Command {
    fn from(input: Command) -> Self {
        async_lsp::lsp_types::Command {
            title: input.title(),
            command: input.command().to_string(),
            arguments: Some(input.args()),
        }
    }
}

impl<S: 'static> Server<S> {
    /// Creates a new WDL language server.
    ///
    /// `log_handle` can be provided to enable dynamic log level setting.
    pub fn new(
        client: ClientSocket,
        options: ServerOptions,
        user_options: UserOptions,
        log_handle: Option<FilterReloadHandle<S>>,
    ) -> Self {
        let analyzer = options.analyzer(client.clone(), &user_options.lint);
        let (message_tx, message_rx) = tokio::sync::mpsc::unbounded_channel();

        let client_support = Arc::new(OnceLock::new());
        let options = Arc::new(options);
        let state = Arc::new(tokio::sync::RwLock::new(ServerState {
            folders: Default::default(),
            config: ServerConfig {
                options: user_options,
                analyzer,
            },
            log_handle,
            test_yamls: SprocketTestCache::default(),
            open_wdls: Default::default(),
        }));

        let state_clone = state.clone();
        let options_clone = options.clone();
        let client_clone = client.clone();
        let client_support_clone = client_support.clone();
        let message_loop_handle = tokio::task::spawn(async move {
            Self::message_loop(
                message_rx,
                state_clone,
                options_clone,
                client_clone,
                client_support_clone,
            )
            .await;
        });

        Self {
            client,
            client_support,
            options,
            state,
            message_tx: Some(message_tx),
            _message_loop_handle: Some(message_loop_handle),
        }
    }

    /// Runs the server until a request is received to shut down.
    ///
    /// See also: [`Self::new()`]
    pub async fn run(
        options: ServerOptions,
        user_options: UserOptions,
        log_handle: Option<FilterReloadHandle<S>>,
    ) -> anyhow::Result<()> {
        debug!("running LSP server: {options:#?}; user options: {user_options:#?}");

        let (server, _) = async_lsp::MainLoop::new_server(|client| {
            ServiceBuilder::new()
                .layer(
                    TracingLayer::new()
                        .notification(|notif| {
                            let span = debug_span!("notification", method = notif.method);
                            span.in_scope(|| {
                                debug!(
                                    "received notification with parameters: {:#?}",
                                    notif.params
                                );
                            });
                            span
                        })
                        .request(|request| {
                            let span = debug_span!("request", method = request.method);
                            span.in_scope(|| {
                                debug!("received request with parameters: {:#?}", request.params);
                            });
                            span
                        }),
                )
                .layer(LifecycleLayer::default())
                .layer(CatchUnwindLayer::default())
                .layer(ConcurrencyLayer::default())
                .layer(ClientProcessMonitorLayer::new(client.clone()))
                .service(Router::from_language_server(Self::new(
                    client,
                    options,
                    user_options,
                    log_handle,
                )))
        });

        // Prefer truly asynchronous piped stdin/stdout without blocking tasks.
        #[cfg(unix)]
        let (stdin, stdout) = (
            async_lsp::stdio::PipeStdin::lock_tokio()?,
            async_lsp::stdio::PipeStdout::lock_tokio()?,
        );

        // Fallback to spawn blocking read/write otherwise.
        #[cfg(not(unix))]
        let (stdin, stdout) = (
            tokio_util::compat::TokioAsyncReadCompatExt::compat(tokio::io::stdin()),
            tokio_util::compat::TokioAsyncWriteCompatExt::compat_write(tokio::io::stdout()),
        );

        server.run_buffered(stdin, stdout).await.map_err(Into::into)
    }
}

/// Sender type for request results.
type RequestResponseSender<T> = Sender<Result<T, ResponseError>>;

// Message handlers
impl<S: 'static> Server<S> {
    /// Send a message to the queue.
    fn queue(&self, message: Message) -> ControlFlow<async_lsp::Result<()>> {
        match self
            .message_tx
            .as_ref()
            .and_then(|tx| tx.send(message).ok())
        {
            Some(()) => ControlFlow::Continue(()),
            None => ControlFlow::Break(Err(async_lsp::Error::ServiceStopped)),
        }
    }

    /// Queue a client request.
    fn request<R, F>(&self, make_request: F) -> BoxFuture<'static, Result<R, ResponseError>>
    where
        R: Send + 'static,
        F: FnOnce(Sender<Result<R, ResponseError>>) -> Message + Send + 'static,
    {
        let message_tx = self.message_tx.clone();

        Box::pin(async move {
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            let msg = make_request(reply_tx);

            if message_tx.and_then(|tx| tx.send(msg).ok()).is_none() {
                return Err(ResponseError::new(
                    ErrorCode::INTERNAL_ERROR,
                    "Server message queue closed",
                ));
            }

            reply_rx.await.unwrap_or_else(|_| {
                Err(ResponseError::new(
                    ErrorCode::INTERNAL_ERROR,
                    "Background task dropped the request without replying",
                ))
            })
        })
    }

    /// Incoming [`Message`] handler loop.
    async fn message_loop(
        mut rx: UnboundedReceiver<Message>,
        state: Arc<tokio::sync::RwLock<ServerState<S>>>,
        options: Arc<ServerOptions>,
        client: ClientSocket,
        client_support: Arc<OnceLock<ClientSupport>>,
    ) {
        while let Some(message) = rx.recv().await {
            match message {
                Message::Notification(notification) => match notification {
                    Notification::DidOpen(params) => {
                        let mut state = state.write().await;
                        Self::did_open(params, &mut state).await;
                    }
                    Notification::DidChange(params) => {
                        let state = state.read().await;
                        Self::did_change(params, &state).await;
                    }
                    Notification::DidClose(params) => {
                        let mut state = state.write().await;
                        Self::did_close(params, &mut state).await;
                    }
                    Notification::DidChangeWorkspaceFolders(params) => {
                        let mut state = state.write().await;
                        Self::did_change_workspace_folders(params, &mut state).await;
                    }
                    Notification::DidCreate(params) => {
                        let mut state = state.write().await;
                        Self::did_create_files(params, &mut state).await;
                    }
                    Notification::DidRenameFiles(params) => {
                        let mut state = state.write().await;
                        Self::did_rename_files(params, &mut state).await;
                    }
                    Notification::DidDelete(params) => {
                        let mut state = state.write().await;
                        Self::did_delete_files(params, &mut state).await;
                    }
                    Notification::DidChangeConfiguration(params) => {
                        let mut state = state.write().await;
                        Self::did_change_configuration(
                            params,
                            &mut state,
                            client.clone(),
                            &options,
                        )
                        .await;
                    }
                    Notification::DidChangeWatchedFiles(params) => {
                        let mut state = state.write().await;
                        Self::did_change_watched_files(params, &mut state).await;
                    }
                },
                Message::Request(request) => match request {
                    Request::CodeAction { params, tx } => {
                        let state = state.read().await;
                        let client_support = client_support.get().expect("should be initialized");
                        Self::code_action(params, tx, &state, client_support).await
                    }
                    Request::CodeLens { params, tx } => {
                        let state = state.read().await;
                        Self::code_lens(params, tx, &state).await
                    }
                    Request::Completion { params, tx } => {
                        let state = state.read().await;
                        Self::completion(params, tx, &state).await
                    }
                    Request::Definition { params, tx } => {
                        let state = state.read().await;
                        Self::definition(params, tx, &state).await
                    }
                    Request::DocumentDiagnostic { params, tx } => {
                        let state = state.read().await;
                        Self::document_diagnostic(params, tx, &state, &options).await
                    }
                    Request::DocumentLink { params, tx } => {
                        let state = state.read().await;
                        Self::document_link(params, tx, &state).await
                    }
                    Request::DocumentSymbol { params, tx } => {
                        let state = state.read().await;
                        Self::document_symbol(params, tx, &state).await
                    }
                    Request::FoldingRange { params, tx } => {
                        let state = state.read().await;
                        Self::folding_range(params, tx, &state).await
                    }
                    Request::Formatting { params, tx } => {
                        let state = state.read().await;
                        Self::formatting(params, tx, &state).await
                    }
                    Request::Hover { params, tx } => {
                        let state = state.read().await;
                        Self::hover(params, tx, &state).await
                    }
                    Request::IncomingCalls { params, tx } => {
                        let state = state.read().await;
                        Self::incoming_calls(params, tx, &state).await
                    }
                    Request::InlayHint { params, tx } => {
                        let state = state.read().await;
                        Self::inlay_hint(params, tx, &state).await
                    }
                    Request::TypeDefinition { params, tx } => {
                        let state = state.read().await;
                        Self::type_definition(params, tx, &state).await
                    }
                    Request::OutgoingCalls { params, tx } => {
                        let state = state.read().await;
                        Self::outgoing_calls(params, tx, &state).await
                    }
                    Request::PrepareCallHierarchy { params, tx } => {
                        let state = state.read().await;
                        Self::prepare_call_hierarchy(params, tx, &state).await
                    }
                    Request::References { params, tx } => {
                        let state = state.read().await;
                        Self::references(params, tx, &state).await
                    }
                    Request::Rename { params, tx } => {
                        let state = state.read().await;
                        Self::rename(params, tx, &state).await
                    }
                    Request::PrepareRename { params, tx } => {
                        let state = state.read().await;
                        Self::prepare_rename(params, tx, &state).await
                    }
                    Request::SemanticTokensFull { params, tx } => {
                        let state = state.read().await;
                        Self::semantic_tokens_full(params, tx, &state).await
                    }
                    Request::WillRenameFiles { params, tx } => {
                        let state = state.read().await;
                        Self::will_rename_files(params, tx, &state).await
                    }
                    Request::SignatureHelp { params, tx } => {
                        let state = state.read().await;
                        Self::signature_help(params, tx, &state).await
                    }
                    Request::Symbol { params, tx } => {
                        let state = state.read().await;
                        Self::symbol(params, tx, &state).await
                    }
                    Request::WorkspaceDiagnostic { params, tx } => {
                        let state = state.read().await;
                        let client_support = client_support.get().expect("should be initialized");
                        Self::workspace_diagnostic(
                            params,
                            tx,
                            &state,
                            &options,
                            client.clone(),
                            client_support,
                        )
                        .await
                    }
                },
            }
        }
    }

    /// `textDocument/completion` request handler.
    async fn completion(
        params: CompletionParams,
        tx: RequestResponseSender<Option<CompletionResponse>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(
            params.text_document_position.position.line,
            params.text_document_position.position.character,
        );

        let result = state
            .config
            .analyzer
            .completion(
                ProgressToken::default(),
                params.text_document_position.text_document.uri,
                position,
                SourcePositionEncoding::UTF16,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/definition` request handler.
    async fn definition(
        params: GotoDefinitionParams,
        tx: RequestResponseSender<Option<GotoDefinitionResponse>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(
            params.text_document_position_params.position.line,
            params.text_document_position_params.position.character,
        );

        let result = state
            .config
            .analyzer
            .goto_definition(
                ProgressToken::default(),
                params.text_document_position_params.text_document.uri,
                position,
                SourcePositionEncoding::UTF16,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/documentSymbol` request handler.
    async fn document_symbol(
        params: DocumentSymbolParams,
        tx: RequestResponseSender<Option<DocumentSymbolResponse>>,
        state: &ServerState<S>,
    ) {
        let result = state
            .config
            .analyzer
            .document_symbol(params.text_document.uri)
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/diagnostic` request handler.
    async fn document_diagnostic(
        params: DocumentDiagnosticParams,
        tx: RequestResponseSender<DocumentDiagnosticReportResult>,
        state: &ServerState<S>,
        options: &ServerOptions,
    ) {
        if state
            .test_yamls
            .is_recognized(&params.text_document.uri)
            .await
        {
            let _ = tx.send(
                handlers::diagnostic::document_diagnostic(params, state, options)
                    .await
                    .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e)),
            );
            return;
        }

        if to_wdl_file_path(&params.text_document.uri).is_none() {
            // Not a file we care about
            let _ = tx.send(Ok(DocumentDiagnosticReportResult::Report(
                DocumentDiagnosticReport::Full(RelatedFullDocumentDiagnosticReport::default()),
            )));
            return;
        }

        let results = state
            .config
            .analyzer
            .analyze_document(ProgressToken::default(), params.text_document.uri.clone())
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e))
            .and_then(|results| {
                let mut matcher = options.baseline.as_ref().map(|b| b.matcher());
                proto::analysis_document_diagnostic_report(
                    params,
                    results,
                    &options.name,
                    matcher.as_mut(),
                )
                .ok_or_else(|| {
                    ResponseError::new(ErrorCode::REQUEST_FAILED, "no diagnostic report produced")
                })
            });

        let _ = tx.send(results);
    }

    /// `textDocument/documentLink` request handler.
    async fn document_link(
        params: DocumentLinkParams,
        tx: RequestResponseSender<Option<Vec<DocumentLink>>>,
        state: &ServerState<S>,
    ) {
        let results = state
            .config
            .analyzer
            .document_link(ProgressToken::default(), params.text_document.uri)
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(results);
    }

    /// `textDocument/foldingRange` request handler.
    async fn folding_range(
        params: FoldingRangeParams,
        tx: RequestResponseSender<Option<Vec<FoldingRange>>>,
        state: &ServerState<S>,
    ) {
        let result = state
            .config
            .analyzer
            .folding_range(params.text_document.uri)
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/formatting` request handler.
    async fn formatting(
        params: DocumentFormattingParams,
        tx: RequestResponseSender<Option<Vec<TextEdit>>>,
        state: &ServerState<S>,
    ) {
        let result = state
            .config
            .analyzer
            .format_document(params.text_document.uri)
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e))
            .map(|res| {
                res.map(|(end_line, end_col, formatted)| {
                    vec![TextEdit {
                        range: Range {
                            // NOTE: always replace the full set of text
                            // starting at the very first position.
                            start: Position {
                                line: 0,
                                character: 0,
                            },
                            end: Position {
                                line: end_line,
                                character: end_col,
                            },
                        },
                        new_text: formatted,
                    }]
                })
            });

        let _ = tx.send(result);
    }
}

/// Converts a URI into an existing WDL file path.
fn to_existing_wdl_file_path(uri: &Url) -> Option<PathBuf> {
    if let Ok(path) = uri.to_file_path()
        && path.is_file()
        && path.extension().and_then(OsStr::to_str) == Some("wdl")
    {
        return Some(path);
    }

    None
}

impl<S: 'static> Server<S> {
    /// `textDocument/codeAction` request handler.
    async fn code_action(
        params: CodeActionParams,
        tx: RequestResponseSender<Option<CodeActionResponse>>,
        state: &ServerState<S>,
        client_support: &ClientSupport,
    ) {
        if !state.config.options.lint.enabled
            || params.context.diagnostics.is_empty()
            || to_wdl_file_path(&params.text_document.uri).is_none()
        {
            let _ = tx.send(Ok(None));
            return;
        }

        let result = state
            .config
            .analyzer
            .code_actions(
                ProgressToken::default(),
                params.text_document.uri,
                params.context.diagnostics,
                &wdl_lint::RULE_MAP,
                client_support.document_changes,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/codeLens` request handler.
    async fn code_lens(
        params: CodeLensParams,
        tx: RequestResponseSender<Option<Vec<CodeLens>>>,
        state: &ServerState<S>,
    ) {
        if state
            .test_yamls
            .is_recognized(&params.text_document.uri)
            .await
        {
            let _ = tx.send(
                handlers::code_lens::code_lens(params.text_document.uri, state)
                    .await
                    .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e)),
            );
            return;
        }

        if to_wdl_file_path(&params.text_document.uri).is_none() {
            // Not a file we care about
            let _ = tx.send(Ok(None));
            return;
        }

        let result = state
            .config
            .analyzer
            .code_lens(ProgressToken::default(), params.text_document.uri)
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/hover` request handler.
    async fn hover(
        params: HoverParams,
        tx: RequestResponseSender<Option<Hover>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(
            params.text_document_position_params.position.line,
            params.text_document_position_params.position.character,
        );

        let result = state
            .config
            .analyzer
            .hover(
                ProgressToken::default(),
                params.text_document_position_params.text_document.uri,
                position,
                SourcePositionEncoding::UTF16,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `callHierarchy/incomingCalls` request handler.
    async fn incoming_calls(
        params: CallHierarchyIncomingCallsParams,
        tx: RequestResponseSender<Option<Vec<CallHierarchyIncomingCall>>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(
            params.item.selection_range.start.line,
            params.item.selection_range.start.character,
        );

        let result = state
            .config
            .analyzer
            .incoming_calls(
                ProgressToken::default(),
                params.item.uri,
                position,
                SourcePositionEncoding::UTF16,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/inlayHint` request handler.
    async fn inlay_hint(
        params: InlayHintParams,
        tx: RequestResponseSender<Option<Vec<InlayHint>>>,
        state: &ServerState<S>,
    ) {
        let result = state
            .config
            .analyzer
            .inlay_hints(
                ProgressToken::default(),
                params.text_document.uri,
                params.range,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/typeDefinition` request handler.
    async fn type_definition(
        params: GotoTypeDefinitionParams,
        tx: RequestResponseSender<Option<GotoTypeDefinitionResponse>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(
            params.text_document_position_params.position.line,
            params.text_document_position_params.position.character,
        );

        let result = state
            .config
            .analyzer
            .type_definition(
                ProgressToken::default(),
                params.text_document_position_params.text_document.uri,
                position,
                SourcePositionEncoding::UTF16,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `callHierarchy/outgoingCalls` request handler.
    async fn outgoing_calls(
        params: CallHierarchyOutgoingCallsParams,
        tx: RequestResponseSender<Option<Vec<CallHierarchyOutgoingCall>>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(
            params.item.selection_range.start.line,
            params.item.selection_range.start.character,
        );

        let result = state
            .config
            .analyzer
            .outgoing_calls(
                ProgressToken::default(),
                params.item.uri,
                position,
                SourcePositionEncoding::UTF16,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/prepareCallHierarchy` request handler.
    async fn prepare_call_hierarchy(
        params: CallHierarchyPrepareParams,
        tx: RequestResponseSender<Option<Vec<CallHierarchyItem>>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(
            params.text_document_position_params.position.line,
            params.text_document_position_params.position.character,
        );

        let result = state
            .config
            .analyzer
            .call_hierarchy(
                ProgressToken::default(),
                params.text_document_position_params.text_document.uri,
                position,
                SourcePositionEncoding::UTF16,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/references` request handler.
    async fn references(
        params: ReferenceParams,
        tx: RequestResponseSender<Option<Vec<Location>>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(
            params.text_document_position.position.line,
            params.text_document_position.position.character,
        );

        let result = state
            .config
            .analyzer
            .find_all_references(
                ProgressToken::default(),
                params.text_document_position.text_document.uri,
                position,
                SourcePositionEncoding::UTF16,
                params.context.include_declaration,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result.map(Some));
    }

    /// `textDocument/rename` request handler.
    async fn rename(
        params: RenameParams,
        tx: RequestResponseSender<Option<WorkspaceEdit>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(
            params.text_document_position.position.line,
            params.text_document_position.position.character,
        );

        let result = state
            .config
            .analyzer
            .rename(
                ProgressToken::default(),
                params.text_document_position.text_document.uri,
                position,
                SourcePositionEncoding::UTF16,
                params.new_name,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/prepareRename` request handler.
    async fn prepare_rename(
        params: TextDocumentPositionParams,
        tx: RequestResponseSender<Option<PrepareRenameResponse>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(params.position.line, params.position.character);

        let result = state
            .config
            .analyzer
            .prepare_rename(
                ProgressToken::default(),
                params.text_document.uri,
                position,
                SourcePositionEncoding::UTF16,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/semanticTokens/full` request handler.
    async fn semantic_tokens_full(
        params: SemanticTokensParams,
        tx: RequestResponseSender<Option<SemanticTokensResult>>,
        state: &ServerState<S>,
    ) {
        let result = state
            .config
            .analyzer
            .semantic_tokens(ProgressToken::default(), params.text_document.uri)
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `workspace/willRenameFiles` request handler.
    async fn will_rename_files(
        params: RenameFilesParams,
        tx: RequestResponseSender<Option<WorkspaceEdit>>,
        state: &ServerState<S>,
    ) {
        let renames = params
            .files
            .into_iter()
            .map(|rename| DocumentRename {
                document: Url::from_str(&rename.old_uri).expect("verified before"),
                new_uri: Url::from_str(&rename.new_uri).expect("verified before"),
            })
            .collect();

        let result = state
            .config
            .analyzer
            .rename_documents(ProgressToken::default(), renames)
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `textDocument/signatureHelp` request handler.
    async fn signature_help(
        params: SignatureHelpParams,
        tx: RequestResponseSender<Option<SignatureHelp>>,
        state: &ServerState<S>,
    ) {
        let position = SourcePosition::new(
            params.text_document_position_params.position.line,
            params.text_document_position_params.position.character,
        );

        let result = state
            .config
            .analyzer
            .signature_help(
                ProgressToken::default(),
                params.text_document_position_params.text_document.uri,
                position,
                SourcePositionEncoding::UTF16,
            )
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `workspace/symbol` request handler.
    async fn symbol(
        params: WorkspaceSymbolParams,
        tx: RequestResponseSender<Option<WorkspaceSymbolResponse>>,
        state: &ServerState<S>,
    ) {
        let result = state
            .config
            .analyzer
            .workspace_symbol(ProgressToken::default(), params.query)
            .await
            .map(|opt| opt.map(WorkspaceSymbolResponse::Flat))
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e));

        let _ = tx.send(result);
    }

    /// `workspace/diagnostic` request handler.
    async fn workspace_diagnostic(
        params: WorkspaceDiagnosticParams,
        tx: RequestResponseSender<WorkspaceDiagnosticReportResult>,
        state: &ServerState<S>,
        options: &ServerOptions,
        client: ClientSocket,
        client_support: &ClientSupport,
    ) {
        let progress = ProgressToken::new(&client, client_support.work_done_progress).await;
        let _ = progress.start(&client, options.name.clone(), "analyzing...");
        let results = state
            .config
            .analyzer
            .analyze(progress.clone())
            .await
            .map_err(|e| ResponseError::new(ErrorCode::INTERNAL_ERROR, e))
            .map(|results| {
                let _ = progress.complete(&client, "analysis complete");

                let mut matcher = options.baseline.as_ref().map(|b| b.matcher());
                proto::workspace_diagnostic_report(params, results, &options.name, matcher.as_mut())
            });

        let _ = tx.send(results);
    }

    /// Checks if a WDL document is depended upon by any active source:
    ///
    /// 1. Manually opened by the client (`textDocument/didOpen`)
    /// 2. Depended upon by any open test YAML file
    /// 3. Contained within an active workspace folder
    async fn has_dependents(uri: &Url, state: &ServerState<S>) -> bool {
        if state.open_wdls.contains(uri) {
            return true;
        }

        if state.test_yamls.has_dependent_test(uri).await {
            return true;
        }

        if let Ok(path) = uri.to_file_path() {
            for folder in &state.folders {
                if let Ok(folder_path) = folder.uri.to_file_path()
                    && path.starts_with(&folder_path)
                {
                    return true;
                }
            }
        }

        false
    }

    /// Attempt to find the matching WDL file (open or on disk) for the given
    /// YAML test path.
    fn find_wdl_for_test(test_path: &Path, open_wdls: &HashSet<Url>) -> Option<Url> {
        fn path_exists(open_wdls: &HashSet<Url>, maybe_path: &Path, maybe_uri: &Url) -> bool {
            open_wdls.contains(maybe_uri) || maybe_path.is_file()
        }

        let paths = possible_associated_wdl_paths(test_path)?;

        if path_exists(open_wdls, &paths.sibling.0, &paths.sibling.1) {
            Some(paths.sibling.1)
        } else if let Some(parent_wdl) = paths.parent
            && path_exists(open_wdls, &parent_wdl.0, &parent_wdl.1)
        {
            Some(parent_wdl.1)
        } else {
            None
        }
    }

    /// Add a WDL document to the analyzer.
    async fn open_wdl(uri: &Url, state: &ServerState<S>) -> bool {
        if let Err(e) = state.config.analyzer.add_document(uri.clone()).await {
            error!("failed to add document {uri}: {e}");
            return false;
        }

        true
    }

    /// Unroot a WDL document from the analyzer if nothing depends on it.
    async fn unroot_wdl_if_unused(uri: &Url, state: &ServerState<S>) {
        if !Self::has_dependents(uri, state).await
            && let Err(e) = state
                .config
                .analyzer
                .unroot_documents(vec![uri.clone()])
                .await
        {
            error!("failed to remove documents from analyzer: {e}");
        }
    }

    /// Open a test YAML document from disk if it has an associated WDL file.
    async fn open_test_yaml_from_disk(uri: &Url, state: &ServerState<S>) -> bool {
        let Some(path) = to_yaml_file_path(uri) else {
            return false;
        };

        if !path.is_file() {
            return false;
        }

        let Some(associated_wdl) = Self::find_wdl_for_test(&path, &state.open_wdls) else {
            return false;
        };

        debug!("opening test document `{uri}` from disk");
        match std::fs::read_to_string(&path) {
            Ok(content) => {
                if let Err(e) = state
                    .test_yamls
                    .open(uri.clone(), content, Some(associated_wdl.clone()))
                    .await
                {
                    error!("failed to open test document `{uri}`: {e}");
                } else {
                    Self::open_wdl(&associated_wdl, state).await;
                }
            }
            Err(e) => {
                error!("failed to read test document `{uri}`: {e}");
            }
        }

        true
    }

    /// Close a cached test YAML document and unroot its associated WDL if no
    /// other dependents remain.
    ///
    /// Returns `true` if `uri` was present in the test YAML cache.
    async fn close_test_yaml(uri: &Url, state: &ServerState<S>) -> bool {
        let Some(test_yaml) = state.test_yamls.close(uri).await else {
            return false;
        };

        if let Some(associated_wdl) = &test_yaml.associated_wdl {
            Self::unroot_wdl_if_unused(associated_wdl, state).await;
        }

        true
    }

    /// Update open test YAML associations after WDL files are updated
    /// (opened/created/renamed/deleted).
    async fn reconcile_tests_for_wdls(affected_wdls: &[Url], state: &ServerState<S>) {
        let (added_wdls, removed_wdls) = state
            .test_yamls
            .update_wdls(affected_wdls, |path| {
                Self::find_wdl_for_test(path, &state.open_wdls)
            })
            .await;

        for wdl in added_wdls {
            Self::open_wdl(&wdl, state).await;
        }

        for wdl in removed_wdls {
            Self::unroot_wdl_if_unused(&wdl, state).await;
        }
    }

    /// `textDocument/didOpen` notification handler.
    async fn did_open(params: DidOpenTextDocumentParams, state: &mut ServerState<S>) {
        if let Some(path) = to_yaml_file_path(&params.text_document.uri) {
            let existing_associated_wdl = Self::find_wdl_for_test(&path, &state.open_wdls);

            match state
                .test_yamls
                .open(
                    params.text_document.uri.clone(),
                    params.text_document.text,
                    existing_associated_wdl.clone(),
                )
                .await
            {
                Ok(_) => {
                    if let Some(associated_wdl) = existing_associated_wdl {
                        // If the associated WDL exists, also root it for any
                        // future `textDocument/diagnostic` requests on the
                        // YAML.
                        //
                        // When the YAML is closed (`textDocument/didClose`), if
                        // it remains the only dependent of the WDL, we'll
                        // unroot it.
                        Self::open_wdl(&associated_wdl, state).await;
                    }
                }
                Err(e) => {
                    error!(
                        "failed to open document {uri}: {e}",
                        uri = params.text_document.uri
                    );
                }
            }
            return;
        }

        if to_wdl_file_path(&params.text_document.uri).is_none() {
            return;
        }

        if !Self::open_wdl(&params.text_document.uri, state).await {
            return;
        }

        state.open_wdls.insert(params.text_document.uri.clone());
        Self::reconcile_tests_for_wdls(std::slice::from_ref(&params.text_document.uri), state)
            .await;

        if let Err(e) = state.config.analyzer.notify_incremental_change(
            params.text_document.uri,
            IncrementalChange {
                version: params.text_document.version,
                start: Some(params.text_document.text),
                edits: Vec::new(),
            },
        ) {
            error!("failed to notify incremental change: {e}");
        }
    }

    /// `textDocument/didClose` notification handler.
    async fn did_close(params: DidCloseTextDocumentParams, state: &mut ServerState<S>) {
        if Self::close_test_yaml(&params.text_document.uri, state).await {
            return;
        }

        state.open_wdls.remove(&params.text_document.uri);

        if let Err(e) = state
            .config
            .analyzer
            .notify_change(params.text_document.uri.clone(), true)
        {
            error!("failed to notify change: {e}");
        }

        Self::unroot_wdl_if_unused(&params.text_document.uri, state).await;
    }

    /// `textDocument/didChange` notification handler.
    async fn did_change(mut params: DidChangeTextDocumentParams, state: &ServerState<S>) {
        debug!(
            "document `{uri}` is now client version {version}",
            uri = params.text_document.uri,
            version = params.text_document.version
        );

        // Look for the last full change (one without a range) and start there
        let (start, changes) = match params
            .content_changes
            .iter()
            .rposition(|change| change.range.is_none())
        {
            Some(idx) => (
                Some(mem::take(&mut params.content_changes[idx].text)),
                &mut params.content_changes[idx + 1..],
            ),
            None => (None, &mut params.content_changes[..]),
        };

        let edits = changes
            .iter_mut()
            .map(|e| {
                let range = e.range.expect("edit should be after the last full change");
                SourceEdit::new(
                    SourcePosition::new(range.start.line, range.start.character)
                        ..SourcePosition::new(range.end.line, range.end.character),
                    SourcePositionEncoding::UTF16,
                    mem::take(&mut e.text),
                )
            })
            .collect::<Result<Vec<_>, _>>();

        let edits = match edits {
            Ok(edits) => edits,
            Err(e) => {
                error!("received a malformed edit from the client: {e}");
                return;
            }
        };

        let change = IncrementalChange {
            version: params.text_document.version,
            start,
            edits,
        };

        if state.test_yamls.contains(&params.text_document.uri).await {
            if let Err(e) = state
                .test_yamls
                .change(params.text_document.uri.clone(), change)
                .await
            {
                error!("failed to apply change: {e}");
            }
            return;
        }

        if let Err(e) = state
            .config
            .analyzer
            .notify_incremental_change(params.text_document.uri, change)
        {
            error!("failed to notify incremental change: {e}");
        }
    }

    /// `workspace/didChangeWorkspaceFolders` notification handler.
    async fn did_change_workspace_folders(
        params: DidChangeWorkspaceFoldersParams,
        state: &mut ServerState<S>,
    ) {
        // Process the removed folders
        if !params.event.removed.is_empty() {
            let removed: Vec<_> = params
                .event
                .removed
                .into_iter()
                .map(|mut f| {
                    normalize_uri_path(&mut f.uri);
                    f.uri
                })
                .collect();

            state.folders.retain(|f| !removed.contains(&f.uri));

            if let Err(e) = state.config.analyzer.unroot_documents(removed).await {
                error!("failed to remove documents from analyzer: {e}");
            }
        }

        // Process the added folders
        if !params.event.added.is_empty() {
            for mut folder in params.event.added {
                normalize_uri_path(&mut folder.uri);
                state.folders.push(folder.clone());

                match folder.uri.to_file_path() {
                    Ok(path) => {
                        if let Err(e) = state.config.analyzer.add_directory(path).await {
                            error!("failed to add documents from directory to analyzer: {e}");
                        }
                    }
                    Err(_) => {
                        warn!(
                            "failed to convert URI `{uri}` to a file path",
                            uri = folder.uri
                        );
                    }
                }
            }
        }
    }

    /// `workspace/didCreateFiles` notification handler.
    async fn did_create_files(params: CreateFilesParams, state: &mut ServerState<S>) {
        let mut to_add = IndexSet::new();
        for file in params.files {
            let uri = Url::from_str(&file.uri).expect("verified before");
            if Self::open_test_yaml_from_disk(&uri, state).await {
                continue;
            }

            if to_existing_wdl_file_path(&uri).is_none() {
                continue;
            }

            debug!("document `{uri}` has been created");
            to_add.insert(uri);
        }

        if to_add.is_empty() {
            return;
        }

        let affected: Vec<_> = to_add.iter().cloned().collect();
        if let Err(e) = state.config.analyzer.add_documents(to_add).await {
            error!("failed to add documents to analyzer: {e}");
        }

        Self::reconcile_tests_for_wdls(&affected, state).await;
    }

    /// `workspace/didRenameFiles` notification handler.
    async fn did_rename_files(params: RenameFilesParams, state: &mut ServerState<S>) {
        let mut to_delete_wdl = Vec::new();
        let mut to_add_wdl = IndexSet::new();
        for rename in params.files {
            trace!(
                "renaming document `{}` -> `{}`",
                rename.old_uri, rename.new_uri
            );

            let old_uri = Url::from_str(&rename.old_uri).expect("verified before");
            let new_uri = Url::from_str(&rename.new_uri).expect("verified before");

            Self::close_test_yaml(&old_uri, state).await;
            Self::open_test_yaml_from_disk(&new_uri, state).await;

            if to_wdl_file_path(&old_uri).is_some() {
                state.open_wdls.remove(&old_uri);
                to_delete_wdl.push(old_uri);
            }

            if to_wdl_file_path(&new_uri).is_some() {
                to_add_wdl.insert(new_uri);
            }
        }

        let affected = to_delete_wdl
            .iter()
            .cloned()
            .chain(to_add_wdl.iter().cloned())
            .collect::<Vec<_>>();

        if !to_delete_wdl.is_empty()
            && let Err(e) = state.config.analyzer.delete_documents(to_delete_wdl).await
        {
            error!("failed to delete renamed documents from analyzer: {e}");
        }

        if !to_add_wdl.is_empty()
            && let Err(e) = state.config.analyzer.add_documents(to_add_wdl).await
        {
            error!("failed to add documents to analyzer: {e}");
        }

        Self::reconcile_tests_for_wdls(&affected, state).await;
    }

    /// `workspace/didDeleteFiles` notification handler.
    async fn did_delete_files(params: DeleteFilesParams, state: &mut ServerState<S>) {
        let mut to_delete = Vec::new();
        for file in params.files {
            debug!("`{uri}` has been deleted", uri = file.uri);
            let uri = Url::from_str(&file.uri).expect("verified before");

            if Self::close_test_yaml(&uri, state).await {
                continue;
            }

            if to_wdl_file_path(&uri).is_some() {
                state.open_wdls.remove(&uri);
                to_delete.push(uri);
            }
        }

        if !to_delete.is_empty() {
            let affected = to_delete.clone();
            if let Err(e) = state.config.analyzer.delete_documents(to_delete).await {
                error!("failed to delete documents from analyzer: {e}");
            }
            Self::reconcile_tests_for_wdls(&affected, state).await;
        }
    }

    /// `workspace/didChangeWatchedFiles` notification handler.
    async fn did_change_watched_files(
        params: DidChangeWatchedFilesParams,
        state: &mut ServerState<S>,
    ) {
        let mut added = Vec::new();
        let mut deleted = Vec::new();
        for mut event in params.changes {
            normalize_uri_path(&mut event.uri);

            match event.typ {
                FileChangeType::CREATED => {
                    if Self::open_test_yaml_from_disk(&event.uri, state).await {
                        continue;
                    }

                    let Some(path) = to_existing_wdl_file_path(&event.uri) else {
                        continue;
                    };

                    debug!("document `{uri}` has been created", uri = event.uri);
                    added.push(path_to_uri(&path).expect("should convert to uri"));
                }
                FileChangeType::CHANGED => {
                    if state.test_yamls.contains(&event.uri).await {
                        let Ok(path) = event.uri.to_file_path() else {
                            continue;
                        };

                        if !path.is_file() {
                            continue;
                        };

                        debug!("test document `{uri}` has been changed", uri = event.uri);
                        match std::fs::read_to_string(&path) {
                            Ok(content) => {
                                if let Err(e) = state
                                    .test_yamls
                                    .change(
                                        event.uri.clone(),
                                        IncrementalChange {
                                            version: 0,
                                            start: Some(content),
                                            edits: Vec::new(),
                                        },
                                    )
                                    .await
                                {
                                    error!(
                                        "failed to apply change to test document `{uri}`: {e}",
                                        uri = event.uri
                                    );
                                }
                            }
                            Err(e) => {
                                error!(
                                    "failed to read test document `{uri}`: {e}",
                                    uri = event.uri
                                );
                            }
                        }

                        continue;
                    }

                    if to_existing_wdl_file_path(&event.uri).is_some() {
                        debug!("document `{uri}` has been changed", uri = event.uri);
                        if let Err(e) = state.config.analyzer.notify_change(event.uri, false) {
                            error!("failed to notify change: {e}");
                        }
                    }
                }
                FileChangeType::DELETED => {
                    debug!("`{uri}` has been deleted", uri = event.uri);
                    if Self::close_test_yaml(&event.uri, state).await {
                        continue;
                    }

                    state.open_wdls.remove(&event.uri);
                    deleted.push(event.uri);
                }
                _ => {}
            }
        }

        let mut affected = Vec::with_capacity(added.len() + deleted.len());
        affected.extend(added.iter().cloned());
        affected.extend(
            deleted
                .iter()
                .filter(|uri| to_wdl_file_path(uri).is_some())
                .cloned(),
        );

        if !added.is_empty() {
            for uri in added {
                if let Err(e) = state.config.analyzer.add_document(uri).await {
                    error!("failed to add documents to analyzer: {e}");
                }
            }
        }

        if !deleted.is_empty()
            && let Err(e) = state.config.analyzer.delete_documents(deleted).await
        {
            error!("failed to remove documents from analyzer: {e}");
        }

        Self::reconcile_tests_for_wdls(&affected, state).await;
    }

    /// `workspace/didChangeConfiguration` notification handler.
    async fn did_change_configuration(
        _params: DidChangeConfigurationParams,
        state: &mut ServerState<S>,
        client: ClientSocket,
        options: &ServerOptions,
    ) {
        let workspace_configs = client
            .request::<WorkspaceConfiguration>(ConfigurationParams {
                items: vec![ConfigurationItem {
                    scope_uri: None,
                    section: Some(String::from("sprocket.server")),
                }],
            })
            .await;

        match workspace_configs {
            Ok(mut configs) if !configs.is_empty() => {
                match serde_json::from_value::<UserOptionsPatch>(configs.remove(0)) {
                    Ok(patch) => state.apply_config_patch(options, patch).await,
                    Err(e) => error!("failed to deserialize `UserOptionsPatch`: {e:?}"),
                }
            }
            Ok(_) => error!("client returned no configuration"),
            Err(e) => error!("failed to fetch workspace configuration: {e}"),
        }
    }
}

/// Converts a URI into a WDL file path.
fn to_wdl_file_path(uri: &Url) -> Option<PathBuf> {
    if let Ok(path) = uri.to_file_path()
        && path.extension().and_then(OsStr::to_str) == Some("wdl")
    {
        return Some(path);
    }

    None
}

/// Returns true if the URI represents a WDL file or a YAML file.
fn is_significant_file(uri: &Url) -> bool {
    to_wdl_file_path(uri).is_some() || to_yaml_file_path(uri).is_some()
}

/// Normalize and strip out insignificant files in [`RenameFilesParams`].
fn normalize_file_renames(renames: RenameFilesParams) -> RenameFilesParams {
    RenameFilesParams {
        files: renames
            .files
            .into_iter()
            .filter_map(|mut file| {
                let mut old_uri = Url::from_str(&file.old_uri).ok()?;
                let mut new_uri = Url::from_str(&file.new_uri).ok()?;
                normalize_uri_path(&mut old_uri);
                normalize_uri_path(&mut new_uri);

                if !is_significant_file(&old_uri) && !is_significant_file(&new_uri) {
                    return None;
                }

                file.old_uri = old_uri.to_string();
                file.new_uri = new_uri.to_string();

                Some(file)
            })
            .collect::<Vec<_>>(),
    }
}

impl<S: 'static> LanguageServer for Server<S> {
    type Error = ResponseError;
    type NotifyResult = ControlFlow<async_lsp::Result<()>>;

    fn initialize(
        &mut self,
        params: InitializeParams,
    ) -> BoxFuture<'static, Result<InitializeResult, Self::Error>> {
        fn significant_file_filters() -> Vec<FileOperationFilter> {
            vec![
                // WDL files
                FileOperationFilter {
                    scheme: None,
                    pattern: FileOperationPattern {
                        glob: "**/*.wdl".to_string(),
                        matches: Some(FileOperationPatternKind::File),
                        options: Some(FileOperationPatternOptions {
                            ignore_case: Some(true),
                        }),
                    },
                },
                // Sprocket test YAML files
                FileOperationFilter {
                    scheme: None,
                    pattern: FileOperationPattern {
                        glob: "**/*.yaml".to_string(),
                        matches: Some(FileOperationPatternKind::File),
                        options: Some(FileOperationPatternOptions {
                            ignore_case: Some(true),
                        }),
                    },
                },
                FileOperationFilter {
                    scheme: None,
                    pattern: FileOperationPattern {
                        glob: "**/*.yml".to_string(),
                        matches: Some(FileOperationPatternKind::File),
                        options: Some(FileOperationPatternOptions {
                            ignore_case: Some(true),
                        }),
                    },
                },
            ]
        }

        let client_support = ClientSupport::new(&params.capabilities);

        if !client_support.pull_diagnostics {
            return Box::pin(async move {
                Err(ResponseError::new(
                    ErrorCode::REQUEST_FAILED,
                    "LSP server currently requires support for pulling diagnostics",
                ))
            });
        }

        // This is guaranteed to be called once anyway
        let _ = self.client_support.set(client_support);

        let state = self.state.clone();
        let info = self.options.info();
        Box::pin(async move {
            let mut state = state.write().await;

            if let Some(folders) = params.workspace_folders {
                for mut folder in folders {
                    normalize_uri_path(&mut folder.uri);
                    state.folders.push(folder.clone());
                    match folder.uri.to_file_path() {
                        Ok(path) => {
                            if let Err(e) = state.config.analyzer.add_directory(path).await {
                                error!(
                                    "failed to add initial workspace directory {uri}: {e}",
                                    uri = folder.uri
                                );
                            }
                        }
                        Err(_) => {
                            warn!(
                                "failed to convert URI `{uri}` to a file path",
                                uri = folder.uri
                            );
                        }
                    }
                }
            }

            Ok(InitializeResult {
                capabilities: ServerCapabilities {
                    text_document_sync: Some(TextDocumentSyncCapability::Options(
                        TextDocumentSyncOptions {
                            open_close: Some(true),
                            change: Some(TextDocumentSyncKind::INCREMENTAL),
                            ..Default::default()
                        },
                    )),
                    workspace: Some(WorkspaceServerCapabilities {
                        workspace_folders: Some(WorkspaceFoldersServerCapabilities {
                            supported: Some(true),
                            change_notifications: Some(OneOf::Left(true)),
                        }),
                        file_operations: Some(WorkspaceFileOperationsServerCapabilities {
                            did_create: Some(FileOperationRegistrationOptions {
                                filters: significant_file_filters(),
                            }),
                            will_create: None,
                            did_rename: Some(FileOperationRegistrationOptions {
                                filters: significant_file_filters(),
                            }),
                            will_rename: Some(FileOperationRegistrationOptions {
                                filters: significant_file_filters(),
                            }),
                            did_delete: Some(FileOperationRegistrationOptions {
                                filters: significant_file_filters(),
                            }),
                            will_delete: None,
                        }),
                    }),
                    workspace_symbol_provider: Some(OneOf::Left(true)),
                    diagnostic_provider: Some(DiagnosticServerCapabilities::Options(
                        DiagnosticOptions {
                            inter_file_dependencies: true,
                            workspace_diagnostics: true,
                            // Intentionally disabled as currently VS code
                            // doesn't send a work done token on the diagnostic
                            // requests, only one for partial results;
                            // instead, we'll use a token created by the
                            // server to report progress.
                            // work_done_progress_options:
                            // WorkDoneProgressOptions {     work_done_progress:
                            // Some(true), },
                            ..Default::default()
                        },
                    )),
                    document_symbol_provider: Some(OneOf::Left(true)),
                    document_formatting_provider: Some(OneOf::Left(true)),
                    definition_provider: Some(OneOf::Left(true)),
                    references_provider: Some(OneOf::Left(true)),
                    completion_provider: Some(CompletionOptions {
                        resolve_provider: Some(false),
                        trigger_characters: Some(vec![
                            ".".to_string(),
                            "[".to_string(),
                            "#".to_string(),
                        ]),
                        ..Default::default()
                    }),
                    hover_provider: Some(HoverProviderCapability::Simple(true)),
                    rename_provider: Some(if client_support.prepare_rename {
                        OneOf::Right(RenameOptions {
                            prepare_provider: Some(true),
                            work_done_progress_options: Default::default(),
                        })
                    } else {
                        OneOf::Left(true)
                    }),
                    semantic_tokens_provider: Some(
                        SemanticTokensServerCapabilities::SemanticTokensOptions(
                            SemanticTokensOptions {
                                work_done_progress_options: Default::default(),
                                legend: SemanticTokensLegend {
                                    token_types: WDL_SEMANTIC_TOKEN_TYPES.to_vec(),
                                    token_modifiers: WDL_SEMANTIC_TOKEN_MODIFIERS.to_vec(),
                                },
                                range: Some(false),
                                full: Some(SemanticTokensFullOptions::Bool(true)),
                            },
                        ),
                    ),
                    signature_help_provider: Some(SignatureHelpOptions {
                        trigger_characters: Some(vec![
                            "(".to_string(),
                            ",".to_string(),
                            "{".to_string(),
                        ]),
                        retrigger_characters: None,
                        work_done_progress_options: WorkDoneProgressOptions {
                            work_done_progress: Some(false),
                        },
                    }),
                    inlay_hint_provider: Some(OneOf::Left(true)),
                    call_hierarchy_provider: Some(CallHierarchyServerCapability::Simple(true)),
                    folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
                    code_action_provider: Some(CodeActionProviderCapability::Options(
                        CodeActionOptions {
                            code_action_kinds: Some(vec![CodeActionKind::QUICKFIX]),
                            ..Default::default()
                        },
                    )),
                    code_lens_provider: Some(CodeLensOptions {
                        resolve_provider: Some(false),
                    }),
                    document_link_provider: Some(DocumentLinkOptions {
                        resolve_provider: None,
                        work_done_progress_options: Default::default(),
                    }),
                    type_definition_provider: Some(TypeDefinitionProviderCapability::Simple(true)),
                    ..Default::default()
                },
                server_info: Some(info),
            })
        })
    }

    fn shutdown(&mut self, _: ()) -> BoxFuture<'static, Result<(), Self::Error>> {
        drop(self.message_tx.take());

        let message_loop_handle = self._message_loop_handle.take();
        Box::pin(async move {
            if let Some(handle) = message_loop_handle {
                handle.await.map_err(|e| {
                    ResponseError::new(
                        ErrorCode::INTERNAL_ERROR,
                        format!("message loop failed during shutdown: {e}"),
                    )
                })?;
            }

            Ok(())
        })
    }

    fn type_definition(
        &mut self,
        mut params: GotoTypeDefinitionParams,
    ) -> BoxFuture<'static, Result<Option<GotoTypeDefinitionResponse>, Self::Error>> {
        normalize_uri_path(&mut params.text_document_position_params.text_document.uri);
        if to_wdl_file_path(&params.text_document_position_params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::TypeDefinition { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn folding_range(
        &mut self,
        mut params: FoldingRangeParams,
    ) -> BoxFuture<'static, Result<Option<Vec<FoldingRange>>, Self::Error>> {
        normalize_uri_path(&mut params.text_document.uri);
        self.request(move |tx| Message::Request(Request::FoldingRange { params, tx }))
    }

    fn prepare_call_hierarchy(
        &mut self,
        mut params: CallHierarchyPrepareParams,
    ) -> BoxFuture<'static, Result<Option<Vec<CallHierarchyItem>>, Self::Error>> {
        normalize_uri_path(&mut params.text_document_position_params.text_document.uri);
        if to_wdl_file_path(&params.text_document_position_params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::PrepareCallHierarchy { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn incoming_calls(
        &mut self,
        mut params: CallHierarchyIncomingCallsParams,
    ) -> BoxFuture<'static, Result<Option<Vec<CallHierarchyIncomingCall>>, Self::Error>> {
        normalize_uri_path(&mut params.item.uri);
        if to_wdl_file_path(&params.item.uri).is_some() {
            self.request(move |tx| Message::Request(Request::IncomingCalls { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn outgoing_calls(
        &mut self,
        mut params: CallHierarchyOutgoingCallsParams,
    ) -> BoxFuture<'static, Result<Option<Vec<CallHierarchyOutgoingCall>>, Self::Error>> {
        normalize_uri_path(&mut params.item.uri);
        if to_wdl_file_path(&params.item.uri).is_some() {
            self.request(move |tx| Message::Request(Request::OutgoingCalls { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn semantic_tokens_full(
        &mut self,
        mut params: SemanticTokensParams,
    ) -> BoxFuture<'static, Result<Option<SemanticTokensResult>, Self::Error>> {
        normalize_uri_path(&mut params.text_document.uri);
        if to_wdl_file_path(&params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::SemanticTokensFull { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn will_rename_files(
        &mut self,
        mut params: RenameFilesParams,
    ) -> BoxFuture<'static, Result<Option<WorkspaceEdit>, Self::Error>> {
        params = normalize_file_renames(params);

        if params.files.is_empty() {
            return Box::pin(async { Ok(None) });
        }

        self.request(move |tx| Message::Request(Request::WillRenameFiles { params, tx }))
    }

    fn inlay_hint(
        &mut self,
        mut params: InlayHintParams,
    ) -> BoxFuture<'static, Result<Option<Vec<InlayHint>>, Self::Error>> {
        normalize_uri_path(&mut params.text_document.uri);
        if to_wdl_file_path(&params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::InlayHint { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn document_diagnostic(
        &mut self,
        mut params: DocumentDiagnosticParams,
    ) -> BoxFuture<'static, Result<DocumentDiagnosticReportResult, Self::Error>> {
        normalize_uri_path(&mut params.text_document.uri);
        self.request(move |tx| Message::Request(Request::DocumentDiagnostic { params, tx }))
    }

    fn workspace_diagnostic(
        &mut self,
        params: WorkspaceDiagnosticParams,
    ) -> BoxFuture<'static, Result<WorkspaceDiagnosticReportResult, Self::Error>> {
        self.request(move |tx| Message::Request(Request::WorkspaceDiagnostic { params, tx }))
    }

    fn completion(
        &mut self,
        mut params: CompletionParams,
    ) -> BoxFuture<'static, Result<Option<CompletionResponse>, Self::Error>> {
        normalize_uri_path(&mut params.text_document_position.text_document.uri);
        if to_wdl_file_path(&params.text_document_position.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::Completion { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn hover(
        &mut self,
        mut params: HoverParams,
    ) -> BoxFuture<'static, Result<Option<Hover>, Self::Error>> {
        normalize_uri_path(&mut params.text_document_position_params.text_document.uri);
        if to_wdl_file_path(&params.text_document_position_params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::Hover { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn signature_help(
        &mut self,
        mut params: SignatureHelpParams,
    ) -> BoxFuture<'static, Result<Option<SignatureHelp>, Self::Error>> {
        normalize_uri_path(&mut params.text_document_position_params.text_document.uri);
        if to_wdl_file_path(&params.text_document_position_params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::SignatureHelp { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn definition(
        &mut self,
        mut params: GotoDefinitionParams,
    ) -> BoxFuture<'static, Result<Option<GotoDefinitionResponse>, Self::Error>> {
        normalize_uri_path(&mut params.text_document_position_params.text_document.uri);
        if to_wdl_file_path(&params.text_document_position_params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::Definition { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn references(
        &mut self,
        mut params: ReferenceParams,
    ) -> BoxFuture<'static, Result<Option<Vec<Location>>, Self::Error>> {
        normalize_uri_path(&mut params.text_document_position.text_document.uri);
        if to_wdl_file_path(&params.text_document_position.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::References { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn document_symbol(
        &mut self,
        mut params: DocumentSymbolParams,
    ) -> BoxFuture<'static, Result<Option<DocumentSymbolResponse>, Self::Error>> {
        normalize_uri_path(&mut params.text_document.uri);
        if to_wdl_file_path(&params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::DocumentSymbol { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn symbol(
        &mut self,
        params: WorkspaceSymbolParams,
    ) -> BoxFuture<'static, Result<Option<WorkspaceSymbolResponse>, Self::Error>> {
        self.request(move |tx| Message::Request(Request::Symbol { params, tx }))
    }

    fn code_action(
        &mut self,
        mut params: CodeActionParams,
    ) -> BoxFuture<'static, Result<Option<CodeActionResponse>, Self::Error>> {
        normalize_uri_path(&mut params.text_document.uri);
        self.request(move |tx| Message::Request(Request::CodeAction { params, tx }))
    }

    fn code_lens(
        &mut self,
        mut params: CodeLensParams,
    ) -> BoxFuture<'static, Result<Option<Vec<CodeLens>>, Self::Error>> {
        normalize_uri_path(&mut params.text_document.uri);
        self.request(move |tx| Message::Request(Request::CodeLens { params, tx }))
    }

    fn document_link(
        &mut self,
        mut params: DocumentLinkParams,
    ) -> BoxFuture<'static, Result<Option<Vec<DocumentLink>>, Self::Error>> {
        normalize_uri_path(&mut params.text_document.uri);
        if to_wdl_file_path(&params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::DocumentLink { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn formatting(
        &mut self,
        mut params: DocumentFormattingParams,
    ) -> BoxFuture<'static, Result<Option<Vec<TextEdit>>, Self::Error>> {
        normalize_uri_path(&mut params.text_document.uri);
        if to_wdl_file_path(&params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::Formatting { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn rename(
        &mut self,
        mut params: RenameParams,
    ) -> BoxFuture<'static, Result<Option<WorkspaceEdit>, Self::Error>> {
        normalize_uri_path(&mut params.text_document_position.text_document.uri);
        if to_wdl_file_path(&params.text_document_position.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::Rename { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn prepare_rename(
        &mut self,
        mut params: TextDocumentPositionParams,
    ) -> BoxFuture<'static, Result<Option<PrepareRenameResponse>, Self::Error>> {
        normalize_uri_path(&mut params.text_document.uri);
        if to_wdl_file_path(&params.text_document.uri).is_some() {
            self.request(move |tx| Message::Request(Request::PrepareRename { params, tx }))
        } else {
            Box::pin(async { Ok(None) })
        }
    }

    fn initialized(&mut self, _: InitializedParams) -> Self::NotifyResult {
        let info = self.options.info();
        let mut client = self.client.clone();
        let client_support = self.client_support.get().cloned().expect("should exist");
        tokio::task::spawn(async move {
            let mut registrations = Vec::new();
            if client_support.watched_files {
                registrations.push(Registration {
                    id: Uuid::new_v4().to_string(),
                    method: "workspace/didChangeWatchedFiles".into(),
                    register_options: Some(
                        to_value(DidChangeWatchedFilesRegistrationOptions {
                            watchers: vec![FileSystemWatcher {
                                // We use a generic glob so we can be notified
                                // for when directories, which might contain WDL
                                // documents, are deleted
                                glob_pattern: GlobPattern::String("**/*".to_string()),
                                kind: None,
                            }],
                        })
                        .expect("should convert to value"),
                    ),
                });
            }

            if client_support.did_change_configuration {
                registrations.push(Registration {
                    id: Uuid::new_v4().to_string(),
                    method: "workspace/didChangeConfiguration".into(),
                    register_options: None,
                });
            }

            if registrations.is_empty() {
                return;
            }

            client
                .register_capability(RegistrationParams { registrations })
                .await
                .expect("failed to register capabilities with client");

            info!(
                "{name} (v{version}) server initialized",
                name = info.name,
                version = info.version.expect("should exist")
            );
        });

        ControlFlow::Continue(())
    }

    fn did_change_workspace_folders(
        &mut self,
        params: DidChangeWorkspaceFoldersParams,
    ) -> Self::NotifyResult {
        self.queue(Message::Notification(
            Notification::DidChangeWorkspaceFolders(params),
        ))
    }

    fn did_create_files(&mut self, params: CreateFilesParams) -> Self::NotifyResult {
        let params = CreateFilesParams {
            files: params
                .files
                .into_iter()
                .filter_map(|mut f| {
                    let mut uri = Url::from_str(&f.uri).ok()?;
                    normalize_uri_path(&mut uri);

                    if !is_significant_file(&uri) {
                        return None;
                    }

                    f.uri = uri.to_string();
                    Some(f)
                })
                .collect(),
        };
        self.queue(Message::Notification(Notification::DidCreate(params)))
    }

    fn did_rename_files(&mut self, mut params: RenameFilesParams) -> Self::NotifyResult {
        params = normalize_file_renames(params);
        if params.files.is_empty() {
            return ControlFlow::Continue(());
        }

        self.queue(Message::Notification(Notification::DidRenameFiles(params)))
    }

    fn did_delete_files(&mut self, params: DeleteFilesParams) -> Self::NotifyResult {
        let params = DeleteFilesParams {
            files: params
                .files
                .into_iter()
                .filter_map(|mut f| {
                    let mut uri = Url::from_str(&f.uri).ok()?;
                    normalize_uri_path(&mut uri);

                    if !is_significant_file(&uri) {
                        return None;
                    }

                    f.uri = uri.to_string();
                    Some(f)
                })
                .collect(),
        };
        self.queue(Message::Notification(Notification::DidDelete(params)))
    }

    fn did_change_configuration(
        &mut self,
        params: DidChangeConfigurationParams,
    ) -> Self::NotifyResult {
        self.queue(Message::Notification(Notification::DidChangeConfiguration(
            params,
        )))
    }

    fn did_open(&mut self, mut params: DidOpenTextDocumentParams) -> Self::NotifyResult {
        normalize_uri_path(&mut params.text_document.uri);
        self.queue(Message::Notification(Notification::DidOpen(params)))
    }

    fn did_change(&mut self, mut params: DidChangeTextDocumentParams) -> Self::NotifyResult {
        normalize_uri_path(&mut params.text_document.uri);
        self.queue(Message::Notification(Notification::DidChange(params)))
    }

    fn did_close(&mut self, mut params: DidCloseTextDocumentParams) -> Self::NotifyResult {
        normalize_uri_path(&mut params.text_document.uri);
        self.queue(Message::Notification(Notification::DidClose(params)))
    }

    fn did_change_watched_files(
        &mut self,
        params: DidChangeWatchedFilesParams,
    ) -> Self::NotifyResult {
        self.queue(Message::Notification(Notification::DidChangeWatchedFiles(
            params,
        )))
    }
}
