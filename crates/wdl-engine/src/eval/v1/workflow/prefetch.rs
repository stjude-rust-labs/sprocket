//! Best-effort container image prefetch for a workflow.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;

use futures::StreamExt;
use futures::stream;
use tracing::debug;
use wdl_analysis::Document;
use wdl_analysis::document::Workflow;
use wdl_analysis::types::CallKind;
use wdl_ast::Ast;
use wdl_ast::AstToken;
use wdl_ast::v1::Expr;
use wdl_ast::v1::TASK_REQUIREMENT_CONTAINER;
use wdl_ast::v1::TASK_REQUIREMENT_CONTAINER_ALIAS;

use crate::ContainerImageOverrides;
use crate::ImageSource;
use crate::Inputs;
use crate::TaskInputs;
use crate::WorkflowInputs;
use crate::config::BackendConfig;
use crate::inputs::resolve_call_document;
use crate::tree::SyntaxNode;
use crate::v1::Evaluator;
use crate::v1::requirements::resolve_image_source;

/// Maximum simultaneous speculative pulls per workflow run.
pub(super) const MAX_PREFETCHES: usize = 4;

/// A task's container requirement name and unevaluated expression.
type ContainerSetting = (String, Expr<SyntaxNode>);

/// Extracts and unescapes a string literal from an expression.
///
/// Returns 'None' if the expression is not a string literal or contains
/// placeholders.
fn literal_string(expr: &Expr<SyntaxNode>) -> Option<String> {
    let text = expr.as_literal()?.as_string()?.text()?;
    let mut image = String::new();
    text.unescape_to(&mut image);
    Some(image)
}

/// Collects the container settings of all locally defined tasks in a document.
///
/// Returns a map of task names to their container settings, with 'None'
/// for tasks that do not specify a container.
fn task_settings(document: &Document) -> HashMap<String, Option<ContainerSetting>> {
    let Ast::V1(ast): Ast<SyntaxNode> = document
        .root()
        .morph()
        .ast_with_version_fallback(document.config().fallback_version())
    else {
        return HashMap::new();
    };

    let is_container = |name: &str| {
        matches!(
            name,
            TASK_REQUIREMENT_CONTAINER | TASK_REQUIREMENT_CONTAINER_ALIAS
        )
    };
    ast.tasks()
        .map(|task| {
            let setting = match task.runtime() {
                Some(runtime) => runtime
                    .items()
                    .find(|item| is_container(item.name().text()))
                    .map(|item| (item.name().text().to_owned(), item.expr())),
                None => task.requirements().and_then(|requirements| {
                    requirements
                        .items()
                        .find(|item| is_container(item.name().text()))
                        .map(|item| (item.name().text().to_owned(), item.expr()))
                }),
            };
            (task.name().text().to_owned(), setting)
        })
        .collect()
}

/// Resolves candidates using the same configuration for every workflow call.
struct ImageSelector<'a> {
    /// Backend that will execute the task.
    backend: &'a BackendConfig,
    /// Image replacements applied before checking backend support.
    overrides: &'a ContainerImageOverrides,
    /// Image used for wildcards and missing requirements.
    default: &'a str,
}

impl ImageSelector<'_> {
    /// Resolves image candidates in order
    ///
    /// Returns the first supported image to prefetch, or 'None' if no image
    /// is suitable, a preceding candidate cannot be resolved statically, or
    /// the preferred image is a local SIF file.
    fn preferred_image(
        &self,
        candidates: impl IntoIterator<Item = Option<String>>,
    ) -> Option<ImageSource> {
        for candidate in candidates {
            // A dynamic candidate could take precedence over every later image.
            let candidate = candidate?;
            let image = resolve_image_source(&candidate, self.overrides, self.default).ok()?;
            match self.backend {
                BackendConfig::Docker { .. } => {
                    if matches!(image, ImageSource::Docker(_)) {
                        return Some(image);
                    }
                }
                BackendConfig::LsfApptainer { .. } | BackendConfig::SlurmApptainer { .. } => {
                    match image {
                        ImageSource::Docker(_) | ImageSource::Library(_) | ImageSource::Oras(_) => {
                            return Some(image);
                        }
                        // Local SIF files are usable without a pull.
                        ImageSource::SifFile(_) => return None,
                        ImageSource::Unknown(_) => continue,
                    }
                }
                _ => return None,
            }
        }
        None
    }

    /// Determines the preferred container image for a task call
    ///
    /// Returns the image to prefetch, or 'None' if no suitable image can be
    /// determined.
    fn task_image(
        &self,
        setting: Option<&ContainerSetting>,
        inputs: Option<&TaskInputs>,
    ) -> Option<ImageSource> {
        for key in [TASK_REQUIREMENT_CONTAINER, TASK_REQUIREMENT_CONTAINER_ALIAS] {
            if let Some(value) = inputs.and_then(|inputs| inputs.requirement(key)) {
                let values = match value.as_array() {
                    Some(array) => array.as_slice(),
                    None => std::slice::from_ref(value),
                };
                return self.preferred_image(
                    values
                        .iter()
                        .map(|value| value.as_string().map(|s| s.to_string())),
                );
            }
            if let Some((name, expr)) = setting
                && name == key
            {
                if let Some(array) = expr.as_literal()?.as_array() {
                    return self
                        .preferred_image(array.elements().map(|item| literal_string(&item)));
                }
                return self.preferred_image([literal_string(expr)]);
            }
        }
        self.preferred_image([Some(self.default.to_owned())])
    }
}

