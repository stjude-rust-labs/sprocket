//! Workflow Run RO-Crate emission for completed runs.

mod build;
mod context;
mod formal;
mod hash;
mod redact;
mod source;
mod tasks;
#[cfg(test)]
mod tests;
mod value;

pub use build::add_import_parts;
pub use build::build_run_crate;
pub use context::EngineInfo;
pub use context::RunCrateContext;
pub use context::ScrubbedLog;
pub use formal::formal_parameter;
pub use redact::RedactionPolicy;
pub use redact::Scrubbed;
pub use source::materialize_sources;
pub use tasks::TaskEntityIds;
pub use tasks::task_action_status;
pub use tasks::task_step_entities;
pub use value::value_to_entities;

/// RO-Crate 1.1 base context.
pub const ROCRATE_CONTEXT: &str = "https://w3id.org/ro/crate/1.1/context";
/// Workflow Run RO-Crate term context.
pub const WFRUN_CONTEXT: &str = "https://w3id.org/ro/terms/workflow-run/context";
/// Process Run Crate profile, claimed by both workflow and task targets.
pub const PROCESS_PROFILE: &str = "https://w3id.org/ro/wfrun/process/0.1";
/// Workflow Run Crate profile.
pub const WORKFLOW_RUN_CRATE_PROFILE: &str = "https://w3id.org/ro/wfrun/workflow/0.1";
/// Provenance Run Crate profile.
pub const PROVENANCE_RUN_CRATE_PROFILE: &str = "https://w3id.org/ro/wfrun/provenance/0.1";
/// Workflow RO-Crate profile.
pub const WORKFLOW_RO_CRATE_PROFILE: &str = "https://w3id.org/workflowhub/workflow-ro-crate/1.0";
/// Profiles a workflow-target crate conforms to. Task targets conform only to
/// the Process Run Crate profile, since there is no `ComputationalWorkflow`.
pub const PROFILES: &[&str] = &[
    PROCESS_PROFILE,
    WORKFLOW_RUN_CRATE_PROFILE,
    WORKFLOW_RO_CRATE_PROFILE,
];
/// The metadata descriptor filename.
pub const METADATA_FILE: &str = "ro-crate-metadata.json";
/// The main workflow entity id, materialized under `workflow/`.
pub const WORKFLOW_ID: &str = "workflow/workflow.wdl";

/// Controls whether and how a run emits an RO-Crate.
#[derive(Debug, Clone, Copy)]
pub struct RoCrateOptions {
    /// Whether to emit `ro-crate-metadata.json` at all.
    pub enabled: bool,
    /// Whether an emission failure should fail the command.
    pub strict: bool,
    /// Whether to compute SHA-256 digests for `File`/`Directory` entities.
    pub checksums: bool,
    /// Whether to localize input/output data values into crate-relative paths.
    pub localize: bool,
    /// Whether to include log contents in crate metadata.
    pub include_log_contents: bool,
}

impl RoCrateOptions {
    /// Builds options from the `--ro-crate`, `--ro-crate-strict`,
    /// `--no-ro-crate-checksums`, and `--no-ro-crate-localize` flags. The
    /// `no_*` values are raw flags, so each behavior is enabled when its flag
    /// is `false`.
    pub fn from_flags(enabled: bool, strict: bool, no_checksums: bool, no_localize: bool) -> Self {
        Self {
            enabled,
            strict,
            checksums: !no_checksums,
            localize: !no_localize,
            include_log_contents: false,
        }
    }

    /// Options that emit nothing (used by non-CLI run paths).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            strict: false,
            checksums: false,
            localize: false,
            include_log_contents: false,
        }
    }
}

/// Recursively collects every `{"@id": "..."}` reference value in a JSON tree.
fn collect_id_refs(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                if k == "@id"
                    && let Some(s) = v.as_str()
                {
                    out.push(s.to_string());
                } else {
                    collect_id_refs(v, out);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_id_refs(item, out);
            }
        }
        _ => {}
    }
}

/// Structural validation before writing. The graph must contain the required
/// entities, every `@id` must be unique, and every `@id` reference must resolve
/// to a defined entity or an absolute URI (no dangling references).
fn validate(crate_: &rocraters::ro_crate::rocrate::RoCrate) -> anyhow::Result<()> {
    let ids = crate_.get_all_ids();
    for required in [METADATA_FILE, "./", WORKFLOW_ID, "#run"] {
        anyhow::ensure!(
            ids.iter().any(|i| *i == required),
            "RO-Crate missing required entity `{required}`"
        );
    }

    let mut defined = std::collections::HashSet::new();
    for id in &ids {
        anyhow::ensure!(
            defined.insert((*id).clone()),
            "RO-Crate has a duplicate `@id` `{id}`"
        );
    }

    use anyhow::Context as _;
    let json = serde_json::to_value(crate_).context("serializing RO-Crate for validation")?;
    let mut refs = Vec::new();
    collect_id_refs(&json, &mut refs);
    for r in refs {
        // Entity self-ids are in `defined`; references must resolve there,
        // unless they are absolute URIs (contexts, profiles, schema.org terms).
        if r.starts_with("http://") || r.starts_with("https://") {
            continue;
        }
        anyhow::ensure!(
            defined.contains(&r),
            "RO-Crate has a dangling `@id` reference `{r}`"
        );
    }
    Ok(())
}

