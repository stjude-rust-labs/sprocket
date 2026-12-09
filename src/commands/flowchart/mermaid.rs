//! Rendering of workflows as `Mermaid` flowchart diagrams.

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt::Write as _;

use indexmap::IndexMap;
use indexmap::IndexSet;
use petgraph::Direction;
use petgraph::graph::DiGraph;
use petgraph::graph::NodeIndex;
use wdl::analysis::Diagnostics;
use wdl::analysis::Document;
use wdl::analysis::document::MaybeImported;
use wdl::analysis::eval::v1::WorkflowGraphBuilder;
use wdl::analysis::eval::v1::WorkflowGraphNode;
use wdl::ast::Ast;
use wdl::ast::AstNode as _;
use wdl::ast::AstToken as _;
use wdl::ast::SyntaxKind;
use wdl::ast::SyntaxNode;
use wdl::ast::v1::ConditionalStatementClauseKind;
use wdl::ast::v1::Expr;
use wdl::ast::v1::NameRefExpr;
use wdl::ast::v1::WorkflowDefinition;
use wdl::ast::v1::WorkflowStatement;

/// Four-space indent used at the top level of the flowchart body.
const INDENT: &str = "    ";

/// Renders a workflow definition as a `Mermaid` flowchart diagram string.
pub fn render(workflow: &WorkflowDefinition, doc: &Document, max_depth: Option<usize>) -> String {
    let mut out = String::new();
    let name = workflow.name().text().to_owned();

    // SAFETY: `write!` on `String` never fails.
    writeln!(out, "---").unwrap();
    writeln!(out, "title: {name}").unwrap();
    writeln!(out, "---").unwrap();
    writeln!(out, "flowchart TD").unwrap();

    let statements: Vec<_> = workflow.statements().collect();
    let mut ctx = MermaidCtx {
        dependencies: build_dependencies(workflow, doc),
        built: HashSet::from([workflow_key(doc, workflow)]),
        max_depth,
        ..Default::default()
    };
    ctx.emit_statements(&statements, doc, &mut out, INDENT);

    out
}

/// An exit point from a node or group of nodes.
///
/// Carries an optional edge label to use when connecting this exit to the next
/// node in the graph.
#[derive(Clone)]
struct Exit {
    /// The `Mermaid` node ID of the exit point.
    id: String,
    /// Optional label to place on the edge leaving this exit.
    label: Option<String>,
}

impl Exit {
    fn unlabeled(id: String) -> Self {
        Self { id, label: None }
    }

    fn labeled(id: String, label: impl Into<String>) -> Self {
        Self {
            id,
            label: Some(label.into()),
        }
    }
}

/// The entry and exit points emitted for a workflow statement.
#[derive(Clone)]
struct Rendered {
    entry: String,
    exits: Vec<Exit>,
}

impl Rendered {
    /// Creates a rendered node for a leaf statement.
    fn node(id: String) -> Self {
        Self {
            entry: id.clone(),
            exits: vec![Exit::unlabeled(id)],
        }
    }
}

/// Counter-based context for generating unique `Mermaid` node IDs.
#[derive(Default)]
struct MermaidCtx {
    counter: usize,
    /// Workflow URI-and-name keys being expanded on the current call path.
    ///
    /// Used to stop recursive expansion while still expanding a workflow
    /// that is called more than once outside of recursion.
    call_path: HashSet<String>,
    /// Maximum recursion depth for workflow expansion. `None` means unlimited.
    max_depth: Option<usize>,
    /// Current recursion depth.
    current_depth: usize,
    /// Dependencies between visible workflow statements.
    dependencies: HashMap<SyntaxNode, IndexMap<SyntaxNode, DependencyKind>>,
    /// Workflow URI-and-name keys whose dependencies have been built.
    ///
    /// A workflow called more than once is expanded each time, but its
    /// statements (and so its dependencies) are the same syntax nodes, so the
    /// dependencies only need to be built once.
    built: HashSet<String>,
    /// Entry and exit points emitted for each visible workflow statement.
    emitted: HashMap<SyntaxNode, Rendered>,
}