impl Evaluator {
    /// Collects unique preferred images reachable from the selected workflow.
    ///
    /// Returns an empty set for backends that do not support prefetching
    /// images.
    pub(super) fn workflow_images(
        &self,
        document: &Document,
        workflow: &Workflow,
        inputs: &WorkflowInputs,
    ) -> BTreeSet<ImageSource> {
        let config = self.engine().config();
        let Ok(backend) = config.backend() else {
            return BTreeSet::new();
        };
        if !matches!(
            backend.as_ref(),
            BackendConfig::Docker { .. }
                | BackendConfig::LsfApptainer { .. }
                | BackendConfig::SlurmApptainer { .. }
        ) {
            return BTreeSet::new();
        }

        let selector = ImageSelector {
            backend: backend.as_ref(),
            overrides: self.image_overrides(),
            default: &config.task.container,
        };
        let mut settings = HashMap::new();
        let mut images = BTreeSet::new();
        let mut pending = vec![(document, workflow, Some(inputs))];
        let mut seen = HashSet::new();
        while let Some((document, workflow, inputs)) = pending.pop() {
            if inputs.is_none_or(|inputs| inputs.calls().is_empty())
                && !seen.insert((document.uri(), workflow.name()))
            {
                continue;
            }

            for (alias, call) in workflow.calls() {
                let Ok((document, name)) = resolve_call_document(document, call) else {
                    continue;
                };
                let inputs = inputs.and_then(|inputs| inputs.calls().get(alias));
                match call.kind() {
                    CallKind::Task => {
                        let tasks = settings
                            .entry(document.uri())
                            .or_insert_with(|| task_settings(document));
                        let Some(setting) = tasks.get(name) else {
                            continue;
                        };
                        if let Some(image) = selector
                            .task_image(setting.as_ref(), inputs.and_then(Inputs::as_task_inputs))
                        {
                            images.insert(image);
                        }
                    }
                    CallKind::Workflow => {
                        if let Some(workflow) = document.local_workflow_by_name(name) {
                            pending.push((
                                document,
                                workflow,
                                inputs.and_then(Inputs::as_workflow_inputs),
                            ));
                        }
                    }
                }
            }
        }
        images
    }

    /// Prefetches container images concurrently while the workflow executes.
    ///
    /// Returns when all prefetch attempts have completed.
    pub(super) async fn prefetch_images(&self, images: BTreeSet<ImageSource>) {
        let cancellation = self.cancellation().first();
        let backend = self.engine().backend();
        stream::iter(images)
            .for_each_concurrent(MAX_PREFETCHES, |image| async move {
                if !cancellation.is_cancelled()
                    && let Err(error) = backend.prefetch_image(&image, cancellation).await
                {
                    debug!(%image, %error, "container image prefetch failed");
                }
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ImageDigests;
    use crate::config::LsfApptainerBackendConfig;
    use crate::config::SlurmApptainerBackendConfig;

    #[test]
    fn resolves_overrides_before_checking_backend_support() {
        let replacement = ImageSource::Docker("replacement:test".into());
        let overrides = [(
            ImageSource::Oras("example/image:test".into()),
            ImageDigests::OciManifest(replacement.clone()),
        )]
        .into_iter()
        .collect();
        let selector = ImageSelector {
            backend: &BackendConfig::default(),
            overrides: &overrides,
            default: "default:test",
        };
        assert_eq!(
            selector.preferred_image([
                Some("oras://example/image:test".into()),
                Some("fallback:test".into()),
            ]),
            Some(replacement)
        );
    }

    #[test]
    fn apptainer_skips_unknown_sources_but_stops_at_local_images() {
        for backend in [
            BackendConfig::from(LsfApptainerBackendConfig::default()),
            BackendConfig::from(SlurmApptainerBackendConfig::default()),
        ] {
            let selector = ImageSelector {
                backend: &backend,
                overrides: &ContainerImageOverrides::default(),
                default: "default:test",
            };
            assert_eq!(
                selector.preferred_image([
                    Some("unknown://image".into()),
                    Some("oras://example/image:test".into()),
                ]),
                Some(ImageSource::Oras("example/image:test".into()))
            );
            assert_eq!(
                selector.preferred_image([
                    Some("file:///local.sif".into()),
                    Some("fallback:test".into()),
                ]),
                None
            );
        }
    }
}
