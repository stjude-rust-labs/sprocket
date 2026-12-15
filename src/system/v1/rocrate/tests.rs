use std::path::PathBuf;
use std::str::FromStr as _;

use chrono::Utc;
use rocraters::ro_crate::constraints::DataType;
use rocraters::ro_crate::constraints::EntityValue;
use rocraters::ro_crate::constraints::Id;
use rocraters::ro_crate::contextual_entity::ContextualEntity;
use rocraters::ro_crate::graph_vector::GraphVector;
use tempfile::TempDir;
use uuid::Uuid;
use wdl::engine::Inputs;
use wdl::engine::Outputs;
use wdl::engine::PrimitiveValue;
use wdl::engine::TaskInputs;
use wdl::engine::Value;
use wdl::engine::WorkflowInputs;

use super::*;
use crate::analysis::Source;
use crate::analysis::analyze_singular_source;
use crate::system::v1::db::models::Run;
use crate::system::v1::db::models::RunStatus;
use crate::system::v1::db::models::Session;
use crate::system::v1::db::models::SprocketCommand;
use crate::system::v1::db::models::Task;
use crate::system::v1::db::models::TaskStatus;
use crate::system::v1::exec::Target;
use crate::system::v1::fs::OutputDirectory;
use crate::system::v1::fs::RunDirectory;

/// The main filename used in the workspace.
const SOURCE_WDL: &str = "source.wdl";

/// The target workflow or task name used in test workspaces.
const TARGET_NAME: &str = "target";

/// Documents in the test workspace.
struct Documents {
    /// The source code of `source.wdl`.
    source: &'static str,
    /// A collection of filenames and WDL source code.
    imports: Vec<(&'static str, &'static str)>,
}

struct Workspace {
    dir: TempDir,
    run_dir: RunDirectory,
    session_created_by: Option<String>,
    include_timing: bool,
    completed_tasks: Vec<String>,
    inputs: Option<Inputs>,
    outputs: Outputs,
    task_logs: Vec<ScrubbedLog>,
    opts: RoCrateOptions,
}

impl Workspace {
    fn new(documents: Documents) -> Self {
        let dir = tempfile::tempdir().unwrap();

        let source_wdl = dir.path().join(SOURCE_WDL);
        std::fs::write(&source_wdl, documents.source).unwrap();

        for (filename, source) in documents.imports {
            let wdl = dir.path().join(filename);
            std::fs::write(&wdl, source).unwrap();
        }

        let output_dir = OutputDirectory::new(dir.path().join("out"));
        let run_dir = output_dir.ensure_workflow_run(TARGET_NAME).unwrap();

        Self {
            dir,
            run_dir,
            session_created_by: None,
            include_timing: true,
            completed_tasks: Vec::new(),
            inputs: None,
            outputs: Outputs::default(),
            task_logs: Vec::new(),
            opts: RoCrateOptions::from_flags(true, false, false, false),
        }
    }

    fn run_dir(&self) -> &RunDirectory {
        &self.run_dir
    }