/// A subgraph within the diagram.
struct SubGraph {
    /// The ID of the subgraph.
    group_id: String,
    /// The exit points emitted for the subgraph.
    exits: Vec<Exit>,
}

/// Labels for a conditional clause edge and optional subgraph.
#[derive(Copy, Clone)]
struct ClauseLabels<'a> {
    /// The label for the edge from the decision diamond.
    edge: &'a str,
    /// The label for the subgraph container.
    subgraph: &'a str,
}

impl<'a> ClauseLabels<'a> {
    /// Creates labels where edge and subgraph share the same name.
    fn same(label: &'a str) -> Self {
        Self {
            edge: label,
            subgraph: label,
        }
    }

    /// Creates labels with distinct edge and subgraph names.
    fn distinct(edge: &'a str, subgraph: &'a str) -> Self {
        Self { edge, subgraph }
    }
}

impl MermaidCtx {
    /// Returns a fresh unique node ID.
    fn next_id(&mut self) -> String {
        let id = format!("n{}", self.counter);
        self.counter += 1;
        id
    }

    /// Emits a subgraph with the given `label` containing the given
    /// sequence of workflow statements.
    fn emit_subgraph(
        &mut self,
        label: &str,
        stmts: &[WorkflowStatement],
        doc: &Document,
        out: &mut String,
        indent: &str,
    ) -> SubGraph {
        let group_id = self.next_id();
        // SAFETY: `write!` on `String` never fails.
        writeln!(out, "{indent}subgraph {group_id}[\"{label}\"]").unwrap();
        let exits = self.emit_statements(stmts, doc, out, &format!("{indent}{INDENT}"));
        // SAFETY: `write!` on `String` never fails.
        writeln!(out, "{indent}end").unwrap();

        SubGraph { group_id, exits }
    }

    /// Emits a sequence of statements and their dependency edges into `out`.
    fn emit_statements(
        &mut self,
        stmts: &[WorkflowStatement],
        doc: &Document,
        out: &mut String,
        indent: &str,
    ) -> Vec<Exit> {
        let statements: Vec<_> = stmts
            .iter()
            .filter_map(|statement| statement_key(statement).map(|key| (key, statement)))
            .collect();
        let keys: IndexSet<_> = statements.iter().map(|(key, _)| key.clone()).collect();

        for (key, statement) in &statements {
            let rendered = self.emit_statement(statement, doc, out, indent);
            self.emitted.insert(key.clone(), rendered);
        }

        let mut depended_on = IndexSet::new();

        // The evaluation graph lifts cross-scope references to the enclosing
        // statements, so the only dependencies outside this block are the
        // block's own ancestors; those are represented by the parent instead.
        for (target, _) in &statements {
            let Some(rendered) = self.emitted.get(target) else {
                continue;
            };
            let deps_in_keys: Vec<_> = self
                .dependencies
                .get(target)
                .into_iter()
                .flatten()
                .filter(|(dep, _)| keys.contains(*dep))
                .collect();

            for (dependency, kind) in deps_in_keys {
                let Some(source) = self.emitted.get(dependency) else {
                    continue;
                };
                let style = match kind {
                    DependencyKind::Direct => EdgeStyle::Solid,
                    DependencyKind::Body => EdgeStyle::Dashed,
                };
                for exit in &source.exits {
                    emit_edge(
                        out,
                        indent,
                        &exit.id,
                        &rendered.entry,
                        exit.label.as_deref(),
                        style,
                    );
                }
                depended_on.insert(dependency.clone());
            }
        }

        keys.difference(&depended_on)
            .filter_map(|key| self.emitted.get(key))
            .flat_map(|rendered| rendered.exits.clone())
            .collect()
    }

