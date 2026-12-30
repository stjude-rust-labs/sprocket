//! Implementation of evaluation for V1 tasks.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fs;
use std::fs::read_link;
use std::fs::remove_file;
use std::io::BufRead;
use std::mem;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::path::absolute;
use std::sync::Arc;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use bimap::BiHashMap;
use indexmap::IndexMap;
use itertools::Itertools;
use path_clean::clean;
use petgraph::algo::toposort;
use petgraph::graph::DiGraph;
use petgraph::graph::NodeIndex;
use rev_buf_reader::RevBufReader;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::Level;
use tracing::debug;
use tracing::enabled;
use tracing::info;
use tracing::warn;
use url::Url;
use walkdir::WalkDir;
use wdl_analysis::Diagnostics;
use wdl_analysis::Document;
use wdl_analysis::diagnostics::Io;
use wdl_analysis::diagnostics::multiple_type_mismatch;
use wdl_analysis::diagnostics::unknown_name;
use wdl_analysis::document::TASK_VAR_NAME;
use wdl_analysis::document::Task;
use wdl_analysis::eval::v1::TaskGraphBuilder;
use wdl_analysis::eval::v1::TaskGraphNode;
use wdl_analysis::types::Optional;
use wdl_analysis::types::Type;
use wdl_analysis::types::v1::task_hint_types;
use wdl_analysis::types::v1::task_requirement_types;
use wdl_ast::Ast;
use wdl_ast::AstNode;
use wdl_ast::AstToken;
use wdl_ast::Diagnostic;
use wdl_ast::Span;
use wdl_ast::SupportedVersion;
use wdl_ast::v1::CommandPart;
use wdl_ast::v1::CommandSection;
use wdl_ast::v1::Decl;
use wdl_ast::v1::RequirementsSection;
use wdl_ast::v1::RuntimeSection;
use wdl_ast::v1::StrippedCommandPart;
use wdl_ast::v1::TASK_REQUIREMENT_RETURN_CODES;
use wdl_ast::v1::TASK_REQUIREMENT_RETURN_CODES_ALIAS;
use wdl_ast::v1::TaskDefinition;
use wdl_ast::v1::TaskHintsSection;
use wdl_ast::v1::ValidationBlock;
use wdl_ast::version::V1;

use super::Evaluator;
use super::validation::evaluate_validation;
use crate::CancellationContextState;
use crate::Coercible;
use crate::CompoundValue;
use crate::ContainerImageOverrides;
use crate::ContentKind;
use crate::EngineEvent;
use crate::EvaluationContext;
use crate::EvaluationError;
use crate::EvaluationHttpClient;
use crate::EvaluationPath;
use crate::EvaluationPathKind;
use crate::EvaluationResult;
use crate::GuestPath;
use crate::HiddenValue;
use crate::HostPath;
use crate::ONE_GIBIBYTE;
use crate::Object;
use crate::Outputs;
use crate::PrimitiveValue;
use crate::TaskInputs;
use crate::TaskPostEvaluationData;
use crate::TaskPostEvaluationValue;
use crate::TaskPreEvaluationValue;
use crate::TypeNameRefValue;
use crate::Value;
use crate::backend;
use crate::backend::ExecuteTaskRequest;
use crate::backend::TaskExecutionConstraints;
use crate::backend::TaskExecutionResult;
use crate::cache::KeyRequest;
use crate::config::CallCachingMode;
use crate::config::MAX_RETRIES;
use crate::diagnostics::decl_evaluation_failed;
use crate::diagnostics::runtime_type_mismatch;
use crate::diagnostics::task_execution_failed;
use crate::diagnostics::task_localization_failed;
use crate::digest::DigestCalculator;
use crate::eval::EvaluatedTask;
use crate::eval::RetryCause;
use crate::eval::Scope;
use crate::eval::ScopeIndex;
use crate::eval::ScopeRef;
use crate::eval::TaskConstraintsSnapshot;
use crate::eval::trie::InputTrie;
use crate::path::is_broken_symlink;
use crate::path::is_file_url;
use crate::path::is_supported_url;
use crate::stdlib::download_file;
use crate::tree::SyntaxNode;
use crate::units::convert_unit_string;
use crate::v1::INPUTS_FILE;
use crate::v1::OUTPUTS_FILE;
use crate::v1::expr::ExprEvaluator;
use crate::v1::write_json_file;

pub(crate) mod hints;
pub(crate) mod requirements;

/// The maximum number of stderr lines to display in error messages.
const MAX_STDERR_LINES: usize = 10;

/// The default value for the `cpu` requirement.
pub(crate) const DEFAULT_TASK_REQUIREMENT_CPU: f64 = 1.0;
/// The default value for the `memory` requirement.
pub(crate) const DEFAULT_TASK_REQUIREMENT_MEMORY: i64 = 2 * (ONE_GIBIBYTE as i64);
/// The default value for the `max_retries` requirement.
pub(crate) const DEFAULT_TASK_REQUIREMENT_MAX_RETRIES: u64 = 0;
/// The default value for the `disks` requirement (in GiB).
pub(crate) const DEFAULT_TASK_REQUIREMENT_DISKS: f64 = 1.0;
/// The default mount point for disk requirements when none is specified.
pub(crate) const DEFAULT_DISK_MOUNT_POINT: &str = "/";
/// The default GPU count when a GPU is required but no supported hint is
/// provided.
const DEFAULT_GPU_COUNT: u64 = 1;

/// The index of a task's root scope.
const ROOT_SCOPE_INDEX: ScopeIndex = ScopeIndex::new(0);
/// The index of a task's output scope.
const OUTPUT_SCOPE_INDEX: ScopeIndex = ScopeIndex::new(1);
/// The index of the evaluation scope where the WDL 1.2 `task` variable is
/// visible.
const TASK_SCOPE_INDEX: ScopeIndex = ScopeIndex::new(2);

/// Finds a key and value from a set of keys and a lookup function.
///
/// The lookup function takes the key and returns `Some` if the value was found
/// or `None` if there was no value for the given key.
///
/// Returns the first key found along with the associated value or `None` if
/// none of the keys is associated with a value.
fn find_key_value<'a, 'b, F>(keys: &[&'a str], lookup: F) -> Option<(&'a str, &'b Value)>
where
    F: Fn(&str) -> Option<&'b Value>,
{
    keys.iter()
        .find_map(|key| lookup(key).map(|value| (*key, value)))
}

/// Coerces a requirement or hint value to the first of the given types it
/// matches or successfully coerces to.
///
/// An exact type match is preferred so that, for example, `memory: "1024"`
/// remains a `String` rather than coercing to an `Int`.
fn coerce_to_any(value: &Value, types: &[Type], context: &dyn EvaluationContext) -> Option<Value> {
    let ty = value.ty();
    if types.contains(&ty) {
        return Some(value.clone());
    }

    types
        .iter()
        .find_map(|target| value.coerce(Some(context), target).ok())
}

/// Parses an integer or byte-unit string into a byte count using the supplied
/// `error_message` formatter when conversion fails.
///
/// # Panics
///
/// Panics if the given value is not an integer or string.
fn parse_storage_value(value: &Value, error_message: impl Fn(&str) -> String) -> Result<i64> {
    if let Some(v) = value.as_integer() {
        return Ok(v);
    }

    if let Some(s) = value.as_string() {
        return convert_unit_string(s)
            .and_then(|v| v.try_into().ok())
            .with_context(|| error_message(s));
    }

    unreachable!("value should be an integer or string");
}

/// Utility function for stripping a path and ensuring the resulting remainder
/// does not escape via a parent directory reference.
///
/// The returned remainder is always cleaned.
///
/// Returns `None` if the given path is not prefixed with the given base path.
fn strip_path_prefix(path: impl AsRef<Path>, base: impl AsRef<Path>) -> Option<PathBuf> {
    let remainder = clean(path.as_ref().strip_prefix(base.as_ref()).ok()?);

    // If the cleaned remainder starts with a parent directory reference,
    // then it isn't actually prefixed
    if remainder.components().next() == Some(Component::ParentDir) {
        return None;
    }

    Some(remainder)
}

/// Utility function for normalizing [`Path`]s to use unix-style separators.
///
/// Returns `None` is the path is not UTF-8.
fn unix_path(path: impl AsRef<Path>) -> Option<String> {
    let mut components = path.as_ref().components();
    let Some(first) = components.next() else {
        return Some(String::new());
    };

    let path = first.as_os_str().to_str()?.to_string();
    components
        .map(|c| c.as_os_str().to_str())
        // Guest paths always use `/`; join components rather than
        // replacing `\`, which a Unix file name may contain
        .fold_options(path, |mut acc, component| {
            acc.push('/');
            acc.push_str(component);
            acc
        })
}

/// Utility function for stripping the path prefix of a URL given a base URL.
///
/// The returned remainder is always cleaned.
///
/// Returns `None` if the given URL is not prefixed with the given base URL.
fn strip_url_path_prefix(url: &Url, base: &Url) -> Option<String> {
    if url.scheme() == base.scheme()
        && url.authority() == base.authority()
        && url.host_str() == base.host_str()
        && url.port_or_known_default() == base.port_or_known_default()
    {
        return strip_path_prefix(url.path(), base.path())
            .map(PathBuf::into_os_string)
            .and_then(|s| s.into_string().ok());
    }

    None
}

/// Recursively computes the total size, in bytes, of the files in a
/// directory.
///
/// Symbolic links are not followed and contribute nothing to the total, so
/// links back into the inputs (or elsewhere) are not counted as space used by
/// the directory.
fn directory_size(dir: &Path) -> std::io::Result<u64> {
    let mut total = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            total += directory_size(&entry.path())?;
        } else {
            total += metadata.len();
        }
    }
    Ok(total)
}

/// Used to evaluate expressions in tasks.
struct TaskEvaluationContext<'a, 'b> {
    /// The associated evaluation state.
    state: &'a mut State<'b>,
    /// The current evaluation scope.
    scope: ScopeIndex,
    /// The task work directory.
    ///
    /// This is `None` unless the output section is being evaluated.
    work_dir: Option<&'a EvaluationPath>,
    /// The standard out value to use.
    ///
    /// This field is only available after task execution.
    stdout: Option<&'a Value>,
    /// The standard error value to use.
    ///
    /// This field is only available after task execution.
    stderr: Option<&'a Value>,
    /// Whether or not the evaluation has associated task information.
    ///
    /// This is `true` when evaluating hints sections.
    task: bool,
    /// Whether or not evaluation is occurring _after_ the task has executed.
    ///
    /// After the task has executed, we want cancellable operations to use the
    /// second cancellation token and not the first.
    post_execution: bool,
}

impl<'a, 'b> TaskEvaluationContext<'a, 'b> {
    /// Constructs a new expression evaluation context.
    pub fn new(state: &'a mut State<'b>, scope: ScopeIndex) -> Self {
        Self {
            state,
            scope,
            work_dir: None,
            stdout: None,
            stderr: None,
            task: false,
            post_execution: false,
        }
    }

    /// Sets the task's work directory to use for the evaluation context.
    pub fn with_work_dir(mut self, work_dir: &'a EvaluationPath) -> Self {
        self.work_dir = Some(work_dir);
        self
    }

    /// Sets the stdout value to use for the evaluation context.
    pub fn with_stdout(mut self, stdout: &'a Value) -> Self {
        self.stdout = Some(stdout);
        self
    }

    /// Sets the stderr value to use for the evaluation context.
    pub fn with_stderr(mut self, stderr: &'a Value) -> Self {
        self.stderr = Some(stderr);
        self
    }

    /// Marks the evaluation as having associated task information.
    ///
    /// This is used in evaluating hints sections.
    pub fn with_task(mut self) -> Self {
        self.task = true;
        self
    }

    /// Marks the evaluation as occurring _after_ the the task has executed.
    pub fn with_post_execution(mut self) -> Self {
        self.post_execution = true;
        self
    }
}

impl EvaluationContext for TaskEvaluationContext<'_, '_> {
    fn version(&self) -> SupportedVersion {
        self.state
            .document
            .version()
            .expect("document should have a version")
    }

    fn resolve_name(&self, name: &str, span: Span) -> Result<Value, Diagnostic> {
        // Check if there are any variables with this name and return if so.
        if let Some(var) = ScopeRef::new(&self.state.scopes, self.scope)
            .lookup(name)
            .cloned()
        {
            return Ok(var);
        }

        if let Some(ty) = self.state.document.get_custom_type(name) {
            return Ok(TypeNameRefValue::new(
                name,
                ty.as_custom().expect("should be custom type").clone(),
            )
            .into());
        }

        Err(unknown_name(name, span))
    }

    fn declared_type(&self, name: &str, span: Span) -> Option<Type> {
        self.state
            .document
            .find_scope_by_position(span.start())?
            .lookup(name)
            .map(|n| n.ty().clone())
    }

    fn resolve_type_name(&self, name: &str, span: Span) -> Result<Type, Diagnostic> {
        crate::resolve_type_name(self.state.document, name, span)
    }

    fn enum_choice_value(&self, enum_name: &str, choice_name: &str) -> Result<Value, Diagnostic> {
        self.state
            .evaluator
            .enum_choice_value(self.state.document, enum_name, choice_name)
    }

    fn base_dir(&self) -> &EvaluationPath {
        self.work_dir.unwrap_or(&self.state.base_dir)
    }

    fn temp_dir(&self) -> &Path {
        self.state.temp_dir
    }

    fn stdout(&self) -> Option<&Value> {
        self.stdout
    }

    fn stderr(&self) -> Option<&Value> {
        self.stderr
    }

    fn task(&self) -> Option<&Task> {
        if self.task {
            Some(self.state.task)
        } else {
            None
        }
    }

    fn http(&self) -> (&EvaluationHttpClient, &CancellationToken) {
        (
            self.state.evaluator.http_client(),
            // After the task has executed, use the second cancellation token
            // This ensures that the `output` section is evaluated even if the
            // first cancellation token has been signaled
            if self.post_execution {
                self.state.evaluator.cancellation().second()
            } else {
                self.state.evaluator.cancellation().first()
            },
        )
    }

    fn host_path(&self, path: &GuestPath) -> Option<HostPath> {
        self.state.host_path(path)
    }

    fn guest_path(&self, path: &HostPath) -> Option<GuestPath> {
        self.state.guest_path(path)
    }

    fn notify_temp_file_created(&mut self, path: &HostPath) -> Result<()> {
        self.state
            .insert_backend_input(ContentKind::TempFile, path, true)?;
        Ok(())
    }

    fn compile_regex(&self, pattern: &str) -> Result<regex::Regex, regex::Error> {
        self.state.evaluator.compile_regex(pattern)
    }
}

/// Represents the result of evaluating task sections before execution.
struct EvaluatedSections {
    /// The evaluated command.
    command: String,
    /// The evaluated requirements.
    requirements: Object,
    /// The evaluated hints.
    hints: Object,
    /// The task's execution constraints.
    constraints: TaskExecutionConstraints,
}

/// Represents a failure to evaluate the outputs of a task.
enum OutputsFailure {
    /// An output declaration failed to evaluate.
    Output(Diagnostic),
    /// The output validation block failed.
    Validation(Diagnostic),
}

/// Represents task evaluation state.
struct State<'a> {
    /// The top-level evaluator.
    evaluator: &'a Evaluator,
    /// The temp directory.
    temp_dir: &'a Path,
    /// The base directory for evaluation.
    ///
    /// This is the document's directory.
    ///
    /// When outputs are evaluated, the task's work directory is used as the
    /// base directory.
    base_dir: EvaluationPath,
    /// The document containing the workflow being evaluated.
    document: &'a Document,
    /// The task being evaluated.
    task: &'a Task,
    /// The unique name of the task's current execution attempt.
    ///
    /// The name is minted before any of the attempt's work begins so that
    /// progress can be attributed to the task before it reaches the backend,
    /// and it is the name the backend reports for the attempt.
    task_name: String,
    /// The scopes of the task being evaluated.
    ///
    /// The first scope is the root scope, the second is the output scope, and
    /// the third is the scope where the "task" variable is visible in 1.2+
    /// evaluations.
    scopes: [Scope; 3],
    /// The environment variables of the task.
    ///
    /// Environment variables do not change between retries.
    env: IndexMap<String, String>,
    /// The map of inputs to evaluated values.
    ///
    /// This is used for calculating the call cache key for the task.
    inputs: BTreeMap<String, Value>,
    /// The trie for mapping backend inputs.
    backend_inputs: InputTrie,
    /// A bi-map of host paths and guest paths.
    path_map: BiHashMap<HostPath, GuestPath>,
    /// Whether or not the first execution attempt has been announced with a
    /// `TaskInitializing` event.
    ///
    /// When a task has an input validation block, the announcement is
    /// deferred until the inputs have been successfully validated so that a
    /// task failing input validation is never associated with an attempt.
    initialized: bool,
    /// Whether or not a `TaskLocalizing` event was deferred because inputs
    /// were localized before the first attempt was announced.
    localizing_pending: bool,
}

impl<'a> State<'a> {
    /// Constructs a new task evaluation state.
    fn new(
        evaluator: &'a Evaluator,
        document: &'a Document,
        task: &'a Task,
        temp_dir: &'a Path,
        task_name: String,
    ) -> Result<Self> {
        // Tasks have a root scope (index 0), an output scope (index 1), and a
        // `task` variable scope (index 2). The output scope inherits
        // from the root scope and the task scope inherits from the
        // output scope. Inputs and private declarations are evaluated
        // into the root scope. Outputs are evaluated into the output
        // scope. The task scope is used for evaluating expressions in both
        // the command and output sections. Only the `task` variable in WDL 1.2
        // is introduced into the task scope; in previous WDL versions,
        // the task scope will not have any local names.
        let scopes = [
            Scope::default(),
            Scope::new(ROOT_SCOPE_INDEX),
            Scope::new(OUTPUT_SCOPE_INDEX),
        ];

        let backend_inputs =
            if let Some(guest_inputs_dir) = evaluator.engine().backend().guest_inputs_dir() {
                InputTrie::new_with_guest_dir(guest_inputs_dir)
            } else {
                InputTrie::new()
            };

        let document_path = document.uri();
        let base_dir = EvaluationPath::parent_of(document_path.as_str()).with_context(|| {
            format!(
                "document `{path}` does not have a parent directory",
                path = document.path()
            )
        })?;

        Ok(Self {
            evaluator,
            temp_dir,
            base_dir,
            document,
            task,
            task_name,
            scopes,
            env: Default::default(),
            inputs: Default::default(),
            backend_inputs,
            path_map: Default::default(),
            initialized: false,
            localizing_pending: false,
        })
    }