/// Builds, materializes sources for, validates, and writes the crate into the
/// run directory.
pub fn write_run_crate(ctx: &RunCrateContext<'_>, opts: &RoCrateOptions) -> anyhow::Result<()> {
    let mut crate_ = build_run_crate(ctx, opts)?;
    let import_ids = materialize_sources(ctx.document, ctx.run_dir.root(), &mut crate_.graph)?;
    add_import_parts(&mut crate_, &import_ids);
    validate(&crate_)?;
    let path = ctx.run_dir.root().join(METADATA_FILE);
    rocraters::ro_crate::write::write_crate(&crate_, path.to_string_lossy().to_string())
        .map_err(|e| anyhow::anyhow!("writing RO-Crate metadata: {e}"))?;
    Ok(())
}

/// Reads and scrubs one task log stream.
async fn scrub_task_log_stream(
    db: &dyn crate::system::v1::db::Database,
    task_name: &str,
    source: crate::system::v1::db::models::LogSource,
    policy: &RedactionPolicy,
) -> anyhow::Result<Option<String>> {
    let logs = db
        .get_task_logs_all(task_name, Some(source), Some(i64::MAX))
        .await?;
    let chunks = logs
        .iter()
        .flat_map(|log| log.chunk.iter().copied())
        .collect::<Vec<_>>();
    if chunks.is_empty() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&chunks);
    let scrubbed = policy.scrub(&text);
    Ok(Some(scrubbed.text))
}

/// Collects provenance and emits the crate for a completed run.
///
/// Honors `opts.strict`: on failure it returns the error when strict, else logs
/// a warning and returns `Ok`. Called *after* the run is recorded complete, so
/// a strict failure surfaces as a nonzero command exit without changing the
/// run's recorded success.
#[allow(clippy::too_many_arguments)]
pub async fn emit(
    db: &dyn crate::system::v1::db::Database,
    run_id: uuid::Uuid,
    target: &crate::system::v1::exec::Target,
    document: &wdl::analysis::Document,
    inputs: &wdl::engine::Inputs,
    outputs: &wdl::engine::Outputs,
    run_dir: &crate::system::v1::fs::RunDirectory,
    opts: &RoCrateOptions,
) -> anyhow::Result<()> {
    use anyhow::Context as _;

    use crate::system::v1::db::models::LogSource;

    if !opts.enabled {
        return Ok(());
    }

    let result = async {
        let run = db
            .get_run(run_id)
            .await?
            .with_context(|| format!("run `{run_id}` not found"))?;
        let session = db.get_session(run.session_uuid).await?;
        // Fetch every task for the run; `list_tasks` otherwise returns only the
        // first page.
        let tasks = db
            .list_tasks_all(Some(run_id), None, Some(i64::MAX))
            .await?;
        let scrubbed_logs = if opts.include_log_contents {
            let policy = RedactionPolicy;
            let mut logs = Vec::new();
            for task in &tasks {
                let stdout = scrub_task_log_stream(db, &task.name, LogSource::Stdout, &policy)
                    .await
                    .with_context(|| format!("reading stdout log for task `{}`", task.name))?;
                let stderr = scrub_task_log_stream(db, &task.name, LogSource::Stderr, &policy)
                    .await
                    .with_context(|| format!("reading stderr log for task `{}`", task.name))?;
                if stdout.is_some() || stderr.is_some() {
                    logs.push(ScrubbedLog {
                        task_name: task.name.clone(),
                        stdout,
                        stderr,
                    });
                }
            }
            logs
        } else {
            Vec::new()
        };
        let ctx = RunCrateContext {
            run: &run,
            session: session.as_ref(),
            document,
            target,
            inputs,
            outputs,
            run_dir,
            tasks: &tasks,
            task_logs: &scrubbed_logs,
            engine: EngineInfo::from_build(),
        };
        write_run_crate(&ctx, opts)
    }
    .await;

    match result {
        Ok(()) => Ok(()),
        Err(e) if opts.strict => Err(e.context("RO-Crate emission failed (--ro-crate-strict)")),
        Err(e) => {
            tracing::warn!("requested RO-Crate artifact was not written: {e:#}");
            Ok(())
        }
    }
}