    /// Emits the statements within a conditional clause.
    ///
    /// For clauses with:
    ///
    /// * No statements, this returns an exit from `diamond_id` with the edge
    ///   label.
    /// * A single statement, the statement is emitted and connected from
    ///   `diamond_id` with the edge label.
    /// * Multiple visible statements, they are emitted in a subgraph.
    fn emit_conditional_clause(
        &mut self,
        diamond_id: &str,
        labels: ClauseLabels<'_>,
        stmts: &[WorkflowStatement],
        doc: &Document,
        out: &mut String,
        indent: &str,
    ) -> Vec<Exit> {
        let statements: Vec<_> = stmts
            .iter()
            .filter(|s| !matches!(s, WorkflowStatement::Declaration(_)))
            .collect();

        match statements.len() {
            0 => vec![Exit::labeled(diamond_id.to_owned(), labels.edge)],
            1 => {
                let stmt = statements[0];
                let rendered = self.emit_statement(stmt, doc, out, indent);
                if let Some(key) = statement_key(stmt) {
                    self.emitted.insert(key, rendered.clone());
                }
                emit_edge(
                    out,
                    indent,
                    diamond_id,
                    &rendered.entry,
                    Some(labels.edge),
                    EdgeStyle::Solid,
                );
                rendered.exits
            }
            _ => {
                let subgraph = self.emit_subgraph(labels.subgraph, stmts, doc, out, indent);
                emit_edge(
                    out,
                    indent,
                    diamond_id,
                    &subgraph.group_id,
                    Some(labels.edge),
                    EdgeStyle::Solid,
                );
                if subgraph.exits.is_empty() {
                    vec![Exit::unlabeled(subgraph.group_id)]
                } else {
                    subgraph.exits
                }
            }
        }
    }

    /// Emits a single statement into `out` and returns its exit points.
    fn emit_statement(
        &mut self,
        stmt: &WorkflowStatement,
        doc: &Document,
        out: &mut String,
        indent: &str,
    ) -> Rendered {
        match stmt {
            WorkflowStatement::Call(call) => {
                let names: Vec<_> = call.target().names().map(|n| n.text().to_owned()).collect();

                let target_str = names.join(".");
                let label = call
                    .alias()
                    .map(|a| a.name().text().to_owned())
                    .unwrap_or_else(|| {
                        // SAFETY: a call target always has at least one name
                        // component.
                        names.last().unwrap().clone()
                    });

                let callee_doc_and_wf = match names.as_slice() {
                    [ns, callable] => doc
                        .namespace(ns)
                        .and_then(|n| resolve_workflow(n.document(), callable)),
                    [callable] => resolve_workflow(doc, callable),
                    _ => None,
                };

                if let Some((callee_doc, wf_def)) = callee_doc_and_wf {
                    return self.emit_workflow_call(
                        &label,
                        &target_str,
                        &wf_def,
                        callee_doc,
                        out,
                        indent,
                    );
                }

                // Task (leaf) node.
                self.emit_call_node(&label, &target_str, out, indent)
            }

            WorkflowStatement::Scatter(scatter) => {
                let var = scatter.variable().text().to_owned();
                let procs_id = self.next_id();

                // SAFETY: `write!` on `String` never fails.
                writeln!(
                    out,
                    "{indent}{procs_id}@{{ shape: procs, label: \"scatter ({var})\" }}"
                )
                .unwrap();

                let body: Vec<_> = scatter.statements().collect();
                let subgraph =
                    self.emit_subgraph(&format!("scatter ({var})"), &body, doc, out, indent);

                emit_edge(
                    out,
                    indent,
                    &procs_id,
                    &subgraph.group_id,
                    None,
                    EdgeStyle::Solid,
                );

                Rendered {
                    entry: procs_id,
                    exits: if subgraph.exits.is_empty() {
                        vec![Exit::unlabeled(subgraph.group_id)]
                    } else {
                        subgraph.exits
                    },
                }
            }

            WorkflowStatement::Conditional(cond) => {
                let clauses: Vec<_> = cond.clauses().collect();
                let has_else = clauses
                    .iter()
                    .any(|c| c.kind() == ConditionalStatementClauseKind::Else);
                let is_multi_clause = clauses.len() > 1;

                let diamond_id = self.next_id();

                if is_multi_clause {
                    // if/else-if/else: diamond says "if", conditions go on
                    // edges. SAFETY: `write!` on `String`
                    // never fails.
                    writeln!(out, "{indent}{diamond_id}{{\"if\"}}").unwrap();

                    let mut exits = Vec::new();

                    for clause in &clauses {
                        let edge_label = match clause.kind() {
                            ConditionalStatementClauseKind::If => clause
                                .expr()
                                .map(|e| format!("if {}", expr_label(&e)))
                                .unwrap_or_else(|| "if".to_owned()),
                            ConditionalStatementClauseKind::ElseIf => clause
                                .expr()
                                .map(|e| format!("else if {}", expr_label(&e)))
                                .unwrap_or_else(|| "else if".to_owned()),
                            ConditionalStatementClauseKind::Else => "else".to_owned(),
                        };

                        let body: Vec<_> = clause.statements().collect();
                        let clause_exits = self.emit_conditional_clause(
                            &diamond_id,
                            ClauseLabels::same(&edge_label),
                            &body,
                            doc,
                            out,
                            indent,
                        );
                        exits.extend(clause_exits);
                    }

                    // Without an `else`, the diamond is also an exit via the
                    // skip path.
                    if !has_else {
                        exits.push(Exit::labeled(diamond_id.clone(), "no"));
                    }

                    Rendered {
                        entry: diamond_id,
                        exits,
                    }
                } else {
                    // Plain `if` (no else): condition in diamond, yes/no edges.
                    let condition = clauses
                        .first()
                        .and_then(|c| c.expr())
                        .map(|e| expr_label(&e))
                        .unwrap_or_default();

                    // SAFETY: `write!` on `String` never fails.
                    writeln!(out, "{indent}{diamond_id}{{\"{condition}\"}}").unwrap();

                    let body: Vec<_> = clauses
                        .first()
                        .map(|c| c.statements().collect())
                        .unwrap_or_default();
                    let mut exits = self.emit_conditional_clause(
                        &diamond_id,
                        ClauseLabels::distinct("yes", "then"),
                        &body,
                        doc,
                        out,
                        indent,
                    );

                    // The "no" path skips the body entirely.
                    exits.push(Exit::labeled(diamond_id.clone(), "no"));

                    Rendered {
                        entry: diamond_id,
                        exits,
                    }
                }
            }

            // SAFETY: declarations are filtered out before this method is
            // called.
            WorkflowStatement::Declaration(_) => unreachable!(),
        }
    }