    /// Announces the first execution attempt of the task.
    ///
    /// Any `TaskLocalizing` event deferred while evaluating inputs prior to
    /// the announcement is emitted after the `TaskInitializing` event.
    fn notify_initialized(&mut self, id: &str) {
        self.evaluator
            .notify_task_initializing(id, &self.task_name, 0);
        self.initialized = true;

        if mem::take(&mut self.localizing_pending) {
            self.evaluator.notify_task_localizing(&self.task_name);
        }
    }

    /// Exports the value of an `env` declaration as an environment variable
    /// for the task's command.
    ///
    /// An optional declaration whose value is `None` leaves the variable
    /// unset.
    fn insert_env_var(&mut self, name: &str, value: &Value) {
        if value.is_none() {
            return;
        }

        let value = value
            .as_primitive()
            .expect("value should be primitive")
            .raw(Some(&TaskEvaluationContext::new(self, ROOT_SCOPE_INDEX)))
            .to_string();
        self.env.insert(name.to_string(), value);
    }

    /// Adds backend inputs to the state for any `File` or `Directory` values
    /// referenced by the given value.
    ///
    /// If the backend doesn't use containers, remote inputs are immediately
    /// localized.
    ///
    /// If the backend does use containers, remote inputs are localized during
    /// the call to `localize_inputs`.
    ///
    /// This method also ensures that a `File` or `Directory` paths exist for
    /// WDL 1.2+.
    ///
    /// For WDL 1.4+, a `File` that is a broken symbolic link is not added as a
    /// backend input because it has no content to mount. If an existing
    /// directory input contains the link, the link maps to its path within
    /// that directory; otherwise, it maps to a reserved guest path where
    /// nothing is mounted.
    async fn add_backend_inputs(
        &mut self,
        is_optional: bool,
        value: &mut Value,
        cacheable: bool,
    ) -> Result<()> {
        let allow_broken_symlinks = super::allows_broken_symlinks(self.document);

        // For WDL 1.2 documents, start by ensuring paths exist.
        // This will replace any non-existent optional paths with `None`
        if self
            .document
            .version()
            .expect("document should have a version")
            >= SupportedVersion::V1(V1::Two)
        {
            *value = value
                .resolve_paths(
                    is_optional,
                    allow_broken_symlinks,
                    self.base_dir.as_local(),
                    Some((
                        self.evaluator.http_client(),
                        self.evaluator.cancellation().first(),
                    )),
                    &|path| Ok(path.clone()),
                )
                .await?;
        }

        // Add inputs to the backend
        let mut urls = Vec::new();
        value.visit_paths(&mut |is_file, path| {
            // A broken symbolic link has no content to localize or mount, so
            // map it without adding a backend input
            if is_file && allow_broken_symlinks {
                let joined = self.base_dir.join(path.as_str())?;
                if let Some(local) = joined.as_local()
                    && is_broken_symlink(local)
                {
                    let guest_path = match self.guest_path_in_directory_input(local) {
                        Some(guest_path) => Some(guest_path),
                        None => self.backend_inputs.reserve_guest_path(local)?,
                    };

                    if let Some(guest_path) = guest_path {
                        self.path_map.insert(path.clone(), guest_path);
                    }

                    return Ok(());
                }
            }

            // Insert a backend input for the path
            if let Some(index) = self.insert_backend_input(
                if is_file {
                    ContentKind::File
                } else {
                    ContentKind::Directory
                },
                path,
                cacheable,
            )? {
                // Check to see if there's no guest path for a remote URL that
                // needs to be localized; if so, we must
                // localize it now
                if self.evaluator.engine().backend().needs_local_inputs()
                    && self.backend_inputs.as_slice()[index].guest_path().is_none()
                    && is_supported_url(path.as_str())
                    && !is_file_url(path.as_str())
                {
                    urls.push((path.clone(), index));
                }
            }

            Ok(())
        })?;

        if urls.is_empty() {
            return Ok(());
        }

        // Download any necessary files
        let mut downloads = JoinSet::new();
        for (url, index) in urls {
            let client = self.evaluator.http_client().clone();
            let token = self.evaluator.cancellation().first().clone();
            downloads.spawn(async move {
                client
                    .download(
                        &url.as_str()
                            .parse()
                            .with_context(|| format!("invalid URL `{url}`"))?,
                        &token,
                    )
                    .await
                    .with_context(|| anyhow!("failed to localize `{url}`"))
                    .map(|l| (url, l, index))
            });
        }

        // Notify that the task is transferring inputs; this path localizes
        // eagerly during input and declaration evaluation, before the
        // task's sections are evaluated. If the first attempt has not yet
        // been announced (i.e. the task's inputs are pending validation),
        // the notification is deferred until the announcement.
        if self.initialized {
            self.evaluator.notify_task_localizing(&self.task_name);
        } else {
            self.localizing_pending = true;
        }

        // Wait for the downloads to complete
        while let Some(result) = downloads.join_next().await {
            let (url, location, index) =
                result.unwrap_or_else(|e| Err(anyhow!("download task failed: {e}")))?;

            let guest_path = GuestPath::new(location.to_str().with_context(|| {
                format!(
                    "download location `{location}` is not UTF-8",
                    location = location.display()
                )
            })?);

            // Map the URL to the guest path
            self.path_map.insert(url, guest_path);

            // Finally, set the location of the input
            self.backend_inputs.as_slice_mut()[index].set_location(location);
        }

        Ok(())
    }

    /// Inserts a backend input into the state.
    ///
    /// Responsible for mapping host and guest paths.
    fn insert_backend_input(
        &mut self,
        kind: ContentKind,
        path: &HostPath,
        cacheable: bool,
    ) -> Result<Option<usize>> {
        // Insert an input for the path
        if let Some(index) = self
            .backend_inputs
            .insert(kind, path.as_str(), &self.base_dir)?
        {
            // If the input has a guest path, map it
            let input = &mut self.backend_inputs.as_slice_mut()[index];
            if let Some(guest_path) = input.guest_path() {
                self.path_map.insert(path.clone(), guest_path.clone());
            }

            input.update_cacheable(cacheable);
            return Ok(Some(index));
        }

        Ok(None)
    }

    /// Gets a host path representation of a guest path.
    ///
    /// Returns `None` if there is no host path representation of the guest
    /// path.
    fn host_path(&self, path: &GuestPath) -> Option<HostPath> {
        self.path_map.get_by_right(path).cloned().or_else(|| {
            // A direct mapping between the guest and host wasn't found, so scan
            // for a matching guest prefix
            for (host, guest) in self.path_map.iter() {
                // Check to see if the provided guest path is prefixed by this
                // entry
                if let Some(remainder) = strip_path_prefix(path, guest)
                    .map(PathBuf::into_os_string)
                    .and_then(|s| s.into_string().ok())
                {
                    // If the host is a URL, parse it and join it with the
                    // remainder
                    if is_supported_url(host.as_str()) {
                        let mut host: Url = host.as_str().parse().ok()?;

                        // Push a separator to force join to treat the path as a
                        // "directory"
                        if let Ok(mut segments) = host.path_segments_mut() {
                            segments.pop_if_empty();
                            segments.push("");
                        }

                        let mut joined = host.join(&remainder).ok()?;
                        joined.set_query(host.query());
                        return Some(HostPath::new(joined));
                    }

                    // Otherwise, join paths
                    let joined = Path::new(host.as_str()).join(remainder);
                    return Some(HostPath::new(joined.into_os_string().into_string().ok()?));
                }
            }

            None
        })
    }

    /// Gets the guest path of a local path within the most specific directory
    /// input that contains it.
    ///
    /// Unlike `guest_path`, this compares against the resolved paths of the
    /// inputs, so it also matches inputs specified as relative paths or `file`
    /// URLs.
    ///
    /// Returns `None` if no directory input with a guest path contains the
    /// path.
    fn guest_path_in_directory_input(&self, path: &Path) -> Option<GuestPath> {
        let (_, guest_path, remainder) = self
            .backend_inputs
            .as_slice()
            .iter()
            .filter(|input| input.kind() == ContentKind::Directory)
            .filter_map(|input| {
                let directory = input.path().as_local()?;
                let remainder = strip_path_prefix(path, directory)?;
                Some((
                    directory.components().count(),
                    input.guest_path()?,
                    remainder,
                ))
            })
            .max_by_key(|(len, ..)| *len)?;

        let remainder = unix_path(remainder)?;
        Some(GuestPath::new(format!("{guest_path}/{remainder}")))
    }

    /// Gets a guest path representation of a host path.
    ///
    /// Returns `None` if there is no guest path representation of the host
    /// path.
    fn guest_path(&self, path: &HostPath) -> Option<GuestPath> {
        // Check to see if the given path is a URL
        let path_url = if is_supported_url(path.as_str()) {
            path.as_str().parse::<Url>().ok()
        } else {
            None
        };

        self.path_map.get_by_left(path).cloned().or_else(|| {
            // A direct mapping between the guest and host wasn't found, so scan
            // for a matching host prefix
            for (host, guest) in self.path_map.iter() {
                // Check to see if this host path entry is a URL
                let host_url = if is_supported_url(host.as_str()) {
                    host.as_str().parse::<Url>().ok()
                } else {
                    None
                };

                match (&path_url, &host_url) {
                    (None, None) => {
                        if let Some(remainder) = strip_path_prefix(path, host)
                            && let Some(remainder) = unix_path(remainder)
                        {
                            // Note: guest paths are always Unix-style paths
                            return Some(GuestPath::new(format!("{guest}/{remainder}",)));
                        }
                    }
                    (Some(path_url), Some(host_url)) => {
                        if let Some(remainder) = strip_url_path_prefix(path_url, host_url) {
                            // Note: guest paths are always Unix-style paths
                            return Some(GuestPath::new(format!("{guest}/{remainder}",)));
                        }
                    }
                    _ => continue,
                }
            }

            None
        })
    }

    /// Evaluates a task input.
    async fn evaluate_input(
        &mut self,
        id: &str,
        decl: &Decl<SyntaxNode>,
        inputs: &TaskInputs,
    ) -> Result<(), Diagnostic> {
        let name = decl.name();
        let decl_ty = decl.ty();
        let expected_ty = crate::convert_ast_type_v1(self.document, &decl_ty)?;

        // Evaluate the input if not provided one
        let (value, span) = match inputs.get(name.text()) {
            Some(input) => {
                // A `None` value when the expected type is non-optional
                // will invoke the default expression
                if input.is_none()
                    && !expected_ty.is_optional()
                    && let Some(expr) = decl.expr()
                {
                    debug!(
                        task_id = id,
                        task_name = self.task.name(),
                        document = %self.document.uri(),
                        input_name = name.text(),
                        "evaluating input default expression"
                    );

                    let mut evaluator =
                        ExprEvaluator::new(TaskEvaluationContext::new(self, ROOT_SCOPE_INDEX));
                    (evaluator.evaluate_expr(&expr).await?, expr.span())
                } else {
                    (input.clone(), name.span())
                }
            }
            None => match decl.expr() {
                Some(expr) => {
                    debug!(
                        task_id = id,
                        task_name = self.task.name(),
                        document = %self.document.uri(),
                        input_name = name.text(),
                        "evaluating input default expression"
                    );

                    let mut evaluator =
                        ExprEvaluator::new(TaskEvaluationContext::new(self, ROOT_SCOPE_INDEX));
                    (evaluator.evaluate_expr(&expr).await?, expr.span())
                }
                _ => {
                    assert!(expected_ty.is_optional(), "type should be optional");
                    (Value::new_none(expected_ty.clone()), name.span())
                }
            },
        };

        // Coerce the value to the expected type
        let mut value = value
            .coerce(
                Some(&TaskEvaluationContext::new(self, ROOT_SCOPE_INDEX)),
                &expected_ty,
            )
            .map_err(|e| runtime_type_mismatch(e, &expected_ty, name.span(), &value.ty(), span))?;

        // Add any file or directory backend inputs
        self.add_backend_inputs(
            decl_ty.is_optional(),
            &mut value,
            self.evaluator
                .engine()
                .call_cache()
                .map(|c| !c.is_input_excluded(name.text()))
                .unwrap_or(true),
        )
        .await
        .map_err(|e| {
            decl_evaluation_failed(
                e,
                self.task.name(),
                true,
                name.text(),
                Some(Io::Input),
                name.span(),
            )
        })?;

        // Insert the name into the scope
        self.scopes[ROOT_SCOPE_INDEX.0].insert(name.text(), value.clone());
        self.inputs.insert(name.text().to_string(), value.clone());

        // Insert an environment variable, if it is one
        if decl.env().is_some() {
            self.insert_env_var(name.text(), &value);
        }

        Ok(())
    }

    /// Evaluates a task private declaration.
    async fn evaluate_decl(&mut self, id: &str, decl: &Decl<SyntaxNode>) -> Result<(), Diagnostic> {
        let name = decl.name();
        debug!(
            task_id = id,
            task_name = self.task.name(),
            document = %self.document.uri(),
            decl_name = name.text(),
            "evaluating private declaration",
        );

        let decl_ty = decl.ty();
        let ty = crate::convert_ast_type_v1(self.document, &decl_ty)?;

        let mut evaluator = ExprEvaluator::new(TaskEvaluationContext::new(self, ROOT_SCOPE_INDEX));

        let expr = decl.expr().expect("private decls should have expressions");
        let value = evaluator.evaluate_expr(&expr).await?;
        let mut value = value
            .coerce(
                Some(&TaskEvaluationContext::new(self, ROOT_SCOPE_INDEX)),
                &ty,
            )
            .map_err(|e| runtime_type_mismatch(e, &ty, name.span(), &value.ty(), expr.span()))?;

        // Add any file or directory backend inputs
        self.add_backend_inputs(decl_ty.is_optional(), &mut value, true)
            .await
            .map_err(|e| {
                decl_evaluation_failed(e, self.task.name(), true, name.text(), None, name.span())
            })?;

        self.scopes[ROOT_SCOPE_INDEX.0].insert(name.text(), value.clone());

        // Insert an environment variable, if it is one
        if decl.env().is_some() {
            self.insert_env_var(name.text(), &value);
        }

        Ok(())
    }

    /// Evaluates the runtime section.
    ///
    /// Returns both the task's hints and requirements.
    async fn evaluate_runtime_section(
        &mut self,
        id: &str,
        section: &RuntimeSection<SyntaxNode>,
        inputs: &TaskInputs,
    ) -> Result<(Object, Object), Diagnostic> {
        debug!(
            task_id = id,
            task_name = self.task.name(),
            document = %self.document.uri(),
            "evaluating runtimes section",
        );

        let mut requirements = IndexMap::new();
        let mut hints = IndexMap::new();

        let version = self
            .document
            .version()
            .expect("document should have version");

        // In WDL 1.3+, use `TASK_SCOPE_INDEX` to access the `task` variable.
        let scope_index = if version >= SupportedVersion::V1(V1::Three) {
            TASK_SCOPE_INDEX
        } else {
            ROOT_SCOPE_INDEX
        };

        for item in section.items() {
            let name = item.name();
            match inputs.requirement(name.text()) {
                Some(value) => {
                    requirements.insert(name.text().to_string(), value.clone());
                    continue;
                }
                _ => {
                    if let Some(value) = inputs.hint(name.text()) {
                        hints.insert(name.text().to_string(), value.clone());
                        continue;
                    }
                }
            }

            let mut evaluator = ExprEvaluator::new(TaskEvaluationContext::new(self, scope_index));

            let (types, requirement) = match task_requirement_types(version, name.text()) {
                Some(types) => (Some(types), true),
                None => match task_hint_types(version, name.text(), false) {
                    Some(types) => (Some(types), false),
                    None => (None, false),
                },
            };

            // Evaluate and coerce to the expected type
            let expr = item.expr();
            let mut value = evaluator.evaluate_expr(&expr).await?;
            if let Some(types) = types {
                value = coerce_to_any(
                    &value,
                    types,
                    &TaskEvaluationContext::new(self, scope_index),
                )
                .ok_or_else(|| {
                    multiple_type_mismatch(types, name.span(), &value.ty(), expr.span())
                })?;
            }

            if requirement {
                requirements.insert(name.text().to_string(), value);
            } else {
                hints.insert(name.text().to_string(), value);
            }
        }

        Ok((Object::new(requirements), Object::new(hints)))
    }

    /// Evaluates the requirements section.
    async fn evaluate_requirements_section(
        &mut self,
        id: &str,
        section: &RequirementsSection<SyntaxNode>,
        inputs: &TaskInputs,
    ) -> Result<Object, Diagnostic> {
        debug!(
            task_id = id,
            task_name = self.task.name(),
            document = %self.document.uri(),
            "evaluating requirements",
        );

        let mut requirements = IndexMap::new();

        let version = self
            .document
            .version()
            .expect("document should have version");

        // In WDL 1.3+, use `TASK_SCOPE_INDEX` to access the `task` variable.
        let scope_index = if version >= SupportedVersion::V1(V1::Three) {
            TASK_SCOPE_INDEX
        } else {
            ROOT_SCOPE_INDEX
        };

        for item in section.items() {
            let name = item.name();
            if let Some(value) = inputs.requirement(name.text()) {
                requirements.insert(name.text().to_string(), value.clone());
                continue;
            }

            let mut evaluator = ExprEvaluator::new(TaskEvaluationContext::new(self, scope_index));

            let types =
                task_requirement_types(version, name.text()).expect("requirement should be known");

            // Evaluate and coerce to the expected type
            let expr = item.expr();
            let value = evaluator.evaluate_expr(&expr).await?;
            let value = coerce_to_any(
                &value,
                types,
                &TaskEvaluationContext::new(self, scope_index),
            )
            .ok_or_else(|| multiple_type_mismatch(types, name.span(), &value.ty(), expr.span()))?;

            requirements.insert(name.text().to_string(), value);
        }

        Ok(Object::new(requirements))
    }