    fn write_file(&self, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn with_session(mut self, created_by: impl Into<String>) -> Self {
        self.session_created_by = Some(created_by.into());
        self
    }

    fn without_timing(mut self) -> Self {
        self.include_timing = false;
        self
    }

    fn with_completed_task(mut self, name: impl Into<String>) -> Self {
        self.completed_tasks.push(name.into());
        self
    }

    fn with_inputs(mut self, inputs: Inputs) -> Self {
        self.inputs = Some(inputs);
        self
    }

    fn with_outputs(mut self, outputs: Outputs) -> Self {
        self.outputs = outputs;
        self
    }

    fn with_task_log(mut self, log: ScrubbedLog) -> Self {
        self.task_logs.push(log);
        self.opts.include_log_contents = true;
        self
    }

    fn metadata_text(&self) -> String {
        std::fs::read_to_string(self.run_dir.root().join(METADATA_FILE)).unwrap()
    }

    /// Evaluate the workspace and return the generated `ro-crate-metadata.json`
    /// contents.
    async fn run(&self) -> serde_json::Value {
        let source_wdl = self.dir.path().join(SOURCE_WDL);
        let source = Source::from_str(source_wdl.to_str().unwrap()).unwrap();
        let document = analyze_singular_source(
            &source,
            None,
            Default::default(),
            Default::default(),
            None,
            Default::default(),
            false,
        )
        .await
        .expect("analysis should succeed");

        let is_workflow = document.local_workflow_by_name(TARGET_NAME).is_some();
        let target = if is_workflow {
            Target::Workflow(TARGET_NAME.to_string())
        } else {
            Target::Task(TARGET_NAME.to_string())
        };

        let now = Utc::now();
        let session = self.session_created_by.as_ref().map(|created_by| Session {
            uuid: Uuid::new_v4(),
            subcommand: SprocketCommand::Run,
            created_by: created_by.clone(),
            created_at: now,
            heartbeat_at: None,
        });

        let run = Run {
            uuid: Uuid::new_v4(),
            session_uuid: session.as_ref().map_or_else(Uuid::new_v4, |s| s.uuid),
            name: "tiny-run".to_string(),
            source: SOURCE_WDL.to_string(),
            target: Some(TARGET_NAME.to_string()),
            status: RunStatus::Completed,
            inputs: "{}".to_string(),
            outputs: Some("{}".to_string()),
            error: None,
            directory: Some(self.run_dir.root().display().to_string()),
            index_directory: None,
            backend: None,
            transfer_totals: None,
            started_at: self.include_timing.then_some(now),
            completed_at: self.include_timing.then_some(now),
            created_at: now,
        };

        let tasks: Vec<Task> = self
            .completed_tasks
            .iter()
            .map(|name| Task {
                name: name.clone(),
                run_uuid: run.uuid,
                status: TaskStatus::Completed,
                exit_status: Some(0),
                error: None,
                call_id: None,
                attempt: 0,
                constraints: None,
                retry_cause: None,
                utilization: None,
                submitted_at: None,
                external_id: None,
                created_at: now,
                started_at: Some(now),
                completed_at: Some(now),
            })
            .collect();

        let default_inputs = if is_workflow {
            Inputs::Workflow(WorkflowInputs::default())
        } else {
            Inputs::Task(TaskInputs::default())
        };
        let inputs = self.inputs.as_ref().unwrap_or(&default_inputs);

        let ctx = RunCrateContext {
            run: &run,
            session: session.as_ref(),
            document: &document,
            target: &target,
            inputs,
            outputs: &self.outputs,
            run_dir: &self.run_dir,
            tasks: &tasks,
            task_logs: &self.task_logs,
            engine: EngineInfo::from_build(),
        };

        write_run_crate(&ctx, &self.opts).expect("should write the crate");

        serde_json::from_str(&self.metadata_text()).unwrap()
    }
}

#[test]
fn options_from_flags_maps_correctly() {
    let o = RoCrateOptions::from_flags(true, false, false, false);
    assert!(o.enabled && o.checksums && o.localize && !o.strict && !o.include_log_contents);
    let off = RoCrateOptions::disabled();
    assert!(!off.enabled && !off.include_log_contents);
}

#[test]
fn validation_rejects_crate_without_required_entities() {
    let crate_ = rocraters::ro_crate::rocrate::RoCrate {
        context: rocraters::ro_crate::rocrate::RoCrateContext::ReferenceContext(
            ROCRATE_CONTEXT.to_string(),
        ),
        graph: Vec::new(),
    };
    assert!(validate(&crate_).is_err());
}

#[test]
fn validation_rejects_dangling_reference() {
    let stub = |id: &str| {
        GraphVector::ContextualEntity(ContextualEntity {
            id: id.to_string(),
            type_: DataType::Term("Thing".to_string()),
            dynamic_entity: None,
        })
    };
    let mut graph = vec![stub(METADATA_FILE), stub("./"), stub(WORKFLOW_ID)];
    // `#run` references an entity that is never defined.
    graph.push(GraphVector::ContextualEntity(ContextualEntity {
        id: "#run".to_string(),
        type_: DataType::Term("CreateAction".to_string()),
        dynamic_entity: Some(
            [(
                "agent".to_string(),
                EntityValue::EntityId(Id::Id("#ghost".to_string())),
            )]
            .into_iter()
            .collect(),
        ),
    }));
    let crate_ = rocraters::ro_crate::rocrate::RoCrate {
        context: rocraters::ro_crate::rocrate::RoCrateContext::ReferenceContext(
            ROCRATE_CONTEXT.to_string(),
        ),
        graph,
    };
    let err = validate(&crate_).unwrap_err();
    assert!(err.to_string().contains("dangling"), "{err}");
}

/// End-to-end: analyze a tiny workflow, build a `RunCrateContext` from
/// hand-built provenance, and assert the written crate is well-formed. Uses
/// the real analyzer; no execution backend (and thus no Docker) is
/// required.
#[tokio::test]
async fn writes_workflow_run_crate_end_to_end() {
    let mut workflow_inputs = WorkflowInputs::default();
    workflow_inputs.set("greeting", Value::from("hi".to_string()));
    let scrubbed = RedactionPolicy.scrub("authorization: Bearer abc.def\n");

    let workspace = Workspace::new(Documents {
        source: r#"version 1.4

import "tasks.wdl" as tasks

workflow target {
    input {
        String greeting = "hi"
    }

    call tasks.echo {
        input:
            greeting = greeting
    }

    output {
        String message = echo.message
    }
}
"#,
        imports: vec![(
            "tasks.wdl",
            r#"version 1.4

task echo {
    input {
        String greeting
    }

    command <<<
        echo "~{greeting}"
    >>>

    output {
        String message = read_string(stdout())
    }
}
"#,
        )],
    })
    .with_session("tester")
    .with_completed_task("echo")
    .with_inputs(Inputs::Workflow(workflow_inputs))
    .with_outputs(Outputs::from_iter([(
        "message".to_string(),
        Value::from("hi".to_string()),
    )]))
    .with_task_log(ScrubbedLog {
        task_name: "echo".to_string(),
        stdout: Some(scrubbed.text),
        stderr: None,
    });

    let json = workspace.run().await;
    let text = workspace.metadata_text();
    let graph = json["@graph"].as_array().expect("@graph array");
    let run_action = graph
        .iter()
        .find(|e| e["@id"] == "#run")
        .expect("#run entity");
    assert_eq!(run_action["@type"], "CreateAction");

    for marker in [
        "https://w3id.org/ro/wfrun/process/0.1",
        "https://w3id.org/ro/wfrun/workflow/0.1",
        "https://w3id.org/ro/wfrun/provenance/0.1",
        "https://w3id.org/workflowhub/workflow-ro-crate/1.0",
        ROCRATE_CONTEXT,
        WFRUN_CONTEXT,
    ] {
        assert!(text.contains(marker), "crate should reference `{marker}`");
    }
    let compact = text.split_whitespace().collect::<String>();
    assert!(compact.contains("\"input\":[{\"@id\":\"#param-in-greeting\"}]"));
    assert!(compact.contains("\"output\":[{\"@id\":\"#param-out-message\"}]"));
    assert!(compact.contains("\"exampleOfWork\":{\"@id\":\"#param-in-greeting\"}"));
    assert!(compact.contains("\"exampleOfWork\":{\"@id\":\"#param-out-message\"}"));
    assert!(compact.contains("\"valueRequired\":false"));
    assert!(compact.contains(
        "\"@type\":[\"File\",\"SoftwareSourceCode\",\"ComputationalWorkflow\",\"HowTo\"]"
    ));
    assert!(compact.contains("\"step\":[{\"@id\":\"#step-echo\"}]"));
    assert!(compact.contains("\"object\":[{\"@id\":\"#control-echo\"}]"));

    let workflow = graph
        .iter()
        .find(|e| e["@id"] == WORKFLOW_ID)
        .expect("workflow entity");
    let workflow_has_part = workflow["hasPart"].as_array().expect("workflow hasPart");
    assert!(workflow_has_part.iter().any(|p| p["@id"] == "#tool-echo"));
    assert!(
        workflow_has_part
            .iter()
            .all(|p| p["@id"] != "workflow/tasks.wdl")
    );
    let root = graph
        .iter()
        .find(|e| e["@id"] == "./")
        .expect("root entity");
    let root_has_part = root["hasPart"].as_array().expect("root hasPart");
    assert!(
        root_has_part
            .iter()
            .any(|p| p["@id"] == "workflow/tasks.wdl")
    );
    assert!(
        root_has_part
            .iter()
            .any(|p| p["@id"] == "logs/echo/stdout.log")
    );
    let log_file = graph
        .iter()
        .find(|e| e["@id"] == "logs/echo/stdout.log")
        .expect("stdout log entity");
    assert_eq!(log_file["@type"], "File");
    assert_eq!(log_file["about"]["@id"], "#task-echo");
    let log_text =
        std::fs::read_to_string(workspace.run_dir().root().join("logs/echo/stdout.log")).unwrap();
    assert!(log_text.contains("[REDACTED]"));
    assert!(!log_text.contains("abc.def"));

    // The WDL source is materialized into the crate.
    assert!(workspace.run_dir().root().join(WORKFLOW_ID).exists());
}

/// Unknown timing and an unknown submitter are omitted, not fabricated.
#[tokio::test]
async fn omits_unknown_timing_and_agent() {
    let workspace = Workspace::new(Documents {
        source: r#"version 1.4

workflow target {
    output {
    }
}
"#,
        imports: Vec::new(),
    })
    .without_timing();

    workspace.run().await;

    let text = workspace.metadata_text();
    assert!(!text.contains("startTime"), "must not fabricate startTime");
    assert!(!text.contains("endTime"), "must not fabricate endTime");
    assert!(!text.contains("#agent"), "must not fabricate an agent");
    assert!(!text.contains("unknown"), "must not invent an agent name");
    assert!(
        !text.contains(PROVENANCE_RUN_CRATE_PROFILE),
        "must not claim \"Provenance Run Crate\" without task steps"
    );
    // The required root `datePublished` is still present (a real
    // timestamp).
    assert!(text.contains("datePublished"));
    assert!(
        !workspace.run_dir().root().join("logs").exists(),
        "empty task logs must not materialize a logs directory"
    );
}

/// A direct task target emits a Process Run Crate: no
/// `ComputationalWorkflow` type, no workflow profile, no `OrganizeAction`.
#[tokio::test]
async fn task_target_emits_process_crate() {
    let workspace = Workspace::new(Documents {
        source: r#"version 1.4

task target {
    command <<<>>>

    output {
        String message = "hi"
    }
}
"#,
        imports: Vec::new(),
    });

    workspace.run().await;

    let text = workspace.metadata_text();
    assert!(
        !text.contains("ComputationalWorkflow"),
        "a task target must not claim to be a workflow"
    );
    assert!(text.contains(PROCESS_PROFILE));
    assert!(
        !text.contains(WORKFLOW_RO_CRATE_PROFILE),
        "a task target must not claim the Workflow RO-Crate profile"
    );
    assert!(
        !text.contains("OrganizeAction"),
        "a single task has no orchestration action"
    );
}

/// A `File` input is localized under `inputs/`, listed in the root
/// `hasPart`, and linked to its `FormalParameter` via `exampleOfWork`.
#[tokio::test]
async fn localizes_file_input_end_to_end() {
    let workspace = Workspace::new(Documents {
        source: r#"version 1.4

workflow target {
    input {
        File reads
    }

    output {
    }
}
"#,
        imports: Vec::new(),
    });
    // The input file lives outside the run directory, so it is localized.
    let reads = workspace.write_file("reads.bam", b"BAM");
    let mut wi = WorkflowInputs::default();
    wi.set("reads", PrimitiveValue::new_file(reads.to_str().unwrap()));
    let workspace = workspace.with_inputs(Inputs::Workflow(wi));

    let json = workspace.run().await;

    // The file was copied into the crate under `inputs/`.
    assert!(
        workspace
            .run_dir()
            .root()
            .join("inputs/reads/reads.bam")
            .exists()
    );

    let graph = json["@graph"].as_array().unwrap();

    let file = graph
        .iter()
        .find(|e| e["@id"] == "inputs/reads/reads.bam")
        .expect("localized file entity");
    assert_eq!(file["@type"], "File");
    assert_eq!(file["exampleOfWork"]["@id"], "#param-in-reads");

    let root = graph.iter().find(|e| e["@id"] == "./").unwrap();
    let has_part = root["hasPart"].as_array().unwrap();
    assert!(
        has_part
            .iter()
            .any(|p| p["@id"] == "inputs/reads/reads.bam"),
        "localized input should be in root hasPart"
    );
}

#[tokio::test]
async fn extracts_meta_description() {
    // `workflow` target
    let workspace = Workspace::new(Documents {
        source: r#"version 1.4

workflow target {
    meta {
        description: "A super important workflow."
    }
}
"#,
        imports: Vec::new(),
    });

    let json = workspace.run().await;
    let graph = json["@graph"].as_array().unwrap();

    let workflow = graph.iter().find(|e| e["@id"] == WORKFLOW_ID).unwrap();
    assert_eq!(workflow["description"], "A super important workflow.");

    // `task` target

    let workspace = Workspace::new(Documents {
        source: r#"version 1.4

task target {
    meta {
        description: "A super important task."
    }

    command <<<>>>
}
"#,
        imports: Vec::new(),
    });

    let json = workspace.run().await;
    let graph = json["@graph"].as_array().unwrap();

    let workflow = graph.iter().find(|e| e["@id"] == WORKFLOW_ID).unwrap();
    assert_eq!(workflow["description"], "A super important task.");

    let root = graph.iter().find(|e| e["@id"] == "./").unwrap();
    assert_eq!(root["description"], "A super important task.");
}

#[tokio::test]
async fn extracts_doc_comment_description() {
    // `workflow` target
    let workspace = Workspace::new(Documents {
        source: r#"version 1.4

## A super important workflow.
workflow target {}
"#,
        imports: Vec::new(),
    });

    let json = workspace.run().await;
    let graph = json["@graph"].as_array().unwrap();

    let workflow = graph.iter().find(|e| e["@id"] == WORKFLOW_ID).unwrap();
    assert_eq!(workflow["description"], "A super important workflow.");

    let root = graph.iter().find(|e| e["@id"] == "./").unwrap();
    assert_eq!(root["description"], "A super important workflow.");

    // `task` target

    let workspace = Workspace::new(Documents {
        source: r#"version 1.4

## A super important task.
task target {
    command <<<>>>
}
"#,
        imports: Vec::new(),
    });

    let json = workspace.run().await;
    let graph = json["@graph"].as_array().unwrap();

    let workflow = graph.iter().find(|e| e["@id"] == WORKFLOW_ID).unwrap();
    assert_eq!(workflow["description"], "A super important task.");

    let root = graph.iter().find(|e| e["@id"] == "./").unwrap();
    assert_eq!(root["description"], "A super important task.");
}

#[tokio::test]
async fn extracts_imported_callable_descriptions() {
    let workspace = Workspace::new(Documents {
        source: r#"version 1.4

import "tasks.wdl"

workflow target {
    meta {
        description: "A super important workflow."
    }

    call tasks.echo
}
"#,
        imports: vec![(
            "tasks.wdl",
            r#"version 1.4

task target_task {
    meta {
        description: "A super important task."
    }

    command <<<>>>
}
"#,
        )],
    })
        .with_completed_task("target_task");

    let json = workspace.run().await;
    let graph = json["@graph"].as_array().unwrap();

    let tool = graph.iter().find(|e| e["@id"] == "#tool-target_task").unwrap();
    assert_eq!(tool["description"], "A super important task.");
}