    /// Emits a leaf call node (task or unresolvable target).
    fn emit_call_node(
        &mut self,
        label: &str,
        target: &str,
        out: &mut String,
        indent: &str,
    ) -> Rendered {
        let node_id = self.next_id();

        if target == label {
            // SAFETY: `write!` on `String` never fails.
            writeln!(out, "{indent}{node_id}[\"{label}\"]").unwrap();
        } else {
            // SAFETY: `write!` on `String` never fails.
            writeln!(out, "{indent}{node_id}[\"{label}<br/><i>{target}</i>\"]").unwrap();
        }

        Rendered::node(node_id)
    }

    /// Emits a called workflow as an expanded `subgraph`, then recursively
    /// descends into its body. Falls back to a leaf node when the depth limit
    /// is reached or the workflow is already being expanded on the current
    /// call path (cycle guard).
    fn emit_workflow_call(
        &mut self,
        label: &str,
        target: &str,
        wf_def: &WorkflowDefinition,
        callee_doc: &Document,
        out: &mut String,
        indent: &str,
    ) -> Rendered {
        let cycle_key = workflow_key(callee_doc, wf_def);

        if self.max_depth.is_some_and(|max| self.current_depth >= max)
            || !self.call_path.insert(cycle_key.clone())
        {
            return self.emit_call_node(label, target, out, indent);
        }

        self.current_depth += 1;

        let subgraph_label = if target == label {
            label.to_owned()
        } else {
            format!("{label} ({target})")
        };

        let body: Vec<_> = wf_def.statements().collect();
        if self.built.insert(cycle_key.clone()) {
            self.dependencies
                .extend(build_dependencies(wf_def, callee_doc));
        }
        let subgraph = self.emit_subgraph(&subgraph_label, &body, callee_doc, out, indent);

        self.current_depth -= 1;
        self.call_path.remove(&cycle_key);

        Rendered {
            entry: subgraph.group_id.clone(),
            exits: if subgraph.exits.is_empty() {
                vec![Exit::unlabeled(subgraph.group_id)]
            } else {
                subgraph.exits
            },
        }
    }
}

