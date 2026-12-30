//! Implementation of the `inputs` command.

use std::collections::HashSet;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use clap::Parser;
use indexmap::IndexMap;
use serde_json::Map;
use serde_json::Value;
use serde_yaml_ng;
use wdl::analysis::Document;
use wdl::analysis::types::CallKind;
use wdl::ast::AstNode;
use wdl::ast::AstToken;
use wdl::ast::v1::Ast;
use wdl::ast::v1::Decl;
use wdl::ast::v1::Expr;
use wdl::ast::v1::InputSection;
use wdl::ast::v1::LiteralExpr;
use wdl::ast::v1::StringPart;
use wdl::ast::v1::TaskDefinition;

use crate::Config;
use crate::analysis::Source;
use crate::analysis::analyze_singular_source;
use crate::commands::CommandOutput;
use crate::commands::CommandResult;
use crate::system::v1::exec::Target;

/// Arguments for the `inputs` subcommand.
#[derive(Parser, Debug)]
pub struct Args {
    /// A source WDL document, URL, or a WDL module directory containing a
    /// `module.json`.
    #[arg(value_name = "SOURCE")]
    pub source: Source,

    /// The name of the task or workflow for which to generate inputs.
    #[clap(short, long, value_name = "NAME")]
    pub target: Option<String>,

    /// Show inputs with non-literal default values.
    #[arg(long, conflicts_with = "type_signatures")]
    pub show_non_literals: bool,

    /// Hide inputs with default values.
    #[arg(long, conflicts_with = "show_non_literals")]
    pub hide_defaults: bool,

    /// Generate inputs for all tasks called in the workflow.
    #[arg(long)]
    pub nested_inputs: bool,

    /// Render all input values as their type signature.
    #[arg(long, conflicts_with = "show_non_literals")]
    pub type_signatures: bool,

    /// Output the template as a YAML file.
    #[arg(long)]
    pub yaml: bool,
}

/// An input key.
#[derive(Clone, Debug)]
pub struct Key(Vec<String>);

impl Key {
    /// Creates a new key with a preinitialized value.
    pub fn new(value: String) -> Self {
        Self(vec![value])
    }

    /// Pushes a value into the key.
    pub fn push(mut self, value: impl Into<String>) -> Self {
        self.0.push(value.into());
        self
    }

    /// Joins the key using `.` as the delimiter.
    pub fn join(self) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }

        Some(self.0.join("."))
    }
}

/// An input processor.
#[derive(Debug)]
pub struct InputProcessor {
    /// The results of the input processing.
    pub(super) results: IndexMap<String, Decl>,

    /// Whether or not to include nested inputs.
    include_nested_inputs: bool,

    /// Whether or not to show expressions.
    show_expressions: bool,

    /// Whether or not to include defaults.
    hide_defaults: bool,

    /// Whether or not to render all values as type signatures.
    type_signatures: bool,
}

impl InputProcessor {
    /// Creates a new input processor.
    pub fn new(
        include_nested_inputs: bool,
        show_expressions: bool,
        hide_defaults: bool,
        type_signatures: bool,
    ) -> Self {
        Self {
            results: Default::default(),
            include_nested_inputs,
            show_expressions,
            hide_defaults,
            type_signatures,
        }
    }

    /// Processes the inputs of the selected target.
    pub(super) fn target(&mut self, document: &Document, ast: &Ast, target: &Target) -> Result<()> {
        let namespace = Key::new(target.name().to_owned());
        match target {
            Target::Workflow(name) => {
                let workflow = ast
                    .workflows()
                    .find(|workflow| workflow.name().text() == name)
                    .expect("selected workflow should exist");
                self.workflow(
                    namespace,
                    document,
                    document
                        .local_workflow_by_name(name)
                        .expect("selected workflow should exist"),
                    &workflow,
                )?;
            }
            Target::Task(name) => {
                let task = ast
                    .tasks()
                    .find(|task| task.name().text() == name)
                    .expect("selected task should exist");
                self.task(namespace, &task, &Default::default());
            }
        };
        Ok(())
    }

    /// Consumes `self` and returns the inner results.
    pub fn into_inner(self) -> Map<String, Value> {
        self.results
            .iter()
            .filter_map(|(key, decl)| {
                let value = match decl {
                    Decl::Bound(decl) if !self.hide_defaults => {
                        let expr = decl.expr();
                        if self.type_signatures {
                            Value::from(format!("{}", decl.ty()))
                        } else if let Some(value) = self.expression(&expr) {
                            value
                        } else if self.show_expressions {
                            Value::from(format!(
                                "{ty} <NON-LITERAL: `{expr}`>",
                                ty = decl.ty(),
                                expr = expr.text()
                            ))
                        } else {
                            return None;
                        }
                    }
                    Decl::Unbound(decl) => {
                        let ty = decl.ty();
                        if ty.is_optional() && self.hide_defaults {
                            return None;
                        }
                        if self.type_signatures {
                            Value::from(format!("{ty}"))
                        } else if ty.is_optional() {
                            Value::Null
                        } else {
                            Value::String(format!("{ty} <REQUIRED>"))
                        }
                    }
                    _ => return None,
                };
                Some((key.clone(), value))
            })
            .collect()
    }