    /// Evaluates the hints section.
    async fn evaluate_hints_section(
        &mut self,
        id: &str,
        section: &TaskHintsSection<SyntaxNode>,
        inputs: &TaskInputs,
    ) -> Result<Object, Diagnostic> {
        debug!(
            task_id = id,
            task_name = self.task.name(),
            document = %self.document.uri(),
            "evaluating hints section",
        );

        let mut hints = IndexMap::new();

        let version = self
            .document
            .version()
            .expect("document should have version");

        // In WDL 1.3+, use `TASK_SCOPE_INDEX` to access task.attempt and
        // task.previous
        let scope_index = if version >= SupportedVersion::V1(V1::Three) {
            TASK_SCOPE_INDEX
        } else {
            ROOT_SCOPE_INDEX
        };

        for item in section.items() {
            let name = item.name();
            if let Some(value) = inputs.hint(name.text()) {
                hints.insert(name.text().to_string(), value.clone());
                continue;
            }

            let mut evaluator =
                ExprEvaluator::new(TaskEvaluationContext::new(self, scope_index).with_task());

            let value = evaluator.evaluate_hints_item(&name, &item.expr()).await?;
            hints.insert(name.text().to_string(), value);
        }

        Ok(Object::new(hints))
    }

    /// Evaluates the command of a task.
    ///
    /// Returns the evaluated command as a string.
    async fn evaluate_command(
        &mut self,
        id: &str,
        section: &CommandSection<SyntaxNode>,
    ) -> EvaluationResult<String> {
        debug!(
            task_id = id,
            task_name = self.task.name(),
            document = %self.document.uri(),
            "evaluating command section",
        );

        let document = self.document.clone();
        let mut command = String::new();
        match section.strip_whitespace() {
            Some(parts) => {
                let mut evaluator =
                    ExprEvaluator::new(TaskEvaluationContext::new(self, TASK_SCOPE_INDEX));

                for part in parts {
                    match part {
                        StrippedCommandPart::Text(t) => {
                            command.push_str(t.as_str());
                        }
                        StrippedCommandPart::Placeholder(placeholder) => {
                            evaluator
                                .evaluate_placeholder(&placeholder, &mut command)
                                .await
                                .map_err(|d| EvaluationError::new(document.clone(), d))?;
                        }
                    }
                }
            }
            _ => {
                warn!(
                    "command for task `{task}` in `{uri}` has mixed indentation; whitespace \
                     stripping was skipped",
                    task = self.task.name(),
                    uri = self.document.uri(),
                );

                let mut evaluator =
                    ExprEvaluator::new(TaskEvaluationContext::new(self, TASK_SCOPE_INDEX));

                let heredoc = section.is_heredoc();
                for part in section.parts() {
                    match part {
                        CommandPart::Text(t) => {
                            t.unescape_to(heredoc, &mut command);
                        }
                        CommandPart::Placeholder(placeholder) => {
                            evaluator
                                .evaluate_placeholder(&placeholder, &mut command)
                                .await
                                .map_err(|d| EvaluationError::new(document.clone(), d))?;
                        }
                    }
                }
            }
        }

        Ok(command)
    }

    /// Evaluates sections prior to executing the task.
    ///
    /// This method evaluates the following sections:
    ///
    /// * runtime
    /// * requirements
    /// * hints
    /// * command
    async fn evaluate_sections(
        &mut self,
        id: &str,
        definition: &TaskDefinition<SyntaxNode>,
        inputs: &TaskInputs,
        image_overrides: &ContainerImageOverrides,
        attempt: u64,
        previous_task_data: Option<Arc<TaskPostEvaluationData>>,
    ) -> EvaluationResult<EvaluatedSections> {
        let version = self.document.version();

        // Extract task metadata once to avoid walking the AST multiple times
        let task_meta = definition
            .metadata()
            .map(|s| Object::from_v1_metadata(s.items()))
            .unwrap_or_else(Object::empty);
        let task_parameter_meta = definition
            .parameter_metadata()
            .map(|s| Object::from_v1_metadata(s.items()))
            .unwrap_or_else(Object::empty);
        // Note: Sprocket does not currently support workflow-level extension
        // metadata, so `ext` is always an empty object.
        let task_ext = Object::empty();

        // In WDL 1.3+, insert a [`TaskPreEvaluation`] before evaluating the
        // requirements/hints/runtime section.
        if version >= Some(SupportedVersion::V1(V1::Three)) {
            let mut task = TaskPreEvaluationValue::new(
                self.task.name(),
                id,
                attempt.try_into().expect("attempt should fit in i64"),
                task_meta.clone(),
                task_parameter_meta.clone(),
                task_ext.clone(),
            );

            if let Some(prev_data) = &previous_task_data {
                task.set_previous(prev_data.clone());
            }

            let scope = &mut self.scopes[TASK_SCOPE_INDEX.0];
            if let Some(v) = scope.get_mut(TASK_VAR_NAME) {
                *v = HiddenValue::TaskPreEvaluation(task).into();
            } else {
                scope.insert(TASK_VAR_NAME, HiddenValue::TaskPreEvaluation(task));
            }
        }

        // Evaluate requirements and hints
        let (requirements, hints) = match definition.runtime() {
            Some(section) => self
                .evaluate_runtime_section(id, &section, inputs)
                .await
                .map_err(|d| EvaluationError::new(self.document.clone(), d))?,
            _ => (
                match definition.requirements() {
                    Some(section) => self
                        .evaluate_requirements_section(id, &section, inputs)
                        .await
                        .map_err(|d| EvaluationError::new(self.document.clone(), d))?,
                    None => Default::default(),
                },
                match definition.hints() {
                    Some(section) => self
                        .evaluate_hints_section(id, &section, inputs)
                        .await
                        .map_err(|d| EvaluationError::new(self.document.clone(), d))?,
                    None => Default::default(),
                },
            ),
        };

        // Get the execution constraints
        let constraints = self
            .evaluator
            .engine()
            .backend()
            .constraints(inputs, &requirements, image_overrides, &hints)
            .with_context(|| {
                format!(
                    "failed to get constraints for task `{task}`",
                    task = self.task.name()
                )
            })?;

        // Now that those are evaluated, insert a [`TaskPostEvaluation`] for
        // `task` which includes those calculated requirements before the
        // command/output sections are evaluated.
        if version >= Some(SupportedVersion::V1(V1::Two)) {
            let max_retries =
                requirements::max_retries(inputs, &requirements, self.evaluator.engine().config())?;
            let preemptible = hints::preemptible_value(inputs, &hints);
            let retry_on_validation_failure =
                requirements::retry_on_validation_failure(inputs, &requirements);

            let mut task = TaskPostEvaluationValue::new(
                self.task.name(),
                id,
                &constraints,
                max_retries.try_into().with_context(|| {
                    format!(
                        "the number of max retries is too large to run task `{task}`",
                        task = self.task.name()
                    )
                })?,
                preemptible,
                retry_on_validation_failure,
                attempt.try_into().with_context(|| {
                    format!(
                        "too many attempts were made to run task `{task}`",
                        task = self.task.name()
                    )
                })?,
                task_meta,
                task_parameter_meta,
                task_ext,
            );

            // In WDL 1.3+, insert the previous requirements.
            if let Some(version) = version
                && version >= SupportedVersion::V1(V1::Three)
                && let Some(prev_data) = &previous_task_data
            {
                task.set_previous(prev_data.clone());
            }

            let scope = &mut self.scopes[TASK_SCOPE_INDEX.0];
            if let Some(v) = scope.get_mut(TASK_VAR_NAME) {
                *v = HiddenValue::TaskPostEvaluation(task).into();
            } else {
                scope.insert(TASK_VAR_NAME, HiddenValue::TaskPostEvaluation(task));
            }
        }

        let command = self
            .evaluate_command(
                id,
                &definition.command().expect("must have command section"),
            )
            .await?;

        Ok(EvaluatedSections {
            command,
            requirements,
            hints,
            constraints,
        })
    }

    /// Evaluates a task output.
    async fn evaluate_output(
        &mut self,
        id: &str,
        decl: &Decl<SyntaxNode>,
        evaluated: &EvaluatedTask,
    ) -> Result<(), Diagnostic> {
        let name = decl.name();
        debug!(
            task_id = id,
            task_name = self.task.name(),
            document = %self.document.uri(),
            output_name = name.text(),
            "evaluating output",
        );

        let decl_ty = decl.ty();
        let ty = crate::convert_ast_type_v1(self.document, &decl_ty)?;
        let mut evaluator = ExprEvaluator::new(
            TaskEvaluationContext::new(self, TASK_SCOPE_INDEX)
                .with_work_dir(&evaluated.result.work_dir)
                .with_stdout(&evaluated.result.stdout)
                .with_stderr(&evaluated.result.stderr)
                .with_post_execution(),
        );

        let expr = decl.expr().expect("outputs should have expressions");
        let value = evaluator.evaluate_expr(&expr).await?;

        // Coerce the output value to the expected type
        let mut value = value
            .coerce(Some(evaluator.context()), &ty)
            .map_err(|e| runtime_type_mismatch(e, &ty, name.span(), &value.ty(), expr.span()))?;
        value = value
            .resolve_paths(
                ty.is_optional(),
                super::allows_broken_symlinks(self.document),
                self.base_dir.as_local(),
                Some((
                    self.evaluator.http_client(),
                    self.evaluator.cancellation().second(),
                )),
                &|path| {
                    // To be a valid output, the output must be one of the
                    // following:
                    // * the path to the `stdout` file
                    // * the path to the `stderr` file
                    // * a known input path
                    // * prefixed with the work directory (when the backend uses
                    //   containers)

                    // Check for a reference to the stdout/stderr files
                    if path.as_str() == evaluated.stdout().as_file().unwrap().as_str()
                        || path.as_str() == evaluated.stderr().as_file().unwrap().as_str()
                    {
                        return Ok(path.clone());
                    }

                    // Check for known input paths if this is a guest path
                    if let Some(host) = self.host_path(&path.into()) {
                        return Ok(host);
                    }

                    // Otherwise, if this is already a host path to a known
                    // input, return it
                    if self.guest_path(path).is_some() {
                        return Ok(path.clone());
                    }

                    // Join the path with the work directory.
                    let joined = evaluated.result.work_dir.join(path.as_str())?;

                    // If the backend doesn't use containers, allow the path
                    if self
                        .evaluator
                        .engine()
                        .backend()
                        .guest_inputs_dir()
                        .is_none()
                    {
                        return Ok(HostPath::new(String::try_from(joined)?));
                    }

                    // Check for work directory prefix
                    match (joined.kind(), evaluated.result.work_dir.kind()) {
                        (
                            EvaluationPathKind::Local(output),
                            EvaluationPathKind::Local(work_dir),
                        ) if strip_path_prefix(output, work_dir).is_some() => {
                            return Ok(HostPath::new(String::try_from(joined)?));
                        }
                        (
                            EvaluationPathKind::Remote(output),
                            EvaluationPathKind::Remote(work_dir),
                        ) if strip_url_path_prefix(output, work_dir).is_some() => {
                            return Ok(HostPath::new(String::try_from(joined)?));
                        }
                        _ => {
                            // The output isn't prefixed by the work directory.
                        }
                    }

                    bail!(
                        "guest path `{path}` is not an input or within the task's working \
                         directory"
                    )
                },
            )
            .await
            .map_err(|e| {
                decl_evaluation_failed(
                    e,
                    self.task.name(),
                    true,
                    name.text(),
                    Some(Io::Output),
                    name.span(),
                )
            })?;

        self.scopes[OUTPUT_SCOPE_INDEX.0].insert(name.text(), value);
        Ok(())
    }

    /// Evaluates the task's input validation block.
    async fn evaluate_input_validation(
        &mut self,
        id: &str,
        block: &ValidationBlock<SyntaxNode>,
    ) -> Result<(), Diagnostic> {
        debug!(
            task_id = id,
            task_name = self.task.name(),
            document = %self.document.uri(),
            "evaluating input validation",
        );

        let name = self.task.name().to_string();
        let mut evaluator = ExprEvaluator::new(TaskEvaluationContext::new(self, ROOT_SCOPE_INDEX));
        evaluate_validation(&mut evaluator, block, Io::Input, true, &name).await
    }

    /// Evaluates the task's output validation block.
    async fn evaluate_output_validation(
        &mut self,
        id: &str,
        block: &ValidationBlock<SyntaxNode>,
        evaluated: &EvaluatedTask,
    ) -> Result<(), Diagnostic> {
        debug!(
            task_id = id,
            task_name = self.task.name(),
            document = %self.document.uri(),
            "evaluating output validation",
        );

        let name = self.task.name().to_string();
        let mut evaluator = ExprEvaluator::new(
            TaskEvaluationContext::new(self, TASK_SCOPE_INDEX)
                .with_work_dir(&evaluated.result.work_dir)
                .with_stdout(&evaluated.result.stdout)
                .with_stderr(&evaluated.result.stderr)
                .with_post_execution(),
        );
        evaluate_validation(&mut evaluator, block, Io::Output, true, &name).await
    }

    /// Evaluates the outputs and output validation of the task for an
    /// execution attempt.
    ///
    /// The given nodes are the remaining nodes of the task's evaluation graph
    /// in topological order, which are expected to be only outputs and the
    /// output validation block.
    async fn evaluate_outputs(
        &mut self,
        id: &str,
        graph: &DiGraph<TaskGraphNode<SyntaxNode>, bool>,
        nodes: &[NodeIndex],
        evaluated: &EvaluatedTask,
    ) -> Result<(), OutputsFailure> {
        for index in nodes {
            match &graph[*index] {
                TaskGraphNode::Output(decl) => {
                    self.evaluate_output(id, decl, evaluated)
                        .await
                        .map_err(OutputsFailure::Output)?;
                }
                TaskGraphNode::OutputValidation(block) => {
                    self.evaluate_output_validation(id, block, evaluated)
                        .await
                        .map_err(OutputsFailure::Validation)?;
                }
                _ => {
                    unreachable!("only outputs should be evaluated after the command")
                }
            }
        }

        Ok(())
    }

    /// Localizes inputs for execution.
    async fn localize_inputs(&mut self, task_id: &str) -> EvaluationResult<()> {
        // If the backend needs local inputs, download them now
        if self.evaluator.engine().backend().needs_local_inputs() {
            let mut downloads = JoinSet::new();

            // Download any necessary files
            for (idx, input) in self.backend_inputs.as_slice_mut().iter_mut().enumerate() {
                if input.local_path().is_some() {
                    continue;
                }

                if let Some(url) = input.path().as_remote() {
                    let url = url.clone();
                    let client = self.evaluator.http_client().clone();
                    let token = self.evaluator.cancellation().first().clone();
                    downloads.spawn(async move {
                        client
                            .download(&url, &token)
                            .await
                            .map(|l| (idx, l))
                            .with_context(|| anyhow!("failed to localize `{url}`"))
                    });
                }
            }

            // Notify that the task is transferring inputs, but only when there
            // is something to transfer
            if !downloads.is_empty() {
                self.evaluator.notify_task_localizing(&self.task_name);
            }

            // Wait for the downloads to complete
            while let Some(result) = downloads.join_next().await {
                match result.unwrap_or_else(|e| Err(anyhow!("download task failed: {e}"))) {
                    Ok((idx, location)) => {
                        self.backend_inputs.as_slice_mut()[idx].set_location(location);
                    }
                    Err(e) => {
                        return Err(EvaluationError::new(
                            self.document.clone(),
                            task_localization_failed(e, self.task.name(), self.task.name_span()),
                        ));
                    }
                }
            }
        }

        if enabled!(Level::DEBUG) {
            for input in self.backend_inputs.as_slice() {
                match (
                    input.path().as_local().is_some(),
                    input.local_path(),
                    input.guest_path(),
                ) {
                    // Input is unmapped and either local or remote and not
                    // downloaded
                    (true, _, None) | (false, None, None) => {}
                    // Input is local and was mapped to a guest path
                    (true, _, Some(guest_path)) => {
                        debug!(
                            task_id,
                            task_name = self.task.name(),
                            document = %self.document.uri(),
                            "task input `{path}` mapped to `{guest_path}`",
                            path = input.path(),
                        );
                    }
                    // Input is remote and was downloaded to a local path
                    (false, Some(local_path), None) => {
                        debug!(
                            task_id,
                            task_name = self.task.name(),
                            document = %self.document.uri(),
                            "task input `{path}` downloaded to `{local_path}`",
                            path = input.path(),
                            local_path = local_path.display()
                        );
                    }
                    // Input is remote and was not downloaded, but mapped to a
                    // guest path
                    (false, None, Some(guest_path)) => {
                        debug!(
                            task_id,
                            task_name = self.task.name(),
                            document = %self.document.uri(),
                            "task input `{path}` mapped to `{guest_path}`",
                            path = input.path(),
                        );
                    }
                    // Input is remote and was both downloaded and mapped to a
                    // guest path
                    (false, Some(local_path), Some(guest_path)) => {
                        debug!(
                            task_id,
                            task_name = self.task.name(),
                            document = %self.document.uri(),
                            "task input `{path}` downloaded to `{local_path}` and mapped to \
                             `{guest_path}`",
                            path = input.path(),
                            local_path = local_path.display(),
                        );
                    }
                }
            }
        }

        Ok(())
    }
}

/// Represents task evaluation context provided to the task execution backend.
struct BackendTaskEvaluationContext<'a>(&'a Evaluator);

impl backend::TaskEvaluationContext for BackendTaskEvaluationContext<'_> {
    fn http_client(&self) -> &EvaluationHttpClient {
        self.0.http_client()
    }

    fn events(&self) -> &crate::Events {
        self.0.events()
    }

    fn cancellation(&self) -> &crate::CancellationContext {
        self.0.cancellation()
    }

    fn digests(&self) -> &DigestCalculator {
        self.0.digests()
    }

    fn compile_regex(&self, pattern: &str) -> Result<regex::Regex, regex::Error> {
        self.0.compile_regex(pattern)
    }
}

impl Evaluator {
    /// Evaluates the given task.
    ///
    /// If the task fails to execute as a result of an unacceptable exit code,
    /// this method returns `Ok` with the evaluated result; the evaluated task
    /// will return an error when `[EvaluatedTask::into_outputs]` is called.
    ///
    /// Otherwise, this returns `Ok` only upon a successful task execution and
    /// evaluation of all of its outputs.
    pub async fn evaluate_task(
        &self,
        document: &Document,
        task: &Task,
        inputs: TaskInputs,
        eval_root_dir: impl AsRef<Path>,
    ) -> EvaluationResult<EvaluatedTask> {
        // We cannot evaluate a document with errors
        if document.has_errors() {
            return Err(anyhow!("cannot evaluate a document with errors").into());
        }

        let result = self
            .perform_task_evaluation(document, task, inputs, eval_root_dir.as_ref(), task.name())
            .await;

        if self.cancellation().user_canceled()
            && self.cancellation().state() == CancellationContextState::Canceling
        {
            return Err(EvaluationError::Canceled);
        }

        result
    }