/// The line style of an edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeStyle {
    /// A solid line.
    Solid,
    /// A dashed line.
    ///
    /// Used when only the body of a conditional or scatter uses the
    /// dependency.
    Dashed,
}

/// Emits a single directed edge, with an optional label.
///
/// Labels are quoted so that characters such as `|` do not end the label
/// early. Callers must pass labels that are already escaped.
fn emit_edge(
    out: &mut String,
    indent: &str,
    from: &str,
    to: &str,
    label: Option<&str>,
    style: EdgeStyle,
) {
    let arrow = match style {
        EdgeStyle::Solid => "-->",
        EdgeStyle::Dashed => "-.->",
    };

    // SAFETY: `write!` on `String` never fails.
    if let Some(lbl) = label {
        writeln!(out, "{indent}{from} {arrow}|\"{lbl}\"| {to}").unwrap();
    } else {
        writeln!(out, "{indent}{from} {arrow} {to}").unwrap();
    }
}

/// Returns a key that identifies a workflow across documents.
fn workflow_key(doc: &Document, workflow: &WorkflowDefinition) -> String {
    format!(
        "{uri}#{name}",
        uri = doc.uri(),
        name = workflow.name().text()
    )
}

/// Finds the definition of a workflow in scope of a document by name.
///
/// Workflows brought into scope by a member import (including aliased ones)
/// resolve to their definition in the document that defines them. Returns
/// `None` when the name does not refer to a workflow (e.g., it is a task).
fn resolve_workflow<'a>(
    doc: &'a Document,
    name: &str,
) -> Option<(&'a Document, WorkflowDefinition)> {
    let (doc, name) = match doc.workflow_by_name(name)? {
        MaybeImported::Local(_) => (doc, name),
        MaybeImported::Imported(workflow) => (workflow.document(), workflow.name()),
    };

    let Ast::V1(v1) = doc.root().ast() else {
        return None;
    };

    v1.workflows()
        .find(|w| w.name().text() == name)
        .map(|w| (doc, w))
}

/// How a statement depends on another statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DependencyKind {
    /// The statement itself references the dependency.
    ///
    /// For a conditional or scatter, the reference is in a condition or in
    /// the scattered expression.
    Direct,
    /// Only the body of a conditional or scatter references the dependency.
    Body,
}