    /// Processes an expression.
    fn expression(&self, expr: &Expr) -> Option<Value> {
        let literal_to_value = |literal: &LiteralExpr| -> Option<Value> {
            match literal {
                LiteralExpr::Boolean(b) => Some(Value::Bool(b.value())),
                LiteralExpr::Float(f) => match f.value() {
                    Some(f) => Some(Value::from(f)),
                    None if self.show_expressions => {
                        Some(Value::from("Float <DEFAULT IS OUT OF RANGE>"))
                    }
                    None => None,
                },
                LiteralExpr::Integer(i) => match i.value() {
                    Some(i) => Some(Value::Number(i.into())),
                    None if self.show_expressions => {
                        Some(Value::from("Int <DEFAULT IS OUT OF RANGE>"))
                    }
                    None => None,
                },
                LiteralExpr::None(_) => Some(Value::Null),
                LiteralExpr::String(s) => match s.text() {
                    Some(text) => Some(Value::from(text.text())),
                    None if self.show_expressions => {
                        let merged_parts = s
                            .parts()
                            .map(|p| match p {
                                StringPart::Placeholder(placeholder) => {
                                    placeholder.text().to_string()
                                }
                                StringPart::Text(text) => {
                                    let mut buff = String::new();
                                    text.unescape_to(&mut buff);
                                    buff
                                }
                            })
                            .collect::<String>();
                        Some(Value::String(format!(
                            "String <NON-LITERAL: `{merged_parts}`>"
                        )))
                    }
                    None => None,
                },
                LiteralExpr::Array(a) => {
                    let mut values = vec![];
                    for elem in a.elements() {
                        if let Some(val) = self.expression(&elem) {
                            values.push(val);
                        } else if self.show_expressions {
                            values.push(Value::String(format!(
                                "<NON-LITERAL: `{expr}`>",
                                expr = elem.text()
                            )))
                        } else {
                            values.push(Value::from("<OMITTED>"))
                        }
                    }
                    Some(Value::from(values))
                }
                LiteralExpr::Pair(p) => {
                    let (left, right) = p.exprs();

                    let mut map = Map::new();
                    if let Some(left) = self.expression(&left) {
                        map.insert("left".to_string(), left);
                    } else if self.show_expressions {
                        map.insert(
                            "left".to_string(),
                            Value::String(format!("<NON-LITERAL: `{expr}`>", expr = left.text())),
                        );
                    } else {
                        map.insert("left".to_string(), Value::from("<OMITTED>"));
                    }
                    if let Some(right) = self.expression(&right) {
                        map.insert("right".to_string(), right);
                    } else if self.show_expressions {
                        map.insert(
                            "right".to_string(),
                            Value::String(format!("<NON-LITERAL: `{expr}`>", expr = right.text())),
                        );
                    } else {
                        map.insert("right".to_string(), Value::from("<OMITTED>"));
                    }
                    Some(Value::Object(map))
                }
                LiteralExpr::Map(m) => {
                    let mut map = Map::new();
                    let mut bad_key_counter = 0_usize;
                    for item in m.items() {
                        let (key, val) = item.key_value();
                        let key = if let Some(literal) = key.as_literal()
                            && let Some(string) = literal.as_string()
                            && let Some(text) = string.text()
                        {
                            text.text().to_string()
                        } else {
                            bad_key_counter += 1;
                            format!("<OMITTED_{bad_key_counter}>")
                        };
                        if let Some(val) = self.expression(&val) {
                            map.insert(key, val);
                        } else {
                            map.insert(key, Value::from("<OMITTED>"));
                        }
                    }
                    Some(Value::Object(map))
                }
                LiteralExpr::Struct(s) => {
                    let mut map = Map::new();
                    for item in s.items() {
                        let (key, val) = item.name_value();
                        if let Some(val) = self.expression(&val) {
                            map.insert(key.text().to_string(), val);
                        } else if self.show_expressions {
                            map.insert(
                                key.text().to_string(),
                                Value::String(format!(
                                    "<NON-LITERAL: `{expr}`>",
                                    expr = val.text()
                                )),
                            );
                        } else {
                            map.insert(key.text().to_string(), Value::from("<OMITTED>"));
                        }
                    }
                    Some(Value::Object(map))
                }
                LiteralExpr::Object(o) => {
                    let mut map = Map::new();
                    for item in o.items() {
                        let (key, val) = item.name_value();
                        if let Some(val) = self.expression(&val) {
                            map.insert(key.text().to_string(), val);
                        } else if self.show_expressions {
                            map.insert(
                                key.text().to_string(),
                                Value::String(format!(
                                    "<NON-LITERAL: `{expr}`>",
                                    expr = val.text()
                                )),
                            );
                        } else {
                            map.insert(key.text().to_string(), Value::from("<OMITTED>"));
                        }
                    }
                    Some(Value::Object(map))
                }
                _ => unreachable!("unexpected literal expression"),
            }
        };

        if let Some(literal) = expr.as_literal() {
            return literal_to_value(literal);
        };

        // attempt to recover negation expressions for numbers
        if let Some(negation) = expr.as_negation() {
            let positive_val = self.expression(&negation.operand())?;
            if let Some(num) = positive_val.as_number()
                && let Some(i) = num.as_i64()
            {
                return Some(Value::from(-i));
            }
            if let Some(num) = positive_val.as_number()
                && let Some(f) = num.as_f64()
            {
                return Some(Value::from(-f));
            }
        }
        None
    }