    /// Performs the evaluation of the given task.
    ///
    /// This method skips checking the document (and its transitive imports) for
    /// analysis errors as the check occurs at the `evaluate` entrypoint.
    pub(crate) async fn perform_task_evaluation(
        &self,
        document: &Document,
        task: &Task,
        inputs: TaskInputs,
        eval_root_dir: &Path,
        id: &str,
    ) -> EvaluationResult<EvaluatedTask> {
        inputs.validate(document, task, None).with_context(|| {
            format!(
                "failed to validate the inputs to task `{task}`",
                task = task.name()
            )
        })?;

        let ast = match document
            .root()
            .morph()
            .ast_with_version_fallback(document.config().fallback_version())
        {
            Ast::V1(ast) => ast,
            _ => {
                return Err(
                    anyhow!("task evaluation is only supported for WDL 1.x documents").into(),
                );
            }
        };

        // Find the task in the AST
        let definition = ast
            .tasks()
            .find(|t| t.name().text() == task.name())
            .expect("task should exist in the AST");

        let version = document.version().expect("document should have version");

        // Build an evaluation graph for the task
        let mut diagnostics = Diagnostics::default();
        let graph =
            TaskGraphBuilder::default().build(version, &definition, &mut diagnostics, |name| {
                document.struct_by_name(name).is_some() || document.enum_by_name(name).is_some()
            });
        assert!(
            diagnostics.is_empty(),
            "task evaluation graph should have no diagnostics"
        );

        debug!(
            task_id = id,
            task_name = task.name(),
            document = %document.uri(),
            "evaluating task"
        );

        let task_eval_root = absolute(eval_root_dir).with_context(|| {
            format!(
                "failed to determine absolute path of `{path}`",
                path = eval_root_dir.display()
            )
        })?;

        // Create the temp directory now as it may be needed for task evaluation
        let temp_dir = task_eval_root.join("tmp");
        fs::create_dir_all(&temp_dir).with_context(|| {
            format!(
                "failed to create directory `{path}`",
                path = temp_dir.display()
            )
        })?;

        // Write the inputs to the task's root directory
        write_json_file(task_eval_root.join(INPUTS_FILE), &inputs)?;

        // Mint the name for the first attempt before any of the task's work
        // begins, so that even localization performed while evaluating
        // inputs and declarations is attributable to the task.
        let mut state = State::new(self, document, task, &temp_dir, self.generate_task_name(id))?;

        // If the task has an input validation block, the announcement of the
        // first attempt is deferred until the inputs have been validated; a
        // task that fails input validation never makes an execution attempt
        let mut input_validation = graph.node_weights().find_map(|n| match n {
            TaskGraphNode::InputValidation(block) => Some(block.clone()),
            _ => None,
        });

        if input_validation.is_none() {
            state.notify_initialized(id);
        }

        let nodes = toposort(&graph, None).expect("graph should be acyclic");
        let mut current = 0;
        while current < nodes.len() {
            let node = &graph[nodes[current]];

            // The input validation block is evaluated after the inputs and
            // before the first node that is not an input; every node that is
            // not an input depends on the input validation block, so this
            // preserves the evaluation order of the graph while ensuring that
            // inputs not referenced by the block are also evaluated first
            if !matches!(
                node,
                TaskGraphNode::Input(_) | TaskGraphNode::InputValidation(_)
            ) && let Some(block) = input_validation.take()
            {
                state
                    .evaluate_input_validation(id, &block)
                    .await
                    .map_err(|d| EvaluationError::new(state.document.clone(), d))?;
                state.notify_initialized(id);
            }

            match node {
                TaskGraphNode::Input(decl) => {
                    state
                        .evaluate_input(id, decl, &inputs)
                        .await
                        .map_err(|d| EvaluationError::new(state.document.clone(), d))?;
                }
                TaskGraphNode::Decl(decl) => {
                    state
                        .evaluate_decl(id, decl)
                        .await
                        .map_err(|d| EvaluationError::new(state.document.clone(), d))?;
                }
                TaskGraphNode::Output(_) | TaskGraphNode::OutputValidation(_) => {
                    // Stop at the first output (or output validation)
                    break;
                }
                TaskGraphNode::InputValidation(_) => {
                    // Evaluated before the first node that is not an input
                }
                TaskGraphNode::Command(_)
                | TaskGraphNode::Runtime(_)
                | TaskGraphNode::Requirements(_)
                | TaskGraphNode::Hints(_) => {
                    // Skip these sections for now; they'll evaluate in the
                    // retry loop
                }
            }

            current += 1;
        }

        // Evaluate the input validation if every node was an input
        if let Some(block) = input_validation.take() {
            state
                .evaluate_input_validation(id, &block)
                .await
                .map_err(|d| EvaluationError::new(state.document.clone(), d))?;
            state.notify_initialized(id);
        }

        // Execute the task in a retry loop
        let mut cached;
        let mut attempt = 0;
        let mut preemptions = 0u64;
        let mut previous_task_data: Option<Arc<TaskPostEvaluationData>> = None;
        // Whether or not to bypass the call cache lookup; this is set when a
        // result from the call cache fails output validation so that the
        // next attempt is executed
        let mut bypass_cache = false;
        let mut evaluated = loop {
            if self.cancellation().state() != CancellationContextState::NotCanceled {
                return Err(EvaluationError::Canceled);
            }

            // Each attempt is a distinct execution with its own name; the name
            // for a retry attempt was minted when the retry was announced.
            if attempt > 0 {
                self.notify_task_initializing(id, &state.task_name, attempt);
            }

            let EvaluatedSections {
                command,
                requirements,
                hints,
                constraints,
            } = state
                .evaluate_sections(
                    id,
                    &definition,
                    &inputs,
                    self.image_overrides(),
                    attempt,
                    previous_task_data.clone(),
                )
                .await?;

            // Get the maximum number of retries, either from the task's
            // requirements or from configuration
            let max_retries =
                requirements::max_retries(&inputs, &requirements, self.engine().config())?;

            if max_retries > MAX_RETRIES {
                return Err(anyhow!(
                    "task `max_retries` requirement of {max_retries} cannot exceed {MAX_RETRIES}"
                )
                .into());
            }

            // Determine whether an output validation failure may be retried
            let retry_on_validation_failure =
                requirements::retry_on_validation_failure(&inputs, &requirements);

            // Localize the inputs now
            state.localize_inputs(id).await?;

            // Calculate the cache key
            let mut key = if let Some(cache) = self.engine().call_cache() {
                if hints::cacheable(&inputs, &hints, self.engine().config()) {
                    // The configured default container is only part of the
                    // cache key when the task has no `container` requirement of
                    // its own. When the task does specify `container`, the
                    // requirement is already covered by the `requirements`
                    // digest, so including the default here would be redundant;
                    // when it doesn't, a change to the configured default must
                    // invalidate the cache entry.
                    let container_requirement_key =
                        requirements::container_requirement(&inputs, &requirements)
                            .map(|(key, _)| key);
                    let default_container = container_requirement_key
                        .is_none()
                        .then_some(self.engine().config().task.container.as_str());
                    let request = KeyRequest {
                        document_uri: &state.document.uri(),
                        backend: self.engine().backend().name(),
                        task_name: task.name(),
                        inputs: &state.inputs,
                        command: &command,
                        containers: &constraints.sources,
                        container_requirement_key,
                        default_container,
                        shell: &self.engine().config().task.shell,
                        requirements: &requirements,
                        hints: &hints,
                        guest_inputs_dir: self.engine().backend().guest_inputs_dir(),
                        backend_inputs: state.backend_inputs.as_slice(),
                    };

                    match cache
                        .key(&request, self.digests(), self.cancellation().first())
                        .await
                    {
                        Ok(key) => {
                            debug!(
                                task_id = id,
                                task_name = state.task.name(),
                                document = %state.document.uri(),
                                "task cache key is `{key}`"
                            );
                            Some(key)
                        }
                        Err(e) => {
                            warn!(
                                task_id = id,
                                task_name = state.task.name(),
                                document = %state.document.uri(),
                                "call caching disabled due to cache key calculation failure: {e:#}"
                            );
                            None
                        }
                    }
                } else {
                    // Task wasn't cacheable, explain why.
                    match self.engine().config().task.cache {
                        CallCachingMode::Off => {
                            unreachable!("cache was used despite not being enabled")
                        }
                        CallCachingMode::On => debug!(
                            task_id = id,
                            task_name = state.task.name(),
                            document = %state.document.uri(),
                            "task is not cacheable due to `cacheable` hint being set to `false`"
                        ),
                        CallCachingMode::Explicit => debug!(
                            task_id = id,
                            task_name = state.task.name(),
                            document = %state.document.uri(),
                            "task is not cacheable due to `cacheable` hint not being explicitly \
                             set to `true`"
                        ),
                    }

                    None
                }
            } else {
                None
            };

            // Lookup the results from the cache
            cached = false;
            let result = if let Some(cache_key) = &key
                && !bypass_cache
            {
                match self
                    .engine()
                    .call_cache()
                    .expect("should have cache")
                    .get(cache_key, self.digests(), self.cancellation().first())
                    .await
                {
                    Ok(Some(results)) => {
                        info!(
                            task_id = id,
                            task_name = state.task.name(),
                            document = %state.document.uri(),
                            "task execution was skipped due to previous result being present in \
                             the call cache"
                        );

                        // Notify that we've reused a cached execution result.
                        cached = true;
                        if let Some(sender) = self.events().engine() {
                            let _ = sender.send(EngineEvent::ReusedCachedExecutionResult {
                                id: id.to_string(),
                                name: state.task_name.clone(),
                            });
                        }

                        // We're serving the results from the call cache; no
                        // need to update, so set the key to `None`
                        key = None;
                        Some(results)
                    }
                    Ok(None) => {
                        debug!(
                            task_id = id,
                            task_name = state.task.name(),
                            document = %state.document.uri(),
                            "call cache miss for key `{cache_key}`"
                        );
                        None
                    }
                    Err(e) => {
                        info!(
                            task_id = id,
                            task_name = state.task.name(),
                            document = %state.document.uri(),
                            "ignoring call cache entry: {e:#}"
                        );
                        None
                    }
                }
            } else {
                None
            };

            let result = match result {
                Some(result) => result,
                None => {
                    let mut attempt_dir = task_eval_root.clone();
                    attempt_dir.push("attempts");
                    attempt_dir.push(attempt.to_string());

                    // Notify that the attempt is being submitted for
                    // execution, along with its resolved constraints and the
                    // curated hints and retry policy that inform metrics.
                    let mut snapshot = TaskConstraintsSnapshot::new(&constraints, max_retries);
                    snapshot.preemptible = hints::preemptible(&inputs, &hints).ok();
                    snapshot.max_cpu = hints::max_cpu(&inputs, &hints);
                    snapshot.max_memory = hints::max_memory(&inputs, &hints).ok().flatten();
                    self.notify_task_executing(&state.task_name, snapshot);

                    match self
                        .engine()
                        .backend()
                        .execute(&ExecuteTaskRequest {
                            context: &BackendTaskEvaluationContext(self),
                            name: &state.task_name,
                            command: &command,
                            inputs: &inputs,
                            backend_inputs: state.backend_inputs.as_slice(),
                            requirements: &requirements,
                            hints: &hints,
                            env: &state.env,
                            constraints: &constraints,
                            base_dir: &state.base_dir,
                            attempt_dir: &attempt_dir,
                            temp_dir: &temp_dir,
                            preemptions,
                        })
                        .await
                    {
                        Ok(None) => return Err(EvaluationError::Canceled),
                        Ok(Some(result)) => {
                            preemptions = preemptions.saturating_add(result.preemptions);
                            result
                        }
                        Err(e) => {
                            return Err(EvaluationError::new(
                                state.document.clone(),
                                task_execution_failed(&e, task.name(), id, task.name_span()),
                            ));
                        }
                    }
                }
            };

            // Report the disk space used by the attempt's work directory when
            // it is on a local file system. This is best-effort and skipped
            // for cached results.
            if !cached && let Some(work_dir) = result.work_dir.as_local() {
                let work_dir = work_dir.to_path_buf();
                match tokio::task::spawn_blocking(move || directory_size(&work_dir)).await {
                    Ok(Ok(disk_used)) => {
                        self.notify_task_disk_usage(&state.task_name, disk_used);
                    }
                    Ok(Err(e)) => {
                        debug!(
                            "failed to measure work directory size for task `{name}`: {e:#}",
                            name = state.task.name()
                        );
                    }
                    Err(e) => {
                        debug!(
                            "failed to measure work directory size for task `{name}`: {e:#}",
                            name = state.task.name()
                        );
                    }
                }
            }

            // Update the task variable for the execution result
            if version >= SupportedVersion::V1(V1::Two) {
                let task = state.scopes[TASK_SCOPE_INDEX.0]
                    .get_mut(TASK_VAR_NAME)
                    .expect("task variable should exist in scope for WDL v1.2+")
                    .as_task_post_evaluation_mut()
                    .expect("task should be a post evaluation task at this point");

                task.set_attempt(attempt.try_into().with_context(|| {
                    format!(
                        "too many attempts were made to run task `{task}`",
                        task = state.task.name()
                    )
                })?);
                if let Some(image) = &result.image {
                    task.set_container(image.to_string());
                }
                task.set_return_code(result.exit_code);
            }

            // If the task failed its execution, handle retrying
            if Self::did_task_fail(&requirements, result.exit_code) {
                // Too many retries, break out with the errored evaluated task
                if attempt >= max_retries {
                    let error = self.task_failure_error(&state, id, &result).await;
                    break EvaluatedTask::new(cached, result, Some(error));
                }

                self.transition_to_retry(
                    &mut state,
                    id,
                    &result,
                    RetryCause::UnacceptableExitCode {
                        code: result.exit_code,
                    },
                    &mut attempt,
                    &mut previous_task_data,
                );
                continue;
            }

            // Remap any guest symbolic links to the corresponding host paths
            // This must occur *before* we put the result in the cache to ensure
            // consistent work directory digesting
            if !cached && let Err(e) = self.remap_links(&state, &result.work_dir) {
                return Err(EvaluationError::new(
                    state.document.clone(),
                    task_execution_failed(&e, state.task.name(), id, state.task.name_span()),
                ));
            }

            // Evaluate the outputs and output validation for the attempt
            let evaluated = EvaluatedTask::new(cached, result, None);
            let outcome = state
                .evaluate_outputs(id, &graph, &nodes[current..], &evaluated)
                .await;

            // Update the cache entry if we have a key and the result didn't
            // fail output validation; a result that failed output validation
            // must never be cached
            if let Some(key) = key
                && !matches!(outcome, Err(OutputsFailure::Validation(_)))
            {
                match self
                    .engine()
                    .call_cache()
                    .expect("should have cache")
                    .put(
                        key,
                        &evaluated.result,
                        self.digests(),
                        self.cancellation().second(),
                    )
                    .await
                {
                    Ok(key) => {
                        debug!(
                            task_id = id,
                            task_name = state.task.name(),
                            document = %state.document.uri(),
                            "updated call cache entry for key `{key}`"
                        );
                    }
                    Err(e) => {
                        warn!(
                            "failed to update call cache entry for task `{name}` (task id \
                             `{id}`): cache entry has been discarded: {e:#}",
                            name = task.name()
                        );
                    }
                }
            }

            match outcome {
                Ok(()) => {
                    // Task execution succeeded, break out of the retry loop
                    break evaluated;
                }
                Err(OutputsFailure::Output(diagnostic)) => {
                    // Output evaluation errors are not retried
                    return Err(EvaluationError::new(state.document.clone(), diagnostic));
                }
                Err(OutputsFailure::Validation(diagnostic)) => {
                    // Fail with the validation error if retrying on
                    // validation failure is disabled or there are too many
                    // retries
                    if !retry_on_validation_failure || attempt >= max_retries {
                        return Err(EvaluationError::new(state.document.clone(), diagnostic));
                    }

                    info!(
                        task_id = id,
                        task_name = state.task.name(),
                        document = %state.document.uri(),
                        "{message}",
                        message = diagnostic.message()
                    );

                    // A cached result that failed output validation would
                    // fail again if served from the cache, so execute the
                    // task for any subsequent attempt
                    if evaluated.cached {
                        bypass_cache = true;
                    }

                    // Recreate the output scope for the next attempt; note
                    // that the scope must remain linked to the root scope
                    state.scopes[OUTPUT_SCOPE_INDEX.0] = Scope::new(ROOT_SCOPE_INDEX);

                    self.transition_to_retry(
                        &mut state,
                        id,
                        &evaluated.result,
                        RetryCause::OutputValidationFailed,
                        &mut attempt,
                        &mut previous_task_data,
                    );
                    continue;
                }
            }
        };

        // Expose the outputs if the task executed successfully
        if !evaluated.failed() {
            // Take the output scope and return it in declaration sort order
            let mut outputs: Outputs = mem::take(&mut state.scopes[OUTPUT_SCOPE_INDEX.0]).into();
            if let Some(section) = definition.output() {
                let indexes: HashMap<_, _> = section
                    .declarations()
                    .enumerate()
                    .map(|(i, d)| (d.name().hashable(), i))
                    .collect();
                outputs.sort_by(move |a, b| indexes[a].cmp(&indexes[b]))
            }

            // Write the outputs to the task's root directory
            write_json_file(task_eval_root.join(OUTPUTS_FILE), &outputs)?;

            // Finally, associate the outputs with the evaluated task
            evaluated.outputs = outputs;
        }

        Ok(evaluated)
    }