/// Builds dependencies between visible statements from the evaluation graph.
fn build_dependencies(
    workflow: &WorkflowDefinition,
    doc: &Document,
) -> HashMap<SyntaxNode, IndexMap<SyntaxNode, DependencyKind>> {
    // Analysis has already reported any diagnostics for the workflow, so any
    // produced while building the graph again are ignored.
    let mut diagnostics = Diagnostics::default();
    let graph = WorkflowGraphBuilder::default().build(
        workflow,
        &mut diagnostics,
        |_| false,
        |name| doc.struct_by_name(name).is_some() || doc.enum_by_name(name).is_some(),
    );

    let mut names = HashMap::<_, Vec<_>>::new();
    for index in graph.node_indices() {
        let name = match &graph[index] {
            WorkflowGraphNode::Input(decl) | WorkflowGraphNode::Decl(decl) => decl.name(),
            WorkflowGraphNode::Call(call) => match call
                .alias()
                .map(|a| a.name())
                .or_else(|| call.target().names().last())
            {
                Some(name) => name,
                None => continue,
            },
            _ => continue,
        };
        names.entry(name.text().to_owned()).or_default().push(index);
    }

    let mut dependencies = HashMap::<_, IndexMap<_, _>>::new();
    for target_index in graph.node_indices() {
        let target_node = &graph[target_index];
        let direct = match target_node {
            WorkflowGraphNode::Call(_) => None,
            WorkflowGraphNode::Conditional(statement, _) => Some(direct_references(
                &graph,
                &names,
                statement.clauses().filter_map(|c| c.expr()),
            )),
            WorkflowGraphNode::Scatter(statement, _) => Some(direct_references(
                &graph,
                &names,
                std::iter::once(statement.expr()),
            )),
            _ => continue,
        };

        let target = target_node.inner().clone();
        let mut pending: Vec<_> = graph
            .neighbors_directed(target_index, Direction::Incoming)
            .collect();
        let mut visited = HashSet::new();

        while let Some(source_index) = pending.pop() {
            if !visited.insert(source_index) {
                continue;
            }

            let source_node = &graph[source_index];
            if !matches!(
                source_node,
                WorkflowGraphNode::Input(_)
                    | WorkflowGraphNode::Decl(_)
                    | WorkflowGraphNode::Output(_)
                    | WorkflowGraphNode::ConditionalClause(..)
            ) && source_node.inner() != &target
            {
                let source = source_node.inner();
                let kind = match &direct {
                    Some(direct) if !direct.contains(source) => DependencyKind::Body,
                    _ => DependencyKind::Direct,
                };
                dependencies
                    .entry(target.clone())
                    .or_default()
                    .insert(source.clone(), kind);
            } else {
                pending.extend(graph.neighbors_directed(source_index, Direction::Incoming));
            }
        }
    }

    dependencies
}

/// Gets the syntax nodes that the given expressions reference.
///
/// References to declarations are followed to the nodes the declarations
/// reference in turn. The ancestors of each referenced node are included, so
/// a statement is referenced when anything within it is.
fn direct_references(
    graph: &DiGraph<WorkflowGraphNode, ()>,
    names: &HashMap<String, Vec<NodeIndex>>,
    exprs: impl Iterator<Item = Expr>,
) -> HashSet<SyntaxNode> {
    let mut pending: Vec<_> = exprs
        .flat_map(|expr| expr.inner().descendants().collect::<Vec<_>>())
        .filter_map(NameRefExpr::cast)
        .filter_map(|name| names.get(name.name().text()))
        .flatten()
        .copied()
        .collect();
    let mut visited = HashSet::new();
    let mut references = HashSet::new();

    while let Some(index) = pending.pop() {
        if !visited.insert(index) {
            continue;
        }

        let node = &graph[index];
        for ancestor in node.inner().ancestors() {
            if !references.insert(ancestor) {
                break;
            }
        }
        if matches!(
            node,
            WorkflowGraphNode::Input(_) | WorkflowGraphNode::Decl(_)
        ) {
            pending.extend(graph.neighbors_directed(index, Direction::Incoming));
        }
    }

    references
}

/// Gets the syntax node that identifies a visible workflow statement.
fn statement_key(statement: &WorkflowStatement) -> Option<SyntaxNode> {
    (!matches!(statement, WorkflowStatement::Declaration(_))).then(|| statement.inner().clone())
}

/// Formats an expression for use inside a quoted `Mermaid` label.
///
/// Comments within the expression are omitted.
fn expr_label(expr: &Expr) -> String {
    let text: String = expr
        .inner()
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() != SyntaxKind::Comment)
        .map(|token| token.text().to_owned())
        .collect();
    escape(&text)
}

/// Escapes text for use inside a quoted `Mermaid` label.
///
/// Whitespace runs (including newlines) collapse to a single space, and
/// characters with special meaning become `Mermaid` entity codes. `#` is
/// escaped first because `Mermaid` treats `#...;` as an entity code.
fn escape(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('#', "#35;")
        .replace('&', "#amp;")
        .replace('"', "#quot;")
        .replace('<', "#lt;")
        .replace('>', "#gt;")
}