    /// Processes an input section.
    fn input_section(&mut self, namespace: Key, input_section: InputSection) {
        for decl in input_section.declarations() {
            let key = namespace
                .clone()
                .push(decl.name().text())
                .join()
                .expect("key to join");
            self.results.insert(key, decl);
        }
    }

    /// Processes a task.
    pub(super) fn task(
        &mut self,
        namespace: Key,
        task: &TaskDefinition,
        specified: &HashSet<String>,
    ) {
        if let Some(inputs) = task.input() {
            self.input_section(namespace.clone(), inputs);

            // Any inputs specified by the call itself cannot be overridden.
            specified.iter().for_each(|s| {
                let key = namespace.clone().push(s).join().expect("key to join");
                self.results.shift_remove(&key);
            });
        }
    }

    /// Processes a workflow.
    pub(super) fn workflow(
        &mut self,
        namespace: Key,
        document: &Document,
        analysis_wf: &wdl::analysis::document::Workflow,
        ast_wf: &wdl::ast::v1::WorkflowDefinition,
    ) -> Result<()> {
        if let Some(inputs) = ast_wf.input() {
            self.input_section(namespace.clone(), inputs);
        }

        if self.include_nested_inputs && analysis_wf.allows_nested_inputs() {
            // Sort the calls so that the output order is deterministic
            let mut calls = analysis_wf.calls().iter().collect::<Vec<_>>();
            calls.sort_by_key(|(name, _)| name.as_str());

            for (call_name, call) in calls {
                let namespace = namespace.clone().push(call_name);

                match call.kind() {
                    CallKind::Task => {
                        let (document, name) = resolve_call(document, call)?;
                        let specified = call.specified();

                        let ast = document
                            .root()
                            .ast_with_version_fallback(document.config().fallback_version())
                            .into_v1()
                            .ok_or(anyhow!(
                                "non-v1 WDL document `{}` cannot be processed with this subcommand",
                                document.uri()
                            ))?;

                        let task = ast
                            .tasks()
                            .find(|task| task.name().text() == name)
                            .with_context(|| {
                                format!(
                                    "task `{name}` was not found in the AST for document \
                                     `{document}`",
                                    document = document.uri()
                                )
                            })?;

                        self.task(namespace, &task, specified);
                    }
                    CallKind::Workflow => {
                        let (document, name) = resolve_call(document, call)?;
                        let specified = call.specified();

                        let analysis_wf =
                            document.local_workflow_by_name(name).with_context(|| {
                                format!(
                                    "workflow `{name}` was not found in document `{document}`",
                                    document = document.uri()
                                )
                            })?;

                        let ast = document
                            .root()
                            .ast_with_version_fallback(document.config().fallback_version())
                            .into_v1()
                            .ok_or(anyhow!(
                                "non-v1 WDL document `{}` cannot be processed with this subcommand",
                                document.uri()
                            ))?;

                        let workflow = ast
                            .workflows()
                            .find(|workflow| workflow.name().text() == name)
                            .with_context(|| {
                                format!(
                                    "workflow `{name}` was not found in the AST for document \
                                     `{document}`",
                                    document = document.uri()
                                )
                            })?;

                        self.workflow(namespace.clone(), document, analysis_wf, &workflow)?;

                        // Any inputs specified by the workflow itself cannot be
                        // overridden.
                        specified.iter().for_each(|s| {
                            let key = namespace.clone().push(s).join().expect("key to join");
                            self.results.shift_remove(&key);
                        });
                    }
                }
            }
        }

        Ok(())
    }
}