    /// Transitions the task's evaluation state to the next execution attempt.
    ///
    /// This snapshots the `task` variable of the failed attempt for use as
    /// `task.previous`, mints the name of the next attempt, and notifies that
    /// the task is being retried.
    #[allow(clippy::too_many_arguments)]
    fn transition_to_retry(
        &self,
        state: &mut State<'_>,
        id: &str,
        result: &TaskExecutionResult,
        cause: RetryCause,
        attempt: &mut u64,
        previous_task_data: &mut Option<Arc<TaskPostEvaluationData>>,
    ) {
        *attempt += 1;

        if let Some(task) = state.scopes[TASK_SCOPE_INDEX.0].names.get(TASK_VAR_NAME) {
            // SAFETY: task variable should always be TaskPostEvaluation
            // at this point
            let task = task.as_task_post_evaluation().unwrap();
            *previous_task_data = Some(task.data().clone());
        }

        // Mint the next attempt's name now so that the retry
        // announcement can link the failed attempt to its successor;
        // the `TaskInitializing` event at the top of the retry loop
        // announces the new attempt under this name.
        let prior_name = result
            .execution_name_override
            .as_deref()
            .unwrap_or(&state.task_name);
        let next_name = self.generate_task_name(id);
        self.notify_task_retrying(prior_name, &next_name, cause);
        state.task_name = next_name;

        info!(
            "retrying execution of task `{name}` (retry {attempt})",
            name = state.task.name()
        );
    }

    /// Determines if the task failed based on its requirements and exit code.
    fn did_task_fail(requirements: &Object, exit_code: i32) -> bool {
        if let Some(return_codes) = requirements
            .get(TASK_REQUIREMENT_RETURN_CODES)
            .or_else(|| requirements.get(TASK_REQUIREMENT_RETURN_CODES_ALIAS))
        {
            match return_codes {
                Value::Primitive(PrimitiveValue::String(s)) => s.as_ref() != "*",
                Value::Primitive(PrimitiveValue::Integer(ok)) => {
                    exit_code != i32::try_from(*ok).unwrap_or_default()
                }
                Value::Compound(CompoundValue::Array(codes)) => !codes.as_slice().iter().any(|v| {
                    v.as_integer()
                        .map(|i| i32::try_from(i).unwrap_or_default() == exit_code)
                        .unwrap_or(false)
                }),
                _ => unreachable!("unexpected return codes value"),
            }
        } else {
            exit_code != 0
        }
    }

    /// Remaps any symbolic links in a local working directory that may
    /// reference guest paths to the corresponding host paths.
    ///
    /// The link must be to a known input or an entry in the work directory
    /// tree, otherwise an error is returned.
    fn remap_links(&self, state: &State<'_>, work_dir: &EvaluationPath) -> Result<()> {
        // Don't remap links for backends that don't use guest paths
        if self.engine().backend().guest_inputs_dir().is_none() {
            return Ok(());
        }

        // Only remap for local work directories
        let Some(work_dir) = work_dir.as_local() else {
            return Ok(());
        };

        // Recursively walk the work directory and remap any symbolic links
        for entry in WalkDir::new(work_dir).follow_links(false) {
            let entry = entry.with_context(|| {
                format!("failed to read directory `{dir}`", dir = work_dir.display())
            })?;

            // Ignore non-links
            if !entry.path_is_symlink() {
                continue;
            }

            // Get the link's path
            let path = entry.path();
            let link_path = read_link(path)
                .with_context(|| format!("failed to read link `{path}`", path = path.display()))?;

            let symlink_guest_path = clean(work_dir.join(&link_path));

            // If the link's path is relative to the work directory, skip it
            if symlink_guest_path.starts_with(work_dir) {
                continue;
            }

            // Find the most specific known guest path that starts the given
            // guest path, as a broken link input may be mapped within a
            // directory input; if there isn't one, it's an error
            let Some(guest) = state
                .path_map
                .right_values()
                .filter(|p| symlink_guest_path.starts_with(p))
                .max_by_key(|p| p.as_ref().components().count())
            else {
                bail!(
                    "`{path}` links to guest path `{link_path}` but it is not to a task input or \
                     inside of the task's work directory",
                    path = path.display(),
                    link_path = link_path.display()
                );
            };

            // Get the corresponding host path (lookup can't fail)
            let host = state.path_map.get_by_right(guest).unwrap();

            // Check for a host path that is a URL and use the localized path
            // instead
            let base_host_path = if self.engine().backend().needs_local_inputs()
                && is_supported_url(host.as_str())
            {
                state
                    .backend_inputs
                    .as_slice()
                    .iter()
                    .find_map(|i| {
                        let url = i.path().as_remote()?.as_str();
                        let host = host.as_str();

                        // Normalize any trailing slash
                        if url.strip_suffix('/').unwrap_or(url)
                            == host.strip_suffix('/').unwrap_or(host)
                        {
                            Some(i.local_path()?)
                        } else {
                            None
                        }
                    })
                    .with_context(|| {
                        format!(
                            "cannot remap symbolic link for guest path `{guest}` because a \
                             localized path for URL `{host}` was not found"
                        )
                    })?
            } else {
                host.as_ref()
            };

            // Translate the guest path to the corresponding host path
            let symlink_host_path: Cow<'_, Path> = if let Ok(stripped) =
                symlink_guest_path.strip_prefix(guest)
                && !stripped.as_os_str().is_empty()
            {
                Cow::Owned(base_host_path.join(stripped))
            } else {
                Cow::Borrowed(base_host_path)
            };

            // Remove the existing link
            remove_file(path).with_context(|| {
                format!(
                    "failed to remove symbolic link `{path}`",
                    path = path.display()
                )
            })?;

            // Recreate the link using the host path
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&symlink_host_path, path).with_context(|| {
                    format!(
                        "failed to create symlink `{path}` to `{symlink_path}`",
                        path = path.display(),
                        symlink_path = symlink_host_path.display()
                    )
                })?;
            }
            #[cfg(windows)]
            {
                if symlink_host_path.is_dir() {
                    std::os::windows::fs::symlink_dir(&symlink_host_path, path).with_context(
                        || {
                            format!(
                                "failed to create directory symlink `{path}` to `{symlink_path}`",
                                path = path.display(),
                                symlink_path = symlink_host_path.display()
                            )
                        },
                    )?;
                } else {
                    std::os::windows::fs::symlink_file(&symlink_host_path, path).with_context(
                        || {
                            format!(
                                "failed to create file symlink `{path}` to `{symlink_path}`",
                                path = path.display(),
                                symlink_path = symlink_host_path.display()
                            )
                        },
                    )?;
                }
            }
        }

        Ok(())
    }

    /// Creates a task failure error for the given execution result.
    async fn task_failure_error(
        &self,
        state: &State<'_>,
        id: &str,
        result: &TaskExecutionResult,
    ) -> EvaluationError {
        // Read the last `MAX_STDERR_LINES` number of lines from stderr
        // If there's a problem reading stderr, don't output it
        let stderr = download_file(
            self.http_client(),
            &result.work_dir,
            result.stderr.as_file().unwrap(),
            self.cancellation().second(),
        )
        .await
        .ok()
        .and_then(|l| {
            fs::File::open(l).ok().map(|f| {
                // Buffer the last N number of lines
                let reader = RevBufReader::new(f);
                let lines: Vec<_> = reader
                    .lines()
                    .take(MAX_STDERR_LINES)
                    .map_while(|l| l.ok())
                    .collect();

                // Iterate the lines in reverse order as we read them in reverse
                lines
                    .iter()
                    .rev()
                    .format_with("\n", |l, f| f(&format_args!("  {l}")))
                    .to_string()
            })
        })
        .unwrap_or_default();

        let error = anyhow!(
            "process terminated with exit code {code}: see `{stdout_path}` and `{stderr_path}` \
             for task output{header}{stderr}{trailer}",
            code = result.exit_code,
            stdout_path = result.stdout.as_file().expect("must be file"),
            stderr_path = result.stderr.as_file().expect("must be file"),
            header = if stderr.is_empty() {
                Cow::Borrowed("")
            } else {
                format!("\n\ntask stderr output (last {MAX_STDERR_LINES} lines):\n\n").into()
            },
            trailer = if stderr.is_empty() { "" } else { "\n" }
        );

        EvaluationError::new(
            state.document.clone(),
            task_execution_failed(&error, state.task.name(), id, state.task.name_span()),
        )
    }
}