/// Resolves a call to the document defining its target and the target's name
/// in that document.
fn resolve_call<'a>(
    document: &'a Document,
    call: &'a wdl::analysis::types::CallType,
) -> Result<(&'a Document, &'a str)> {
    let base = match call.namespace() {
        Some(namespace) => document
            .namespace(namespace)
            .with_context(|| format!("namespace `{namespace}` was not found"))?
            .document(),
        None => document,
    };

    Ok(match call.kind() {
        CallKind::Task => base
            .imported_task_by_name(call.name())
            .map(|task| (task.document(), task.name()))
            .unwrap_or((base, call.name())),
        CallKind::Workflow => base
            .imported_workflow_by_name(call.name())
            .map(|workflow| (workflow.document(), workflow.name()))
            .unwrap_or((base, call.name())),
    })
}

/// Displays the input schema for a WDL document.
pub async fn inputs(args: Args, config: Config, output: CommandOutput) -> CommandResult<()> {
    let report_mode = config.common.report_mode;
    let source = match args.source {
        Source::Directory(ref dir) => crate::analysis::resolve_module_entrypoint(dir)?,
        ref other => other.clone(),
    };

    let document = analyze_singular_source(
        &source,
        config.common.wdl.fallback_version.into(),
        config.modules,
        config.common.wdl.feature_flags,
        config.common.ignore_filename(),
        report_mode,
        output.colorize(),
    )
    .await?;

    let mut processor = InputProcessor::new(
        args.nested_inputs,
        args.show_non_literals,
        args.hide_defaults,
        args.type_signatures,
    );

    let ast = document
        .root()
        .ast_with_version_fallback(document.config().fallback_version())
        .into_v1()
        .ok_or(anyhow!(
            "non-v1 WDL document `{}` cannot be processed with this subcommand",
            document.uri()
        ))?;

    if let Some(target) = args.target {
        let namespace = Key::new(target.to_owned());

        match (
            document.local_task_by_name(&target),
            document.local_workflow_by_name(&target),
        ) {
            (Some(_), _) => {
                let task = ast
                    .tasks()
                    .find(|task| task.name().text() == target)
                    // SAFETY: we just checked that a task with this name should
                    // be found, so this should always unwrap.
                    .unwrap();

                processor.task(namespace, &task, &Default::default());
            }
            (None, Some(analysis_wf)) => {
                if !analysis_wf.allows_nested_inputs() && args.nested_inputs {
                    return Err(anyhow!("workflow `{target}` does not allow nested inputs").into());
                }

                let ast_wf = ast
                    .workflows()
                    .find(|workflow| workflow.name().text() == target)
                    // SAFETY: we just checked that a workflow with this name should
                    // be found, so this should always unwrap.
                    .unwrap();

                processor.workflow(namespace, &document, analysis_wf, &ast_wf)?;
            }
            (None, None) => {
                return Err(anyhow!(
                    "no task or workflow with name `{target}` was found in document `{path}`",
                    path = document.path()
                )
                .into());
            }
        }
    } else {
        let mut workflows = document.local_workflows();
        let analysis_wf = workflows.next();
        if workflows.next().is_some() {
            return Err(anyhow!(
                "document `{path}` contains more than one workflow: use the `--target` option to \
                 refer to a specific workflow by name",
                path = document.path()
            )
            .into());
        }

        if let Some(analysis_wf) = analysis_wf {
            let name = analysis_wf.name().to_owned();

            if !analysis_wf.allows_nested_inputs() && args.nested_inputs {
                return Err(anyhow!("workflow `{name}` does not allow nested inputs").into());
            }

            let namespace = Key::new(name.clone());

            let ast_wf = ast
                .workflows()
                .find(|workflow| workflow.name().text() == name)
                // SAFETY: we just checked that a workflow with this name should
                // be found, so this should always unwrap.
                .unwrap();

            processor.workflow(namespace, &document, analysis_wf, &ast_wf)?;
        } else {
            let mut tasks = document.local_tasks();
            let first = tasks.next();
            if tasks.next().is_some() {
                return Err(anyhow!(
                    "document `{path}` contains more than one task: use the `--target` option to \
                     refer to a specific task by name",
                    path = document.path()
                )
                .into());
            } else if let Some(task) = first {
                let namespace = Key::new(task.name().to_string());

                let task = ast
                    .tasks()
                    .find(|t| t.name().text() == task.name())
                    // SAFETY: the task should be present, so this should always unwrap.
                    .unwrap();

                processor.task(namespace, &task, &Default::default());
            } else {
                return Err(anyhow!(
                    "document `{path}` contains no workflow or task",
                    path = document.path()
                )
                .into());
            }
        }
    }

    let inputs = processor.into_inner();

    if args.yaml {
        let yaml = serde_yaml_ng::to_string(&inputs).context("failed to serialize inputs")?;
        output.payload(yaml);
    } else {
        let json = serde_json::to_string_pretty(&inputs).context("failed to serialize inputs")?;
        output.payload(json);
    }

    Ok(())
}