#[cfg(all(test, not(docker_tests_disabled)))]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    use anyhow::Result;
    use crankshaft::events::Event;
    use futures::FutureExt;
    use futures::future::BoxFuture;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;
    use tempfile::tempdir;
    use tracing_test::traced_test;
    use wdl_analysis::Analyzer;
    use wdl_analysis::Config as AnalysisConfig;
    use wdl_analysis::DiagnosticsConfig;

    use crate::CancellationContext;
    use crate::CancellationContextState;
    use crate::ContainerImageOverrides;
    use crate::Engine;
    use crate::EngineEvent;
    use crate::EvaluationPath;
    use crate::EvaluationResult;
    use crate::Events;
    use crate::ImageDigests;
    use crate::ImageSource;
    use crate::Object;
    #[cfg(unix)]
    use crate::Outputs;
    use crate::PrimitiveValue;
    use crate::RetryCause;
    use crate::TaskInputs;
    use crate::backend::ExecuteTaskRequest;
    use crate::backend::TaskExecutionBackend;
    use crate::backend::TaskExecutionConstraints;
    use crate::backend::TaskExecutionResult;
    use crate::config::CallCachingMode;
    use crate::config::Config;
    use crate::config::DockerBackendConfig;
    use crate::config::FailureMode;
    use crate::config::LocalBackendConfig;
    use crate::config::RetryConfig;
    use crate::eval::EvaluatedTask;
    use crate::http::tests::NotImplementedHttpClient;
    use crate::resubmit_task_name;

    struct ScriptedRenamingBackend {
        executions: AtomicUsize,
    }

    impl ScriptedRenamingBackend {
        fn new() -> Self {
            Self {
                executions: AtomicUsize::new(0),
            }
        }
    }

    impl TaskExecutionBackend for ScriptedRenamingBackend {
        fn name(&self) -> &'static str {
            "scripted-renaming"
        }

        fn constraints(
            &self,
            _inputs: &TaskInputs,
            _requirements: &Object,
            _image_overrides: &ContainerImageOverrides,
            _hints: &Object,
        ) -> Result<TaskExecutionConstraints> {
            Ok(TaskExecutionConstraints {
                sources: Vec::new(),
                cpu: 1.0,
                memory: 1024 * 1024,
                gpu: Vec::new(),
                fpga: Vec::new(),
                disks: Default::default(),
            })
        }

        fn execute<'a>(
            &'a self,
            request: &'a ExecuteTaskRequest<'a>,
        ) -> BoxFuture<'a, Result<Option<TaskExecutionResult>>> {
            async move {
                let execution = self.executions.fetch_add(1, Ordering::SeqCst);
                let work_dir = request.work_dir();
                let stdout = request.stdout_path();
                let stderr = request.stderr_path();
                fs::create_dir_all(&work_dir)?;
                fs::write(&stdout, "")?;
                fs::write(&stderr, "")?;

                let (execution_name_override, exit_code) = if execution == 0 {
                    let next_name = resubmit_task_name(request.name, 1);
                    if let Some(sender) = request.context.events().engine() {
                        let _ = sender.send(EngineEvent::TaskRetrying {
                            prior_name: request.name.to_string(),
                            next_name: next_name.clone(),
                            cause: RetryCause::Preempted,
                        });
                    }

                    (Some(next_name), 1)
                } else {
                    (None, 0)
                };

                Ok(Some(TaskExecutionResult {
                    execution_name_override,
                    image: None,
                    exit_code,
                    work_dir: EvaluationPath::from_local_path(work_dir),
                    stdout: PrimitiveValue::new_file(
                        stdout
                            .into_os_string()
                            .into_string()
                            .expect("path should be UTF-8"),
                    )
                    .into(),
                    stderr: PrimitiveValue::new_file(
                        stderr
                            .into_os_string()
                            .into_string()
                            .expect("path should be UTF-8"),
                    )
                    .into(),
                    preemptions: 0,
                }))
            }
            .boxed()
        }
    }

    /// Creates a configuration for testing with the given mode and root test
    /// directory.
    fn create_config(mode: CallCachingMode, root_dir: &Path) -> Config {
        let mut config = Config::default();
        config.task.cache = mode;
        config.task.cache_dir = root_dir.join("cache");
        config
            .backends
            .insert("default".into(), DockerBackendConfig::default().into());
        config
    }

    /// Evaluates a simple task and collects its engine events.
    async fn evaluate_task_with_events(
        config: Config,
        root_dir: &Path,
        source: &str,
    ) -> (EvaluatedTask, Vec<EngineEvent>) {
        let engine = Engine::new(config).await.unwrap();
        evaluate_task_with_engine(engine, root_dir, source).await
    }

    /// Evaluates a simple task with the given engine and collects its events.
    async fn evaluate_task_with_engine(
        engine: Engine,
        root_dir: &Path,
        source: &str,
    ) -> (EvaluatedTask, Vec<EngineEvent>) {
        let (evaluated, events) = try_evaluate_task_with_engine(engine, root_dir, source).await;
        (evaluated.unwrap(), events)
    }

    /// Evaluates a simple task that may fail evaluation and collects its
    /// events.
    async fn try_evaluate_task_with_events(
        config: Config,
        root_dir: &Path,
        source: &str,
    ) -> (EvaluationResult<EvaluatedTask>, Vec<EngineEvent>) {
        let engine = Engine::new(config).await.unwrap();
        try_evaluate_task_with_engine(engine, root_dir, source).await
    }

    /// Evaluates a simple task that may fail evaluation with the given engine
    /// and collects its events.
    async fn try_evaluate_task_with_engine(
        engine: Engine,
        root_dir: &Path,
        source: &str,
    ) -> (EvaluationResult<EvaluatedTask>, Vec<EngineEvent>) {
        try_evaluate_task_with_engine_and_overrides(
            engine,
            root_dir,
            source,
            ContainerImageOverrides::default(),
        )
        .await
    }

    /// Evaluates a simple task that may fail evaluation with the given engine
    /// and container image overrides and collects its events.
    async fn try_evaluate_task_with_engine_and_overrides(
        engine: Engine,
        root_dir: &Path,
        source: &str,
        image_overrides: ContainerImageOverrides,
    ) -> (EvaluationResult<EvaluatedTask>, Vec<EngineEvent>) {
        fs::write(root_dir.join("source.wdl"), source).expect("failed to write WDL source file");

        // Analyze the source file
        let analyzer = Analyzer::new(
            AnalysisConfig::default().with_diagnostics_config(DiagnosticsConfig::except_all()),
            |(), _, _, _| async {},
        );
        analyzer
            .add_directory(root_dir)
            .await
            .expect("failed to add directory");
        let results = analyzer
            .analyze(())
            .await
            .expect("failed to analyze document");
        assert_eq!(results.len(), 1, "expected only one result");
        let document = results.first().expect("should have result").document();
        let events = Events::default().with_engine(100);
        let mut receiver = events.subscribe_engine().unwrap();
        let evaluator =
            engine.create_v1_evaluator(events, CancellationContext::default(), image_overrides);
        let runs_dir = root_dir.join("runs");
        let evaluated = evaluator
            .evaluate_task(
                document,
                document
                    .local_task_by_name("test")
                    .expect("should have task"),
                TaskInputs::default(),
                &runs_dir,
            )
            .await;

        let mut received = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            received.push(event);
        }

        (evaluated, received)
    }

    /// Helper for evaluating a simple task with the given call cache mode.
    async fn evaluate_task(config: Config, root_dir: &Path, source: &str) -> EvaluatedTask {
        evaluate_task_with_events(config, root_dir, source).await.0
    }

    #[tokio::test]
    async fn execution_snapshots_capture_the_effective_retry_limit() {
        for (case, retries, requirements, expected) in [
            ("default", RetryConfig::default(), "", vec![0]),
            ("configuration fallback", 3.into(), "", vec![3, 3, 3, 3]),
            (
                "requirement override",
                3.into(),
                "requirements { max_retries: 1 }",
                vec![1, 1],
            ),
            (
                "disabled retries",
                RetryConfig::Disabled,
                "requirements { max_retries: 3 }",
                vec![0],
            ),
        ] {
            let source = format!(
                r#"
version 1.2

task test {{
    command <<<exit 1>>>
    {requirements}
}}
"#
            );
            let root_dir = tempdir().expect("failed to create temporary directory");
            let mut config = Config::local();
            config.task.retries = retries;

            let (evaluated, events) =
                evaluate_task_with_events(config, root_dir.path(), &source).await;
            assert!(evaluated.failed(), "{case}");

            let retry_limits = events
                .iter()
                .filter_map(|event| match event {
                    EngineEvent::TaskExecuting { constraints, .. } => Some(constraints.max_retries),
                    _ => None,
                })
                .collect::<Vec<u64>>();
            assert_eq!(retry_limits, expected, "{case}");
        }
    }

    #[tokio::test]
    async fn retry_events_link_each_execution_attempt_in_order() {
        const SOURCE: &str = r#"
version 1.2

task test {
    command <<<exit 1>>>

    requirements {
        max_retries: 1
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let mut config = Config::default();
        config
            .backends
            .insert("default".into(), LocalBackendConfig::default().into());

        let (evaluated, events) = evaluate_task_with_events(config, root_dir.path(), SOURCE).await;
        assert!(evaluated.failed());
        assert_eq!(evaluated.exit_code(), 1);

        let relevant = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    EngineEvent::TaskInitializing { .. }
                        | EngineEvent::TaskExecuting { .. }
                        | EngineEvent::TaskRetrying { .. }
                )
            })
            .collect::<Vec<_>>();

        let [
            EngineEvent::TaskInitializing {
                name: first_attempt,
                attempt: 0,
                ..
            },
            EngineEvent::TaskExecuting {
                name: first_execution,
                ..
            },
            EngineEvent::TaskRetrying {
                prior_name,
                next_name,
                cause,
            },
            EngineEvent::TaskInitializing {
                name: second_attempt,
                attempt: 1,
                ..
            },
            EngineEvent::TaskExecuting {
                name: second_execution,
                ..
            },
        ] = relevant.as_slice()
        else {
            panic!("unexpected execution event sequence");
        };

        assert_eq!(first_attempt, first_execution);
        assert_eq!(first_attempt, prior_name);
        assert_eq!(second_attempt, next_name);
        assert_eq!(second_attempt, second_execution);
        assert_ne!(first_attempt, second_attempt);
        assert_eq!(*cause, RetryCause::UnacceptableExitCode { code: 1 });
    }

    #[tokio::test]
    async fn renamed_execution_is_the_predecessor_of_an_evaluator_retry() {
        const SOURCE: &str = r#"
version 1.2

task test {
    command <<<exit 1>>>

    requirements {
        max_retries: 1
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let engine = Engine::new_with_backend(
            Config::local(),
            NotImplementedHttpClient,
            Box::new(ScriptedRenamingBackend::new()),
        )
        .await
        .unwrap();

        let (evaluated, events) = evaluate_task_with_engine(engine, root_dir.path(), SOURCE).await;
        assert!(!evaluated.failed());
        assert_eq!(evaluated.exit_code(), 0);

        let relevant = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    EngineEvent::TaskInitializing { .. }
                        | EngineEvent::TaskExecuting { .. }
                        | EngineEvent::TaskRetrying { .. }
                )
            })
            .collect::<Vec<_>>();

        let [
            EngineEvent::TaskInitializing {
                name: base,
                attempt: 0,
                ..
            },
            EngineEvent::TaskExecuting {
                name: base_execution,
                ..
            },
            EngineEvent::TaskRetrying {
                prior_name: preempted,
                next_name: resubmitted,
                cause: RetryCause::Preempted,
            },
            EngineEvent::TaskRetrying {
                prior_name: unacceptable,
                next_name: fresh,
                cause: RetryCause::UnacceptableExitCode { code: 1 },
            },
            EngineEvent::TaskInitializing {
                name: fresh_initializing,
                attempt: 1,
                ..
            },
            EngineEvent::TaskExecuting {
                name: fresh_execution,
                ..
            },
        ] = relevant.as_slice()
        else {
            panic!("unexpected execution event sequence");
        };

        assert_eq!(base, base_execution);
        assert_eq!(base, preempted);
        assert_eq!(resubmitted, &resubmit_task_name(base, 1));
        assert_eq!(resubmitted, unacceptable);
        assert_eq!(fresh, fresh_initializing);
        assert_eq!(fresh, fresh_execution);
        assert_ne!(fresh, base);
        assert_ne!(fresh, resubmitted);
    }

    #[tokio::test]
    async fn cached_execution_does_not_emit_task_executing() {
        const SOURCE: &str = r#"
version 1.2

task test {
    command <<<echo "cached">>>

    output {
        String out = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let mut config = Config::default();
        config.task.cache = CallCachingMode::On;
        config.task.cache_dir = root_dir.path().join("cache");
        config
            .backends
            .insert("default".into(), LocalBackendConfig::default().into());

        let (first, _) = evaluate_task_with_events(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!first.cached());

        let (second, second_events) =
            evaluate_task_with_events(config, root_dir.path(), SOURCE).await;
        assert!(second.cached());
        assert!(
            second_events
                .iter()
                .any(|event| matches!(event, EngineEvent::TaskInitializing { .. }))
        );
        assert!(
            second_events
                .iter()
                .any(|event| matches!(event, EngineEvent::ReusedCachedExecutionResult { .. }))
        );
        assert!(
            !second_events
                .iter()
                .any(|event| matches!(event, EngineEvent::TaskExecuting { .. }))
        );
    }

    /// Creates a configuration using the local backend.
    fn local_config(root_dir: &Path, mode: CallCachingMode) -> Config {
        let mut config = Config::default();
        config.task.cache = mode;
        config.task.cache_dir = root_dir.join("cache");
        config
            .backends
            .insert("default".into(), LocalBackendConfig::default().into());
        config
    }

    /// Filters the given events to those relevant to execution attempts.
    fn attempt_events(events: &[EngineEvent]) -> Vec<&EngineEvent> {
        events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    EngineEvent::TaskInitializing { .. }
                        | EngineEvent::TaskLocalizing { .. }
                        | EngineEvent::TaskExecuting { .. }
                        | EngineEvent::TaskRetrying { .. }
                        | EngineEvent::ReusedCachedExecutionResult { .. }
                )
            })
            .collect()
    }

    /// Gets the evaluation error message of the given result.
    fn error_message(result: EvaluationResult<EvaluatedTask>) -> String {
        match result {
            Ok(_) => panic!("expected task evaluation to fail"),
            Err(crate::EvaluationError::Source(e)) => e.diagnostic.message().to_string(),
            Err(e) => panic!("unexpected evaluation error: {e}", e = e.to_string()),
        }
    }

    #[tokio::test]
    async fn input_validation_failure_makes_no_attempt() {
        const SOURCE: &str = r#"
version 1.4

task test {
    input {
        Int minimum = 5
        Int value = 1

        validation {
            value >= minimum: "value ~{value} must be at least ~{minimum}",
            false: "always fails",
        }
    }

    Int quotient = 1 / 0

    command <<<touch ran>>>

    requirements {
        max_retries: 3
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::Off);
        let (result, events) = try_evaluate_task_with_events(config, root_dir.path(), SOURCE).await;
        assert_eq!(
            error_message(result),
            "input validation failed for task `test`:\n  - value 1 must be at least 5\n  - always \
             fails"
        );

        // No attempt should have been announced, localized, or executed
        assert!(
            attempt_events(&events).is_empty(),
            "unexpected attempt events: {events:?}"
        );
        assert!(!root_dir.path().join("runs").join("attempts").exists());
    }

    #[tokio::test]
    async fn input_validation_success_announces_attempt_before_execution() {
        const SOURCE: &str = r#"
version 1.4

task test {
    input {
        Int value = 1

        validation {
            value > 0: "value must be positive",
        }
    }

    command <<<echo ~{value}>>>

    output {
        Int out = read_int(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::Off);
        let (evaluated, events) = evaluate_task_with_events(config, root_dir.path(), SOURCE).await;
        assert!(!evaluated.failed());
        assert_eq!(evaluated.outputs.get("out").unwrap().as_integer(), Some(1));

        let [
            EngineEvent::TaskInitializing {
                name: initializing,
                attempt: 0,
                ..
            },
            EngineEvent::TaskExecuting {
                name: executing, ..
            },
        ] = attempt_events(&events).as_slice()
        else {
            panic!("unexpected execution event sequence: {events:?}");
        };
        assert_eq!(initializing, executing);
    }

    #[tokio::test]
    async fn output_validation_failure_is_retried() {
        const SOURCE: &str = r#"
version 1.4

task test {
    input {
        Int expected = 1
    }

    command <<<echo "attempt ~{task.attempt}">>>

    requirements {
        max_retries: 3
    }

    output {
        Int attempt = task.attempt
        Int expected_attempt = expected
        Float? previous_cpu = task.previous.cpu
        String out = read_string(stdout())

        validation {
            attempt == expected_attempt: "attempt ~{attempt} is not attempt ~{expected}",
            attempt == 0 || defined(previous_cpu): "the previous attempt should be available",
        }
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::Off);
        let (evaluated, events) = evaluate_task_with_events(config, root_dir.path(), SOURCE).await;
        assert!(!evaluated.failed());
        assert!(!evaluated.cached());

        let outputs = evaluated.outputs.iter().map(|(n, _)| n).collect::<Vec<_>>();
        assert_eq!(
            outputs,
            ["attempt", "expected_attempt", "previous_cpu", "out"]
        );
        assert_eq!(
            evaluated.outputs.get("attempt").unwrap().as_integer(),
            Some(1)
        );
        assert_eq!(
            evaluated
                .outputs
                .get("expected_attempt")
                .unwrap()
                .as_integer(),
            Some(1)
        );
        assert!(!evaluated.outputs.get("previous_cpu").unwrap().is_none());
        assert_eq!(
            evaluated
                .outputs
                .get("out")
                .unwrap()
                .as_string()
                .unwrap()
                .as_str(),
            "attempt 1"
        );

        let [
            EngineEvent::TaskInitializing {
                name: first,
                attempt: 0,
                ..
            },
            EngineEvent::TaskExecuting { .. },
            EngineEvent::TaskRetrying {
                prior_name,
                next_name,
                cause: RetryCause::OutputValidationFailed,
            },
            EngineEvent::TaskInitializing {
                name: second,
                attempt: 1,
                ..
            },
            EngineEvent::TaskExecuting { .. },
        ] = attempt_events(&events).as_slice()
        else {
            panic!("unexpected execution event sequence: {events:?}");
        };
        assert_eq!(first, prior_name);
        assert_eq!(second, next_name);
    }

    #[tokio::test]
    async fn output_validation_retries_exhausted() {
        const SOURCE: &str = r#"
version 1.4

task test {
    command <<<echo "attempt ~{task.attempt}">>>

    requirements {
        max_retries: 1
    }

    output {
        String out = read_string(stdout())

        validation {
            false: "~{out} failed",
        }
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::Off);
        let (result, events) = try_evaluate_task_with_events(config, root_dir.path(), SOURCE).await;
        assert_eq!(
            error_message(result),
            "output validation failed for task `test`:\n  - attempt 1 failed"
        );

        let events = attempt_events(&events);
        let executions = events
            .iter()
            .filter(|e| matches!(e, EngineEvent::TaskExecuting { .. }))
            .count();
        assert_eq!(executions, 2, "unexpected events: {events:?}");
        let retries = events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    EngineEvent::TaskRetrying {
                        cause: RetryCause::OutputValidationFailed,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(retries, 1, "unexpected events: {events:?}");
    }

    #[tokio::test]
    async fn output_validation_failure_is_not_cached() {
        const SOURCE: &str = r#"
version 1.4

task test {
    command <<<echo "hello">>>

    output {
        String out = read_string(stdout())

        validation {
            out == "goodbye": "unexpected output `~{out}`",
        }
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::On);
        for _ in 0..2 {
            let (result, events) =
                try_evaluate_task_with_events(config.clone(), root_dir.path(), SOURCE).await;
            assert_eq!(
                error_message(result),
                "output validation failed for task `test`:\n  - unexpected output `hello`"
            );

            // Every run should execute the task as the failing result was
            // never cached
            let events = attempt_events(&events);
            assert!(
                matches!(
                    events.as_slice(),
                    [
                        EngineEvent::TaskInitializing { attempt: 0, .. },
                        EngineEvent::TaskExecuting { .. },
                    ]
                ),
                "unexpected events: {events:?}"
            );
        }
    }

    #[tokio::test]
    async fn cached_result_failing_output_validation_is_reexecuted() {
        const SOURCE: &str = r#"
version 1.4

task test {
    command <<<echo "hello">>>

    requirements {
        max_retries: 1
    }

    output {
        String out = read_string(stdout())

        validation {
            task.attempt > 0: "the first attempt always fails validation",
        }
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::On);

        // The first run fails validation on the first attempt (which is not
        // cached) and the second attempt is executed and cached
        let (evaluated, events) =
            evaluate_task_with_events(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        let events = attempt_events(&events);
        assert!(
            matches!(
                events.as_slice(),
                [
                    EngineEvent::TaskInitializing { attempt: 0, .. },
                    EngineEvent::TaskExecuting { .. },
                    EngineEvent::TaskRetrying {
                        cause: RetryCause::OutputValidationFailed,
                        ..
                    },
                    EngineEvent::TaskInitializing { attempt: 1, .. },
                    EngineEvent::TaskExecuting { .. },
                ]
            ),
            "unexpected events: {events:?}"
        );

        // The second run uses the cached result for the first attempt, which
        // fails validation; the second attempt must bypass the call cache
        let (evaluated, events) = evaluate_task_with_events(config, root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(
            evaluated
                .outputs
                .get("out")
                .unwrap()
                .as_string()
                .unwrap()
                .as_str(),
            "hello"
        );
        let events = attempt_events(&events);
        assert!(
            matches!(
                events.as_slice(),
                [
                    EngineEvent::TaskInitializing { attempt: 0, .. },
                    EngineEvent::ReusedCachedExecutionResult { .. },
                    EngineEvent::TaskRetrying {
                        cause: RetryCause::OutputValidationFailed,
                        ..
                    },
                    EngineEvent::TaskInitializing { attempt: 1, .. },
                    EngineEvent::TaskExecuting { .. },
                ]
            ),
            "unexpected events: {events:?}"
        );
    }

    #[tokio::test]
    async fn retry_on_validation_failure_defaults_to_true() {
        const SOURCE: &str = r#"
version 1.4

task test {
    command <<<>>>

    output {
        Boolean retry = task.retry_on_validation_failure
        Boolean? previous_retry = task.previous.retry_on_validation_failure
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::Off);
        let (evaluated, _) = evaluate_task_with_events(config, root_dir.path(), SOURCE).await;
        assert!(!evaluated.failed());
        assert_eq!(
            evaluated.outputs.get("retry").unwrap().as_boolean(),
            Some(true)
        );
        assert!(evaluated.outputs.get("previous_retry").unwrap().is_none());
    }

    #[tokio::test]
    async fn output_validation_failure_is_not_retried_when_disabled() {
        const SOURCE: &str = r#"
version 1.4

task test {
    command <<<echo "attempt ~{task.attempt}">>>

    requirements {
        max_retries: 1
        retry_on_validation_failure: false
    }

    output {
        String out = read_string(stdout())

        validation {
            false: "~{out} failed",
        }
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::Off);
        let (result, events) = try_evaluate_task_with_events(config, root_dir.path(), SOURCE).await;
        assert_eq!(
            error_message(result),
            "output validation failed for task `test`:\n  - attempt 0 failed"
        );

        let events = attempt_events(&events);
        assert!(
            matches!(
                events.as_slice(),
                [
                    EngineEvent::TaskInitializing { attempt: 0, .. },
                    EngineEvent::TaskExecuting { .. },
                ]
            ),
            "unexpected events: {events:?}"
        );
    }

    #[tokio::test]
    async fn exit_code_failure_is_retried_when_validation_retry_disabled() {
        // The command fails on the first attempt only because
        // `task.previous.retry_on_validation_failure` is `None` there
        const SOURCE: &str = r#"
version 1.4

task test {
    command <<<
        exit ~{if defined(task.previous.retry_on_validation_failure) then 0 else 1}
    >>>

    requirements {
        max_retries: 1
        retry_on_validation_failure: false
    }

    output {
        Int attempt = task.attempt
        Boolean retry = task.retry_on_validation_failure
        Boolean? previous_retry = task.previous.retry_on_validation_failure
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::Off);
        let (evaluated, events) = evaluate_task_with_events(config, root_dir.path(), SOURCE).await;
        assert!(!evaluated.failed());
        assert_eq!(
            evaluated.outputs.get("attempt").unwrap().as_integer(),
            Some(1)
        );
        assert_eq!(
            evaluated.outputs.get("retry").unwrap().as_boolean(),
            Some(false)
        );
        assert_eq!(
            evaluated
                .outputs
                .get("previous_retry")
                .unwrap()
                .as_boolean(),
            Some(false)
        );

        let events = attempt_events(&events);
        assert!(
            matches!(
                events.as_slice(),
                [
                    EngineEvent::TaskInitializing { attempt: 0, .. },
                    EngineEvent::TaskExecuting { .. },
                    EngineEvent::TaskRetrying {
                        cause: RetryCause::UnacceptableExitCode { code: 1 },
                        ..
                    },
                    EngineEvent::TaskInitializing { attempt: 1, .. },
                    EngineEvent::TaskExecuting { .. },
                ]
            ),
            "unexpected events: {events:?}"
        );
    }

    #[tokio::test]
    async fn retry_on_validation_failure_is_evaluated_per_attempt() {
        // Retrying on validation failure is only enabled for the first attempt
        const SUCCEEDS: &str = r#"
version 1.4

task test {
    command <<<>>>

    requirements {
        max_retries: 2
        retry_on_validation_failure: !defined(task.previous.retry_on_validation_failure)
    }

    output {
        Int attempt = task.attempt
        Boolean retry = task.retry_on_validation_failure
        Boolean? previous_retry = task.previous.retry_on_validation_failure

        validation {
            attempt > 0: "the first attempt always fails validation",
        }
    }
}
"#;

        const FAILS: &str = r#"
version 1.4

task test {
    command <<<>>>

    requirements {
        max_retries: 2
        retry_on_validation_failure: !defined(task.previous.retry_on_validation_failure)
    }

    output {
        Int attempt = task.attempt

        validation {
            false: "attempt ~{attempt} failed",
        }
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::Off);
        let (evaluated, events) =
            evaluate_task_with_events(config, root_dir.path(), SUCCEEDS).await;
        assert!(!evaluated.failed());
        assert_eq!(
            evaluated.outputs.get("attempt").unwrap().as_integer(),
            Some(1)
        );
        assert_eq!(
            evaluated.outputs.get("retry").unwrap().as_boolean(),
            Some(false)
        );
        assert_eq!(
            evaluated
                .outputs
                .get("previous_retry")
                .unwrap()
                .as_boolean(),
            Some(true)
        );
        let events = attempt_events(&events);
        assert!(
            matches!(
                events.as_slice(),
                [
                    EngineEvent::TaskInitializing { attempt: 0, .. },
                    EngineEvent::TaskExecuting { .. },
                    EngineEvent::TaskRetrying {
                        cause: RetryCause::OutputValidationFailed,
                        ..
                    },
                    EngineEvent::TaskInitializing { attempt: 1, .. },
                    EngineEvent::TaskExecuting { .. },
                ]
            ),
            "unexpected events: {events:?}"
        );

        // The second attempt disables retrying on validation failure, so the
        // third attempt allowed by `max_retries` is never made
        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = local_config(root_dir.path(), CallCachingMode::Off);
        let (result, events) = try_evaluate_task_with_events(config, root_dir.path(), FAILS).await;
        assert_eq!(
            error_message(result),
            "output validation failed for task `test`:\n  - attempt 1 failed"
        );
        let events = attempt_events(&events);
        assert!(
            matches!(
                events.as_slice(),
                [
                    EngineEvent::TaskInitializing { attempt: 0, .. },
                    EngineEvent::TaskExecuting { .. },
                    EngineEvent::TaskRetrying {
                        cause: RetryCause::OutputValidationFailed,
                        ..
                    },
                    EngineEvent::TaskInitializing { attempt: 1, .. },
                    EngineEvent::TaskExecuting { .. },
                ]
            ),
            "unexpected events: {events:?}"
        );
    }

    /// Tests task evaluation when call caching is disabled.
    #[tokio::test]
    #[traced_test]
    async fn cache_off() {
        const SOURCE: &str = r#"
version 1.2

task test {
    input {
        String name = "friend"
    }

    command <<<echo "hello, ~{name}!">>>

    output {
        String message = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::Off, root_dir.path());
        let evaluated = evaluate_task(config, root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello, friend!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("call caching is disabled"),
            "expected cache to be off"
        );
    }

    /// Tests task evaluation when call caching is enabled.
    #[tokio::test]
    #[traced_test]
    async fn cache_on() {
        const SOURCE: &str = r#"
version 1.2

task test {
    input {
        String name = "friend"
    }

    command <<<echo "hello, ~{name}!">>>

    output {
        String message = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::On, root_dir.path());
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello, friend!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(logs_contain("using call cache"), "expected cache to be on");
        assert!(
            logs_contain("call cache miss"),
            "expected first run to miss the cache"
        );
        assert!(
            logs_contain("running task"),
            "expected the task to have executed"
        );

        let evaluated = evaluate_task(config, root_dir.path(), SOURCE).await;
        assert!(evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello, friend!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("task execution was skipped"),
            "expected second run to skip execution"
        );
    }

    /// Tests task evaluation when call caching is enabled, but the task is not
    /// cacheable.
    #[tokio::test]
    #[traced_test]
    async fn cache_on_not_cacheable() {
        const SOURCE: &str = r#"
version 1.2

task test {
    input {
        String name = "friend"
    }

    command <<<echo "hello, ~{name}!">>>

    hints {
        cacheable: false
    }

    output {
        String message = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::On, root_dir.path());
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello, friend!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(logs_contain("using call cache"), "expected cache to be on");
        assert!(
            logs_contain("task is not cacheable due to `cacheable` hint being set to `false`"),
            "expected task to not be cacheable"
        );

        let evaluated = evaluate_task(config, root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello, friend!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            !logs_contain("task execution was skipped"),
            "expected second run to not skip execution"
        );
    }

    /// Tests task evaluation when call caching is enabled in explicit mode and
    /// the task is not explicitly marked cacheable.
    #[tokio::test]
    #[traced_test]
    async fn cache_explicit() {
        const SOURCE: &str = r#"
version 1.2

task test {
    input {
        String name = "friend"
    }

    command <<<echo "hello, ~{name}!">>>

    output {
        String message = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::Explicit, root_dir.path());
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello, friend!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(logs_contain("using call cache"), "expected cache to be on");
        assert!(
            logs_contain(
                "task is not cacheable due to `cacheable` hint not being explicitly set to `true`"
            ),
            "expected task to not be cacheable"
        );

        let evaluated = evaluate_task(config, root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello, friend!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            !logs_contain("task execution was skipped"),
            "expected second run to not skip execution"
        );
    }

    /// Tests task evaluation when call caching is enabled in explicit mode and
    /// the task is explicitly marked cacheable.
    #[tokio::test]
    #[traced_test]
    async fn cache_explicit_cacheable() {
        const SOURCE: &str = r#"
version 1.2

task test {
    input {
        String name = "friend"
    }

    command <<<echo "hello, ~{name}!">>>

    hints {
        cacheable: true
    }

    output {
        String message = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::Explicit, root_dir.path());
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello, friend!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(logs_contain("using call cache"), "expected cache to be on");
        assert!(
            logs_contain("call cache miss"),
            "expected first run to miss the cache"
        );
        assert!(
            logs_contain("running task"),
            "expected the task to have executed"
        );

        let evaluated = evaluate_task(config, root_dir.path(), SOURCE).await;
        assert!(evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello, friend!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("task execution was skipped"),
            "expected second run to skip execution"
        );
    }

    /// Tests that calls to `write_lines` is cacheable.
    /// See: <https://github.com/stjude-rust-labs/sprocket/issues/877>
    #[tokio::test]
    #[traced_test]
    async fn cache_write_lines() {
        const SOURCE: &str = r#"
version 1.4

task test {
    input {
        Array[String] xs = ["one", "two"]
    }

    command <<<
        cat ~{write_lines(xs)}
    >>>

    output {
        Array[String] lines = read_lines(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::On, root_dir.path());
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "one\ntwo"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(logs_contain("using call cache"), "expected cache to be on");
        assert!(
            logs_contain("call cache miss"),
            "expected first run to miss the cache"
        );
        assert!(
            logs_contain("running task"),
            "expected the task to have executed"
        );

        let evaluated = evaluate_task(config, root_dir.path(), SOURCE).await;
        assert!(evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "one\ntwo"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("task execution was skipped"),
            "expected second run to skip execution"
        );
    }

    /// Tests that calls to `write_lines` with no reference in the command is
    /// cacheable. See: <https://github.com/stjude-rust-labs/sprocket/issues/877>
    #[tokio::test]
    #[traced_test]
    async fn cache_unreferenced_write_lines() {
        const SOURCE: &str = r#"
version 1.4

task test {
    File f = write_lines(["foo"])
    String s = read_string(f)

    command <<<
        echo '~{s}'
    >>>

    output {
        String message = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::On, root_dir.path());
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "foo"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(logs_contain("using call cache"), "expected cache to be on");
        assert!(
            logs_contain("call cache miss"),
            "expected first run to miss the cache"
        );
        assert!(
            logs_contain("running task"),
            "expected the task to have executed"
        );

        let evaluated = evaluate_task(config, root_dir.path(), SOURCE).await;
        assert!(evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "foo"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("task execution was skipped"),
            "expected second run to skip execution"
        );
    }

    /// Tests that swapped calls to `write_lines` invalidates a cache entry.
    /// See: <https://github.com/stjude-rust-labs/sprocket/issues/877>
    #[tokio::test]
    #[traced_test]
    async fn cache_swapped_write_lines() {
        const SOURCE: &str = r#"
version 1.4

task test {
    command <<<
        cat ~{write_lines(["left"])} ~{write_lines(["right"])}
    >>>

    output {
        String message = read_string(stdout())
    }
}
"#;

        const SWAPPED_SOURCE: &str = r#"
version 1.4

task test {
    command <<<
        cat ~{write_lines(["right"])} ~{write_lines(["left"])}
    >>>

    output {
        String message = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::On, root_dir.path());
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "left\nright"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(logs_contain("using call cache"), "expected cache to be on");
        assert!(
            logs_contain("call cache miss"),
            "expected first run to miss the cache"
        );
        assert!(
            logs_contain("running task"),
            "expected the task to have executed"
        );

        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "left\nright"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("task execution was skipped"),
            "expected second run to skip execution"
        );

        // Now evaluate the swapped source; it should be treated as a modified
        // command
        let evaluated = evaluate_task(config, root_dir.path(), SWAPPED_SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "right\nleft"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("the command of the task was modified"),
            "expected command to be modified"
        );
    }

    /// Tests that excluded input files do not impact the cache.
    /// See: <https://github.com/stjude-rust-labs/sprocket/issues/877>
    #[tokio::test]
    #[traced_test]
    async fn cache_excluded_input_file() {
        const SOURCE: &str = r#"
version 1.4

task test {
    input {
        File excluded = "foo.txt"
        File not_excluded = "not.txt"
    }

    command <<<
        cat '~{excluded}'
    >>>

    output {
        String message = read_string(stdout())
    }
}
"#;

        const MODIFIED_SOURCE: &str = r#"
version 1.4

task test {
    input {
        File excluded = "bar.txt"
        File not_excluded = "not.txt"
    }

    command <<<
        cat '~{excluded}'
    >>>

    output {
        String message = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        fs::write(root_dir.path().join("not.txt"), "not excluded!").unwrap();
        fs::write(root_dir.path().join("foo.txt"), "hello world!").unwrap();
        fs::write(root_dir.path().join("bar.txt"), "different!").unwrap();

        let mut config = create_config(CallCachingMode::On, root_dir.path());
        config.task.excluded_cache_inputs.push("excluded".into());

        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello world!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(logs_contain("using call cache"), "expected cache to be on");
        assert!(
            logs_contain("call cache miss"),
            "expected first run to miss the cache"
        );
        assert!(
            logs_contain("running task"),
            "expected the task to have executed"
        );

        // Evaluate the source again; the result should be cached
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello world!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("task execution was skipped"),
            "expected second run to skip execution"
        );

        // Evaluate the modified source; it should still be cached despite the
        // different input value and file contents.
        // Note: that the contents of `foo.txt` is returned because the modified
        // input was excluded
        let evaluated = evaluate_task(config.clone(), root_dir.path(), MODIFIED_SOURCE).await;
        assert!(evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello world!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );

        // Change the not excluded file; this should invalidate the entry and
        // rerun the task with the previously modified excluded input
        fs::write(root_dir.path().join("not.txt"), "modified!").unwrap();

        let evaluated = evaluate_task(config, root_dir.path(), MODIFIED_SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "different!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("the content of a file or directory input was modified"),
            "expected input to be modified"
        );
    }

    /// Tests that excluded input files that are referenced by an "included"
    /// input are not treated as excluded
    #[tokio::test]
    #[traced_test]
    async fn cache_aliased_excluded_input_file() {
        const SOURCE: &str = r#"
version 1.4

task test {
    input {
        File excluded = "foo.txt"
        File not_excluded = "foo.txt"
    }

    command <<<
        cat '~{excluded}'
    >>>

    output {
        String message = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        fs::write(root_dir.path().join("foo.txt"), "hello world!").unwrap();

        let mut config = create_config(CallCachingMode::On, root_dir.path());
        config.task.excluded_cache_inputs.push("excluded".into());

        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello world!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(logs_contain("using call cache"), "expected cache to be on");
        assert!(
            logs_contain("call cache miss"),
            "expected first run to miss the cache"
        );
        assert!(
            logs_contain("running task"),
            "expected the task to have executed"
        );

        // Evaluate the source again; the result should be cached
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "hello world!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("task execution was skipped"),
            "expected second run to skip execution"
        );

        // Modify the input file
        fs::write(root_dir.path().join("foo.txt"), "modified!").unwrap();

        // The cache entry should be invalidated because `not_excluded` was
        // ultimately modified
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "modified!"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("the content of a file or directory input was modified"),
            "expected input to be modified"
        );
    }

    /// Tests for caching when a task retries.
    #[tokio::test]
    #[traced_test]
    async fn cache_with_retry() {
        const SOURCE: &str = r#"
version 1.4

task test {
    command <<<
        echo '~{if task.attempt == 0 then "fail" else "ok"}'
        exit ~{if task.attempt == 0 then 1 else 0}
    >>>

    requirements {
        max_retries: 1
    }
    
    output {
        String message = read_string(stdout())
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::On, root_dir.path());

        // Evaluate the task; it should succeed due to the retry logic
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(!evaluated.cached());
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "ok"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(logs_contain("using call cache"), "expected cache to be on");
        assert!(
            logs_contain("retrying execution of task `test` (retry 1)"),
            "expected task to be retried"
        );
        assert!(
            logs_contain("call cache miss"),
            "expected first run to miss the cache"
        );
        assert!(
            logs_contain("running task"),
            "expected the task to have executed"
        );

        // Evaluate the source again; it should be served from the cache despite
        // the previous retry
        let evaluated = evaluate_task(config.clone(), root_dir.path(), SOURCE).await;
        assert!(evaluated.cached());
        assert!(
            logs_contain("ignoring call cache entry: the command of the task was modified"),
            "expected entry to be ignored for first attempt"
        );
        assert_eq!(evaluated.exit_code(), 0);
        assert_eq!(
            fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str())
                .unwrap()
                .trim(),
            "ok"
        );
        assert_eq!(
            fs::read_to_string(evaluated.stderr().as_file().unwrap().as_str()).unwrap(),
            ""
        );
        assert!(
            logs_contain("task execution was skipped"),
            "expected second attempt to skip execution"
        );
    }

    /// Tests that a cached result is not reused when the container image
    /// resolved for the task, such as by a lockfile, has changed.
    #[tokio::test]
    async fn cache_with_resolved_container() {
        struct ContainerBackend;

        impl TaskExecutionBackend for ContainerBackend {
            fn name(&self) -> &'static str {
                "test-container"
            }

            fn constraints(
                &self,
                inputs: &TaskInputs,
                requirements: &Object,
                image_overrides: &ContainerImageOverrides,
                _hints: &Object,
            ) -> Result<TaskExecutionConstraints> {
                let sources = super::requirements::container(
                    inputs,
                    requirements,
                    image_overrides,
                    "ubuntu:latest",
                )?;
                Ok(TaskExecutionConstraints {
                    sources,
                    cpu: 1.0,
                    memory: 1024 * 1024,
                    gpu: Vec::new(),
                    fpga: Vec::new(),
                    disks: Default::default(),
                })
            }

            fn execute<'a>(
                &'a self,
                request: &'a ExecuteTaskRequest<'a>,
            ) -> BoxFuture<'a, Result<Option<TaskExecutionResult>>> {
                async move {
                    let image = request.constraints.sources[0].clone();
                    let work_dir = request.work_dir();
                    let stdout = request.stdout_path();
                    let stderr = request.stderr_path();
                    fs::create_dir_all(&work_dir)?;
                    fs::write(&stdout, image.to_string())?;
                    fs::write(&stderr, "")?;

                    Ok(Some(TaskExecutionResult {
                        execution_name_override: None,
                        image: Some(image),
                        exit_code: 0,
                        work_dir: EvaluationPath::from_local_path(work_dir),
                        stdout: PrimitiveValue::new_file(
                            stdout
                                .into_os_string()
                                .into_string()
                                .expect("path should be UTF-8"),
                        )
                        .into(),
                        stderr: PrimitiveValue::new_file(
                            stderr
                                .into_os_string()
                                .into_string()
                                .expect("path should be UTF-8"),
                        )
                        .into(),
                        preemptions: 0,
                    }))
                }
                .boxed()
            }
        }

        const SOURCE: &str = r#"
version 1.2

task test {
    command <<<true>>>

    output {
        String container = read_string(stdout())
    }

    requirements {
        container: "ubuntu:latest"
    }
}
"#;

        /// Evaluates the task and returns whether the result was cached along
        /// with the container the task ran in.
        async fn evaluate(
            engine: &Engine,
            root_dir: &Path,
            source: &str,
            image_overrides: ContainerImageOverrides,
        ) -> (bool, String) {
            let (evaluated, _) = try_evaluate_task_with_engine_and_overrides(
                engine.clone(),
                root_dir,
                source,
                image_overrides,
            )
            .await;
            let evaluated = evaluated.unwrap();
            let cached = evaluated.cached();
            let outputs = evaluated.into_outputs().unwrap();
            let container = outputs
                .get("container")
                .unwrap()
                .as_string()
                .unwrap()
                .to_string();
            (cached, container)
        }

        let root_dir = tempdir().expect("failed to create temporary directory");
        let mut config = Config::local();
        config.task.cache = CallCachingMode::On;
        config.task.cache_dir = root_dir.path().join("cache");
        let engine =
            Engine::new_with_backend(config, NotImplementedHttpClient, Box::new(ContainerBackend))
                .await
                .unwrap();

        let locked = |image: &str| -> ContainerImageOverrides {
            [(
                "ubuntu:latest".parse::<ImageSource>().unwrap(),
                ImageDigests::OciManifest(image.parse().unwrap()),
            )]
            .into_iter()
            .collect()
        };

        let first = "ubuntu:latest@sha256:1234";
        let second = "ubuntu:latest@sha256:5678";
        for (overrides, cached, expected) in [
            (locked(first), false, first),
            (locked(second), false, second),
            (locked(second), true, second),
            (ContainerImageOverrides::default(), false, "ubuntu:latest"),
            (locked(first), false, first),
        ] {
            assert_eq!(
                evaluate(&engine, root_dir.path(), SOURCE, overrides).await,
                (cached, expected.to_string())
            );
        }
    }

    #[tokio::test]
    async fn first_cancel_completes_task() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let source_path = root_dir.path().join("source.wdl");
        fs::write(
            &source_path,
            r#"
version 1.1

task t {
  command <<<sleep 5>>>

  output {
    # Ensure a HTTP fetch isn't canceled either
    String s = read_string("https://httpbin.io/status/200")
    # Ensure a remote file existence check isn't canceled either
    File f = "https://httpbin.io/status/200"
  }
}
"#,
        )
        .expect("failed to write WDL source file");

        // Analyze the source files
        let analyzer = Analyzer::new(
            AnalysisConfig::default().with_diagnostics_config(DiagnosticsConfig::except_all()),
            |(), _, _, _| async {},
        );
        analyzer
            .add_directory(root_dir.path())
            .await
            .expect("failed to add directory");
        let results = analyzer
            .analyze(())
            .await
            .expect("failed to analyze document");
        assert_eq!(results.len(), 1, "expected only one result");

        let engine = Engine::new(Config::local()).await.unwrap();
        let cancellation = CancellationContext::new(FailureMode::Slow);
        let events = Events::default().with_crankshaft(10);
        let evaluator = engine.create_v1_evaluator(
            events.clone(),
            cancellation.clone(),
            ContainerImageOverrides::default(),
        );

        let document = results
            .iter()
            .find(|r| r.document().uri().as_str().ends_with("source.wdl"))
            .expect("should have result")
            .document();

        let mut evaluation = evaluator
            .evaluate_task(
                document,
                document.local_task_by_name("t").unwrap(),
                TaskInputs::default(),
                root_dir.path(),
            )
            .boxed();

        let mut crankshaft = events.subscribe_crankshaft().unwrap();

        loop {
            tokio::select! {
                e = crankshaft.recv() => {
                    match e {
                        Ok(Event::TaskStarted { .. }) => {
                            // Cancel once; the task should still run to completion
                            assert_eq!(cancellation.cancel(), CancellationContextState::Waiting);
                        }
                        _ => continue,
                    }
                },
                res = &mut evaluation => {
                    match res {
                        Ok(task) => {
                            assert!(!task.failed());
                            assert!(root_dir.path().join("outputs.json").exists());
                            break;
                        }
                        Err(e) => panic!("expected evaluation to be canceled: {e}", e = e.to_string()),
                    }
                }
            }
        }
    }

    /// A local task runs in its own process group, so a terminal Ctrl+C reaches
    /// only the server, and a cancel kills the whole group.
    #[cfg(unix)]
    #[tokio::test]
    async fn local_task_has_own_process_group() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let root = root_dir.path().canonicalize().unwrap();
        let source_path = root.join("source.wdl");
        fs::write(
            &source_path,
            format!(
                r#"
version 1.1

task t {{
  command <<<
    ps -o pgid= -p $$ | tr -d ' ' > '{root}/pgid'
    echo $$ > '{root}/shell_pid'
    sleep 120 &
    echo $! > '{root}/child_pid.tmp'
    mv '{root}/child_pid.tmp' '{root}/child_pid'
    wait
  >>>
}}
"#,
                root = root.display()
            ),
        )
        .expect("failed to write WDL source file");

        let analyzer = Analyzer::new(
            AnalysisConfig::default().with_diagnostics_config(DiagnosticsConfig::except_all()),
            |(), _, _, _| async {},
        );
        analyzer
            .add_directory(&root)
            .await
            .expect("failed to add directory");
        let results = analyzer
            .analyze(())
            .await
            .expect("failed to analyze document");
        let document = results
            .iter()
            .find(|r| r.document().uri().as_str().ends_with("source.wdl"))
            .expect("should have result")
            .document();

        let engine = Engine::new(Config::local()).await.unwrap();
        let cancellation = CancellationContext::new(FailureMode::Fast);
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            cancellation.clone(),
            ContainerImageOverrides::default(),
        );
        let mut evaluation = evaluator
            .evaluate_task(
                document,
                document.local_task_by_name("t").unwrap(),
                TaskInputs::default(),
                root.join("run"),
            )
            .boxed();

        let child_pid_path = root.join("child_pid");
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    res = &mut evaluation => panic!("task ended early: {:?}", res.err().map(|e| e.to_string())),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {
                        if child_pid_path.exists() {
                            return;
                        }
                    }
                }
            }
        })
        .await
        .expect("task did not start");

        let read_pid = |name: &str| -> i32 {
            fs::read_to_string(root.join(name))
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        assert_eq!(
            read_pid("pgid"),
            read_pid("shell_pid"),
            "task shell should lead its own process group"
        );

        let _ = cancellation.cancel();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(30), evaluation)
            .await
            .expect("task did not stop");

        let child = read_pid("child_pid");
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            // SAFETY: signal 0 only checks that the process exists.
            while unsafe { libc::kill(child, 0) } == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("task's child process outlived the cancel");
    }

    /// Gets the paths of an `Array[File]` output.
    #[cfg(unix)]
    fn file_paths(outputs: &Outputs, name: &str) -> Vec<String> {
        outputs
            .get(name)
            .expect("should have output")
            .as_array()
            .expect("should be an array")
            .as_slice()
            .iter()
            .map(|v| v.as_file().expect("should be a file").as_str().to_string())
            .collect()
    }

    /// Tests that listed broken symbolic links are not mounted as inputs, but
    /// remain visible through the mounted directory that contains them.
    #[cfg(unix)]
    #[tokio::test]
    #[traced_test]
    async fn list_broken_symlink() {
        const SOURCE: &str = r#"
version 1.4

task test {
    input {
        Directory directory = "DIRECTORY"
    }

    Array[File] files = list(directory).left

    command <<<
        for file in ~{sep(" ", squote(files))}; do
            if [ -L "$file" ]; then
                echo "link $(basename "$file")"
                ln -s "$file" "link-$(basename "$file")"
            elif [ -f "$file" ]; then
                echo "file $(basename "$file")"
            else
                echo "missing $(basename "$file")"
            fi
        done
    >>>

    output {
        Array[File] listed = files
        File relinked = "link-broken"
    }
}
"#;

        let data_dir = tempdir().expect("failed to create temporary directory");
        fs::write(data_dir.path().join("a.txt"), "a").unwrap();
        std::os::unix::fs::symlink("missing", data_dir.path().join("broken")).unwrap();
        // On Unix, a backslash is part of a file name rather than a separator
        std::os::unix::fs::symlink("missing", data_dir.path().join("back\\slash")).unwrap();

        // Each root directory is a sibling of the data directory, so the data
        // directory can also be specified relative to the document
        let name = data_dir.path().file_name().unwrap().to_str().unwrap();
        for directory in [
            data_dir.path().to_str().unwrap().to_string(),
            format!("../{name}"),
            url::Url::from_directory_path(data_dir.path())
                .unwrap()
                .to_string(),
        ] {
            let root_dir = tempdir().expect("failed to create temporary directory");
            let config = create_config(CallCachingMode::On, root_dir.path());
            let source = SOURCE.replace("DIRECTORY", &directory);
            let evaluated = evaluate_task(config, root_dir.path(), &source).await;
            assert_eq!(evaluated.exit_code(), 0);
            assert_eq!(
                fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str()).unwrap(),
                "file a.txt\nlink back\\slash\nlink broken\n",
                "unexpected stdout for directory `{directory}`"
            );

            let outputs = evaluated.into_outputs().expect("task should succeed");
            assert_eq!(
                file_paths(&outputs, "listed"),
                ["a.txt", "back\\slash", "broken"].map(|n| data_dir
                    .path()
                    .join(n)
                    .to_str()
                    .unwrap()
                    .to_string()),
                "unexpected outputs for directory `{directory}`"
            );

            // A link to a listed broken link is remapped to its host path
            let relinked = outputs
                .get("relinked")
                .expect("should have output")
                .as_file()
                .expect("should be a file");
            assert_eq!(
                fs::read_link(relinked.as_str()).unwrap(),
                data_dir.path().join("broken"),
                "unexpected link target for directory `{directory}`"
            );
        }

        assert!(
            logs_contain("task cache key is"),
            "expected the cache key to be calculated"
        );
    }

    /// Tests that a listed broken symbolic link outside of any directory input
    /// maps next to its siblings, where nothing is mounted.
    #[cfg(unix)]
    #[tokio::test]
    #[traced_test]
    async fn list_broken_symlink_outside_directory_input() {
        const SOURCE: &str = r#"
version 1.4

task test {
    Array[File] files = list("DIRECTORY").left

    command <<<
        for file in ~{sep(" ", squote(files))}; do
            if [ -L "$file" ]; then
                echo "link $file"
            elif [ -f "$file" ]; then
                echo "file $file"
            else
                echo "missing $file"
            fi
        done
    >>>

    output {
        Array[File] listed = files
    }
}
"#;

        let data_dir = tempdir().expect("failed to create temporary directory");
        fs::write(data_dir.path().join("a.txt"), "a").unwrap();
        std::os::unix::fs::symlink("missing", data_dir.path().join("broken")).unwrap();

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::On, root_dir.path());
        let source = SOURCE.replace("DIRECTORY", data_dir.path().to_str().unwrap());
        let evaluated = evaluate_task(config, root_dir.path(), &source).await;
        assert_eq!(evaluated.exit_code(), 0);

        let stdout = fs::read_to_string(evaluated.stdout().as_file().unwrap().as_str()).unwrap();
        let (guest_dir, _) = stdout
            .strip_prefix("file ")
            .and_then(|s| s.split_once("/a.txt\n"))
            .expect("should have the mounted file");
        assert!(
            guest_dir.starts_with("/mnt/task/inputs/"),
            "unexpected guest directory `{guest_dir}`"
        );
        assert_eq!(
            stdout,
            format!("file {guest_dir}/a.txt\nmissing {guest_dir}/broken\n")
        );

        let outputs = evaluated.into_outputs().expect("task should succeed");
        assert_eq!(
            file_paths(&outputs, "listed"),
            ["a.txt", "broken"].map(|n| data_dir.path().join(n).to_str().unwrap().to_string())
        );
        assert!(
            logs_contain("task cache key is"),
            "expected the cache key to be calculated"
        );
    }

    #[test]
    fn directory_sizes_sum_files_and_skip_symlinks() {
        let dir = tempfile::tempdir().expect("failed to create temporary directory");
        std::fs::write(dir.path().join("a"), vec![0u8; 100]).expect("failed to write file");
        std::fs::create_dir(dir.path().join("sub")).expect("failed to create directory");
        std::fs::write(dir.path().join("sub/b"), vec![0u8; 50]).expect("failed to write file");

        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("a"), dir.path().join("link"))
            .expect("failed to create symlink");

        let size = super::directory_size(dir.path()).expect("failed to measure directory");
        assert_eq!(size, 150);
    }

    /// Tests that task `File` outputs that share a parent directory in the
    /// execution environment remain colocated, including when the outputs are
    /// retrieved from the call cache (openwdl/wdl#796).
    #[cfg(unix)]
    #[tokio::test]
    async fn outputs_sharing_a_parent_remain_colocated() {
        const SOURCE: &str = r#"
version 1.2

task test {
    input {
        File input_a = "DATA/a.txt"
        File input_b = "DATA/b.txt"
    }

    command <<<
        mkdir out other
        echo a > out/a.txt
        echo b > out/b.txt
        echo c > other/a.txt
        echo "~{input_a}" > input_a.path
        echo "~{input_b}" > input_b.path
    >>>

    output {
        File out_a = "out/a.txt"
        File out_b = "out/b.txt"
        File other_a = "other/a.txt"
        File input_a_out = read_string("input_a.path")
        File input_b_out = read_string("input_b.path")
        File out = stdout()
        File err = stderr()
    }
}
"#;

        fn file(outputs: &Outputs, name: &str) -> std::path::PathBuf {
            outputs
                .get(name)
                .expect("should have output")
                .as_file()
                .expect("should be a file")
                .as_str()
                .into()
        }

        let data_dir = tempdir().expect("failed to create temporary directory");
        fs::write(data_dir.path().join("a.txt"), "input a").unwrap();
        fs::write(data_dir.path().join("b.txt"), "input b").unwrap();

        let root_dir = tempdir().expect("failed to create temporary directory");
        let config = create_config(CallCachingMode::On, root_dir.path());
        let source = SOURCE.replace("DATA", data_dir.path().to_str().unwrap());

        for cached in [false, true] {
            let evaluated = evaluate_task(config.clone(), root_dir.path(), &source).await;
            assert_eq!(evaluated.cached(), cached);
            assert_eq!(evaluated.exit_code(), 0);
            let outputs = evaluated.into_outputs().expect("task should succeed");

            // Outputs within the same work directory remain together
            let out_a = file(&outputs, "out_a");
            let out_b = file(&outputs, "out_b");
            let other_a = file(&outputs, "other_a");
            assert_eq!(out_a.parent(), out_b.parent());
            assert_ne!(out_a.parent(), other_a.parent());
            assert_eq!(fs::read_to_string(&out_a).unwrap().trim(), "a");
            assert_eq!(fs::read_to_string(&out_b).unwrap().trim(), "b");
            assert_eq!(fs::read_to_string(&other_a).unwrap().trim(), "c");

            // Inputs referenced by their guest paths map back to their
            // original, colocated host paths
            let work_dir = out_a.parent().and_then(Path::parent).unwrap();
            assert!(
                fs::read_to_string(work_dir.join("input_a.path"))
                    .unwrap()
                    .starts_with("/mnt/task/inputs/"),
                "expected the command to receive a guest path"
            );
            let input_a = file(&outputs, "input_a_out");
            let input_b = file(&outputs, "input_b_out");
            assert_eq!(input_a, data_dir.path().join("a.txt"));
            assert_eq!(input_b, data_dir.path().join("b.txt"));

            // The stdout and stderr files remain together
            assert_eq!(
                file(&outputs, "out").parent(),
                file(&outputs, "err").parent()
            );
        }
    }

    #[tokio::test]
    async fn task_preemptible_field_in_v1_4() {
        const SOURCE: &str = r#"
version 1.4

task defaults {
    command <<<
        printf "%s" "~{task.preemptible}"
    >>>

    output {
        String cmd = read_string(stdout())
        Int p = task.preemptible
    }
}

task with_hint {
    command <<<
        printf "%s" "~{task.preemptible}"
    >>>

    output {
        String cmd = read_string(stdout())
        Int p = task.preemptible
    }

    hints {
        preemptible: 3
    }
}

task negative_hint_ignored_on_local {
    command <<<
        printf "%s" "~{task.preemptible}"
    >>>

    output {
        String cmd = read_string(stdout())
        Int p = task.preemptible
    }

    hints {
        preemptible: -2
    }
}
"#;

        let root_dir = tempdir().expect("failed to create temporary directory");
        fs::write(root_dir.path().join("source.wdl"), SOURCE).unwrap();

        let analyzer = Analyzer::new(
            AnalysisConfig::default().with_diagnostics_config(DiagnosticsConfig::except_all()),
            |(), _, _, _| async {},
        );
        analyzer.add_directory(root_dir.path()).await.unwrap();
        let results = analyzer.analyze(()).await.unwrap();
        let document = results.first().unwrap().document();

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        // Default value: preemptible = 0
        let evaluated = evaluator
            .evaluate_task(
                document,
                document.local_task_by_name("defaults").unwrap(),
                TaskInputs::default(),
                &root_dir.path().join("runs-defaults"),
            )
            .await
            .unwrap();
        let outputs = evaluated.into_outputs().unwrap();
        assert_eq!(
            outputs.get("cmd").unwrap().as_string().unwrap().as_str(),
            "0"
        );
        assert_eq!(outputs.get("p").unwrap().as_integer(), Some(0));

        // Explicit hint value: preemptible = 3
        let evaluated = evaluator
            .evaluate_task(
                document,
                document.local_task_by_name("with_hint").unwrap(),
                TaskInputs::default(),
                &root_dir.path().join("runs-hint"),
            )
            .await
            .unwrap();
        let outputs = evaluated.into_outputs().unwrap();
        assert_eq!(
            outputs.get("cmd").unwrap().as_string().unwrap().as_str(),
            "3"
        );
        assert_eq!(outputs.get("p").unwrap().as_integer(), Some(3));

        // Input override takes precedence over task hint
        let mut override_inputs = TaskInputs::default();
        override_inputs.override_hint("preemptible", 5);
        let evaluated = evaluator
            .evaluate_task(
                document,
                document.local_task_by_name("with_hint").unwrap(),
                override_inputs,
                &root_dir.path().join("runs-override"),
            )
            .await
            .unwrap();
        let outputs = evaluated.into_outputs().unwrap();
        assert_eq!(
            outputs.get("cmd").unwrap().as_string().unwrap().as_str(),
            "5"
        );
        assert_eq!(outputs.get("p").unwrap().as_integer(), Some(5));

        // Negative hint value does not fail on local backend (which ignores it)
        let evaluated = evaluator
            .evaluate_task(
                document,
                document
                    .local_task_by_name("negative_hint_ignored_on_local")
                    .unwrap(),
                TaskInputs::default(),
                &root_dir.path().join("runs-negative"),
            )
            .await
            .unwrap();
        let outputs = evaluated.into_outputs().unwrap();
        assert_eq!(
            outputs.get("cmd").unwrap().as_string().unwrap().as_str(),
            "-2"
        );
        assert_eq!(outputs.get("p").unwrap().as_integer(), Some(-2));
    }

    #[tokio::test]
    async fn preemptions_accumulate_across_max_retries_attempts() {
        struct PreemptionTrackingBackend {
            seen_prior_preemptions: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
            scripted: &'static [(u64, i32)],
        }

        impl TaskExecutionBackend for PreemptionTrackingBackend {
            fn name(&self) -> &'static str {
                "scripted-preemption"
            }

            fn constraints(
                &self,
                _inputs: &TaskInputs,
                _requirements: &Object,
                _image_overrides: &ContainerImageOverrides,
                _hints: &Object,
            ) -> Result<TaskExecutionConstraints> {
                Ok(TaskExecutionConstraints {
                    sources: Vec::new(),
                    cpu: 1.0,
                    memory: 1024 * 1024,
                    gpu: Vec::new(),
                    fpga: Vec::new(),
                    disks: Default::default(),
                })
            }

            fn execute<'a>(
                &'a self,
                request: &'a ExecuteTaskRequest<'a>,
            ) -> BoxFuture<'a, Result<Option<TaskExecutionResult>>> {
                async move {
                    let index = {
                        let mut seen = self.seen_prior_preemptions.lock().unwrap();
                        let index = seen.len();
                        seen.push(request.preemptions);
                        index
                    };
                    let (preemptions, exit_code) = self.scripted[index];

                    let work_dir = request.work_dir();
                    let stdout = request.stdout_path();
                    let stderr = request.stderr_path();
                    fs::create_dir_all(&work_dir)?;
                    fs::write(&stdout, "")?;
                    fs::write(&stderr, "")?;

                    Ok(Some(TaskExecutionResult {
                        execution_name_override: None,
                        image: None,
                        exit_code,
                        work_dir: EvaluationPath::from_local_path(work_dir),
                        stdout: PrimitiveValue::new_file(
                            stdout
                                .into_os_string()
                                .into_string()
                                .expect("path should be UTF-8"),
                        )
                        .into(),
                        stderr: PrimitiveValue::new_file(
                            stderr
                                .into_os_string()
                                .into_string()
                                .expect("path should be UTF-8"),
                        )
                        .into(),
                        preemptions,
                    }))
                }
                .boxed()
            }
        }

        const SOURCE: &str = r#"
version 1.4

task test {
    command <<<true>>>

    output {
        Int attempt = task.attempt
        Int p = task.preemptible
    }

    requirements {
        max_retries: 2
    }

    hints {
        preemptible: 3
    }
}
"#;

        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let backend = Box::new(PreemptionTrackingBackend {
            seen_prior_preemptions: seen.clone(),
            // Attempt 0: 1 preemption, then exit 1 (consumes retry 1 of 2)
            // Attempt 1: 2 preemptions, then exit 1 (consumes retry 2 of 2)
            // Attempt 2: 0 preemptions, exit 0 (succeeds)
            scripted: &[(1, 1), (2, 1), (0, 0)],
        });
        let engine = Engine::new_with_backend(Config::local(), NotImplementedHttpClient, backend)
            .await
            .unwrap();
        let root_dir = tempdir().expect("failed to create temporary directory");
        let (evaluated, _events) = evaluate_task_with_engine(engine, root_dir.path(), SOURCE).await;
        assert_eq!(evaluated.exit_code(), 0);

        // Cumulative preemptions observed at the start of each attempt:
        // attempt 0 -> 0, attempt 1 -> 1, attempt 2 -> 3
        assert_eq!(*seen.lock().unwrap(), vec![0, 1, 3]);

        let outputs = evaluated.into_outputs().unwrap();
        assert_eq!(outputs.get("attempt").unwrap().as_integer(), Some(2));
        assert_eq!(outputs.get("p").unwrap().as_integer(), Some(3));
    }
}
