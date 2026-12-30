//! Implementation of evaluation for V1 workflows.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt::Write;
use std::fs;
use std::mem;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use futures::FutureExt;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use petgraph::Direction;
use petgraph::graph::DiGraph;
use petgraph::graph::NodeIndex;
use petgraph::visit::Bfs;
use petgraph::visit::EdgeRef;
use tokio::sync::RwLock;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use tracing::trace;
use wdl_analysis::Diagnostics;
use wdl_analysis::Document;
use wdl_analysis::diagnostics::Io;
use wdl_analysis::diagnostics::only_one_namespace;
use wdl_analysis::diagnostics::recursive_workflow_call;
use wdl_analysis::diagnostics::type_is_not_array;
use wdl_analysis::diagnostics::unknown_name;
use wdl_analysis::diagnostics::unknown_namespace;
use wdl_analysis::diagnostics::unknown_task_or_workflow;
use wdl_analysis::document::ScopeUnion;
use wdl_analysis::document::Task;
use wdl_analysis::document::Workflow;
use wdl_analysis::eval::v1::WorkflowGraphBuilder;
use wdl_analysis::eval::v1::WorkflowGraphNode;
use wdl_analysis::types::ArrayType;
use wdl_analysis::types::CallType;
use wdl_analysis::types::Optional;
use wdl_analysis::types::PrimitiveType;
use wdl_analysis::types::Type;
use wdl_ast::Ast;
use wdl_ast::AstNode;
use wdl_ast::AstToken;
use wdl_ast::Diagnostic;
use wdl_ast::Span;
use wdl_ast::SupportedVersion;
use wdl_ast::v1::CallKeyword;
use wdl_ast::v1::CallStatement;
use wdl_ast::v1::ConditionalStatement;
use wdl_ast::v1::ConditionalStatementClauseKind;
use wdl_ast::v1::Decl;
use wdl_ast::v1::Expr;
use wdl_ast::v1::ScatterStatement;
use wdl_ast::v1::ValidationBlock;
use wdl_ast::version::V1;

use super::validation::evaluate_validation;
use crate::Array;
use crate::CallLocation;
use crate::CallValue;
use crate::CancellationContextState;
use crate::Coercible;
use crate::EvaluationContext;
use crate::EvaluationError;
use crate::EvaluationHttpClient;
use crate::EvaluationPath;
use crate::EvaluationResult;
use crate::HostPath;
use crate::Inputs;
use crate::Outputs;
use crate::TypeNameRefValue;
use crate::Value;
use crate::WorkflowInputs;
use crate::diagnostics::decl_evaluation_failed;
use crate::diagnostics::if_conditional_mismatch;
use crate::diagnostics::runtime_type_mismatch;
use crate::eval::Scope;
use crate::eval::ScopeIndex;
use crate::eval::ScopeRef;
use crate::tree::SyntaxNode;
use crate::tree::SyntaxToken;
use crate::v1::Evaluator;
use crate::v1::ExprEvaluator;
use crate::v1::INPUTS_FILE;
use crate::v1::OUTPUTS_FILE;
use crate::v1::write_json_file;

mod prefetch;

/// Helper for formatting a workflow or task identifier for a call statement.
fn format_id(namespace: Option<&str>, target: &str, alias: &str, scatter_index: &str) -> String {
    if alias != target {
        match namespace {
            Some(ns) => {
                format!(
                    "{ns}-{target}-{alias}{sep}{scatter_index}",
                    sep = if scatter_index.is_empty() { "" } else { "-" },
                )
            }
            None => {
                format!(
                    "{target}-{alias}{sep}{scatter_index}",
                    sep = if scatter_index.is_empty() { "" } else { "-" },
                )
            }
        }
    } else {
        match namespace {
            Some(ns) => {
                format!(
                    "{ns}-{alias}{sep}{scatter_index}",
                    sep = if scatter_index.is_empty() { "" } else { "-" },
                )
            }
            None => {
                format!(
                    "{alias}{sep}{scatter_index}",
                    sep = if scatter_index.is_empty() { "" } else { "-" },
                )
            }
        }
    }
}

/// A "hidden" scope variable for representing the scope's scatter index.
///
/// This is only present in the scope created for a scatter statement.
///
/// The name is intentionally not a valid WDL identifier so that it cannot
/// conflict with any other variables in scope.
const SCATTER_INDEX_VAR: &str = "$idx";

/// Used to evaluate expressions in workflows.
struct WorkflowEvaluationContext<'a, 'b> {
    /// The evaluation state.
    state: &'a State,
    /// The scope being evaluated.
    scope: ScopeRef<'b>,
    /// The cancellation token to use for HTTP operations.
    token: &'a CancellationToken,
}

impl<'a, 'b> WorkflowEvaluationContext<'a, 'b> {
    /// Constructs a new expression evaluation context.
    pub fn new(state: &'a State, scope: ScopeRef<'b>, token: &'a CancellationToken) -> Self {
        Self {
            state,
            scope,
            token,
        }
    }
}

impl EvaluationContext for WorkflowEvaluationContext<'_, '_> {
    fn version(&self) -> SupportedVersion {
        self.state
            .document
            .version()
            .expect("document should have a version")
    }

    fn resolve_name(&self, name: &str, span: Span) -> Result<Value, Diagnostic> {
        // Check if there are any variables with this name and return if so.
        if let Some(var) = self.scope.lookup(name).cloned() {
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
        crate::resolve_type_name(&self.state.document, name, span)
    }

    fn enum_choice_value(&self, enum_name: &str, choice_name: &str) -> Result<Value, Diagnostic> {
        self.state
            .evaluator
            .enum_choice_value(&self.state.document, enum_name, choice_name)
    }

    fn base_dir(&self) -> &EvaluationPath {
        &self.state.base_dir
    }

    fn temp_dir(&self) -> &Path {
        &self.state.temp_dir
    }

    fn http(&self) -> (&EvaluationHttpClient, &CancellationToken) {
        (self.state.evaluator.http_client(), self.token)
    }

    fn resolve_path(&self, path: &str) -> Option<HostPath> {
        self.state.base_dir.resolve_relative(path)
    }

    fn compile_regex(&self, pattern: &str) -> Result<regex::Regex, regex::Error> {
        self.state.evaluator.compile_regex(pattern)
    }
}

/// The scopes collection used for workflow evaluation.
#[derive(Debug)]
struct Scopes {
    /// The scopes available in workflow evaluation.
    ///
    /// The first scope is always the root scope and the second scope is always
    /// the output scope.
    ///
    /// An index in this collection might be either "in use" or "free"; if the
    /// latter, the index will be recorded in the `free` collection.
    all: Vec<Scope>,
    /// Indexes into `scopes` that are currently "free".
    ///
    /// This helps reduce memory usage by reusing scopes from scatter
    /// statements.
    free: Vec<ScopeIndex>,
}

impl Scopes {
    /// The index of a workflow's output scope.
    const OUTPUT_INDEX: ScopeIndex = ScopeIndex::new(1);
    /// The index of a workflow's root scope.
    const ROOT_INDEX: ScopeIndex = ScopeIndex::new(0);

    /// Allocates a new scope and returns the scope index.
    fn alloc(&mut self, parent: ScopeIndex) -> ScopeIndex {
        if let Some(index) = self.free.pop() {
            self.all[index.0].set_parent(parent);
            return index;
        }

        let index = self.all.len();
        self.all.push(Scope::new(parent));
        index.into()
    }

    /// Gets a reference to the given scope.
    fn reference(&self, index: ScopeIndex) -> ScopeRef<'_> {
        ScopeRef::new(&self.all, index)
    }

    /// Takes a scope from the collection, replacing it with a default.
    ///
    /// Note that this does not free the scope.
    fn take(&mut self, index: ScopeIndex) -> Scope {
        mem::take(&mut self.all[index.0])
    }

    /// Gets a mutable reference to the given scope index.
    fn get_mut(&mut self, index: ScopeIndex) -> &mut Scope {
        &mut self.all[index.0]
    }

    /// Gets a mutable reference to the given scope's parent and a reference to
    /// the given scope.
    fn parent_mut(&mut self, index: ScopeIndex) -> (&mut Scope, &Scope) {
        let parent = self.all[index.0].parent.expect("should have parent");
        if index.0 < parent.0 {
            let (left, right) = self.all.split_at_mut(index.0 + 1);
            (&mut right[parent.0 - index.0 - 1], &left[index.0])
        } else {
            let (left, right) = self.all.split_at_mut(parent.0 + 1);
            (&mut left[parent.0], &right[index.0 - parent.0 - 1])
        }
    }

    /// Gets the scatter index for the given scope as a string.
    fn scatter_index(&self, scope: ScopeIndex) -> String {
        let mut scope = ScopeRef::new(&self.all, scope);
        let mut s = String::new();
        loop {
            if let Some(value) = scope.local(SCATTER_INDEX_VAR) {
                if !s.is_empty() {
                    s.push('-');
                }

                write!(
                    &mut s,
                    "{i}",
                    i = value.as_integer().expect("index should be an integer")
                )
                .expect("failed to write to string");
            }

            match scope.parent() {
                Some(parent) => scope = parent,
                None => break,
            }
        }

        s
    }

    /// Frees a scope that is no longer used.
    ///
    /// The scope isn't actually deallocated, just cleared and marked as free to
    /// be reused.
    fn free(&mut self, index: ScopeIndex) {
        let scope = &mut self.all[index.0];
        scope.clear();
        self.free.push(index);
    }
}

impl Default for Scopes {
    fn default() -> Self {
        Self {
            // Create both the root and output scopes
            all: vec![Scope::default(), Scope::new(Self::ROOT_INDEX)],
            free: Default::default(),
        }
    }
}

/// Represents an array being gathered for a scatter statement.
struct GatherArray {
    /// The element type of the gather array.
    element_ty: Type,
    /// The elements of the gather array.
    elements: Vec<Value>,
}

impl GatherArray {
    /// Constructs a new gather array given the first completed element and
    /// capacity of the array.
    fn new(index: usize, value: Value, capacity: usize) -> Self {
        let element_ty = value.ty();
        let mut elements = vec![Value::new_none(element_ty.optional()); capacity];
        elements[index] = value;
        Self {
            element_ty,
            elements,
        }
    }

    /// Converts the gather array into a WDL array value.
    fn into_array(self) -> Array {
        Array::new_unchecked(ArrayType::new(self.element_ty), self.elements)
    }
}

/// Represents the result of gathering the scatter.
enum Gather {
    /// The values are being gathered into an array value.
    Array(GatherArray),
    /// The values are being gathered into a call value.
    Call {
        /// The type of the call being gathered.
        call_ty: CallType,
        /// The gathered outputs of the call.
        outputs: IndexMap<String, GatherArray>,
    },
}

impl Gather {
    /// Constructs a new gather from the first scatter result with the given
    /// index.
    fn new(capacity: usize, index: usize, value: Value) -> Self {
        if let Value::Call(call) = value {
            return Self::Call {
                call_ty: call.ty().promote_scatter(),
                outputs: call
                    .outputs()
                    .iter()
                    .map(|(n, v)| (n.to_string(), GatherArray::new(index, v.clone(), capacity)))
                    .collect(),
            };
        }

        Self::Array(GatherArray::new(index, value, capacity))
    }

    /// Sets the value with the given gather array index.
    fn set(&mut self, index: usize, value: Value) -> EvaluationResult<()> {
        match self {
            Self::Array(array) => {
                assert!(value.as_call().is_none(), "value should not be a call");
                if let Some(ty) = array.element_ty.common_type(&value.ty()) {
                    array.element_ty = ty;
                }

                array.elements[index] = value;
            }
            Self::Call { outputs, .. } => {
                for (k, v) in value.unwrap_call().outputs().iter() {
                    let output = outputs
                        .get_mut(k)
                        .expect("expected call output to be present");
                    if let Some(ty) = output.element_ty.common_type(&v.ty()) {
                        output.element_ty = ty;
                    }

                    output.elements[index] = v.clone();
                }
            }
        }

        Ok(())
    }

    /// Converts the gather into a WDL value.
    fn into_value(self) -> Value {
        match self {
            Self::Array(array) => array.into_array().into(),
            Self::Call { call_ty, outputs } => CallValue::new_unchecked(
                call_ty,
                Outputs::from_iter(outputs.into_iter().map(|(n, v)| (n, v.into_array().into())))
                    .into(),
            )
            .into(),
        }
    }
}

/// Represents a subgraph of a workflow evaluation graph.
///
/// The subgraph stores relevant node indexes mapped to their current indegrees.
///
/// Scatter and conditional statements introduce new subgraphs for evaluation.
///
/// Subgraphs are entirely disjoint; no two subgraphs will share the same node
/// index from the original evaluation graph.
#[derive(Debug, Clone, Default)]
struct Subgraph(HashMap<NodeIndex, usize>);

impl Subgraph {
    /// Constructs a new subgraph from the given evaluation graph.
    ///
    /// Initially, the subgraph will contain every node in the evaluation graph
    /// until it is split.
    fn new(graph: &DiGraph<WorkflowGraphNode<SyntaxNode>, ()>) -> Self {
        let mut nodes = HashMap::with_capacity(graph.node_count());
        for index in graph.node_indices() {
            nodes.insert(
                index,
                graph.edges_directed(index, Direction::Incoming).count(),
            );
        }

        Self(nodes)
    }

    /// Splits this subgraph and returns a map of entry nodes to the
    /// corresponding subgraph.
    ///
    /// This subgraph is modified to replace any direct subgraphs with only the
    /// entry and exit nodes.
    fn split(
        &mut self,
        graph: &DiGraph<WorkflowGraphNode<SyntaxNode>, ()>,
    ) -> HashMap<NodeIndex, Subgraph> {
        /// Splits a parent subgraph for a scatter or conditional statement.
        ///
        /// This works by "stealing" the parent's nodes between the entry and
        /// exit nodes into a new subgraph.
        ///
        /// The exit node of the parent graph is reduced to an indegree of 1;
        /// only the connection between the entry and exit node will
        /// remain.
        ///
        /// Returns the nodes that comprise the new subgraph.
        fn split(
            graph: &DiGraph<WorkflowGraphNode<SyntaxNode>, ()>,
            parent: &mut HashMap<NodeIndex, usize>,
            entry: NodeIndex,
            exit: NodeIndex,
        ) -> HashMap<NodeIndex, usize> {
            let mut nodes = HashMap::new();
            let mut bfs = Bfs::new(graph, entry);
            while let Some(node) = {
                // Don't visit the exit node
                if bfs.stack.front() == Some(&exit) {
                    bfs.stack.pop_front();
                }
                bfs.next(graph)
            } {
                // Don't include the entry or exit nodes in the subgraph
                if node == entry || node == exit {
                    continue;
                }

                // Steal the node from the parent
                let prev = nodes.insert(
                    node,
                    parent.remove(&node).expect("node should exist in parent"),
                );
                assert!(prev.is_none());
            }

            // Decrement the indegree the nodes connected to the entry as we're
            // not including it in the subgraph
            for edge in graph.edges_directed(entry, Direction::Outgoing) {
                if edge.target() != exit {
                    *nodes
                        .get_mut(&edge.target())
                        .expect("should be in subgraph") -= 1;
                }
            }

            // Set the exit node to an indegree of 1 (incoming from the entry
            // node)
            *parent.get_mut(&exit).expect("should have exit node") = 1;
            nodes
        }

        /// Used to recursively split the subgraph.
        fn split_recurse(
            graph: &DiGraph<WorkflowGraphNode<SyntaxNode>, ()>,
            nodes: &mut HashMap<NodeIndex, usize>,
            subgraphs: &mut HashMap<NodeIndex, Subgraph>,
        ) {
            for index in graph.node_indices() {
                if !nodes.contains_key(&index) {
                    continue;
                }

                match &graph[index] {
                    WorkflowGraphNode::ConditionalClause(_, exit) => {
                        nodes.remove(&index);
                        let mut clause_nodes = split(graph, nodes, index, *exit);
                        split_recurse(graph, &mut clause_nodes, subgraphs);
                        subgraphs.insert(index, Subgraph(clause_nodes));
                    }
                    WorkflowGraphNode::Scatter(_, exit) => {
                        let mut nodes = split(graph, nodes, index, *exit);
                        split_recurse(graph, &mut nodes, subgraphs);
                        subgraphs.insert(index, Subgraph(nodes));
                    }
                    _ => {}
                }
            }
        }

        let mut subgraphs = HashMap::new();
        split_recurse(graph, &mut self.0, &mut subgraphs);
        subgraphs
    }

    /// Removes the given node from the subgraph.
    ///
    /// # Panics
    ///
    /// Panics if the node's indegree is not 0.
    fn remove_node(&mut self, graph: &DiGraph<WorkflowGraphNode<SyntaxNode>, ()>, node: NodeIndex) {
        let indegree = self.0.remove(&node);
        assert_eq!(
            indegree,
            Some(0),
            "removed a node with an indegree greater than 0"
        );

        // Decrement the indegrees of connected nodes
        for edge in graph.edges_directed(node, Direction::Outgoing) {
            if let Some(indegree) = self.0.get_mut(&edge.target()) {
                *indegree -= 1;
            }
        }
    }
}

/// Represents workflow evaluation state.
struct State {
    /// The top-level evaluator.
    evaluator: Evaluator,
    /// The document containing the workflow being evaluated.
    document: Document,
    /// The workflow being evaluated.
    workflow: Workflow,
    /// The workflow's inputs.
    inputs: WorkflowInputs,
    /// The scopes used in workflow evaluation.
    scopes: RwLock<Scopes>,
    /// The workflow evaluation graph.
    graph: DiGraph<WorkflowGraphNode<SyntaxNode>, ()>,
    /// The map from graph node index to subgraph.
    subgraphs: HashMap<NodeIndex, Subgraph>,
    /// The base directory for evaluation.
    ///
    /// This is the document's directory.
    base_dir: EvaluationPath,
    /// The workflow evaluation temp directory.
    temp_dir: PathBuf,
    /// The calls directory path.
    calls_dir: PathBuf,
    /// Whether or not an output has been evaluated.
    output_evaluated: AtomicBool,
    /// The call path of this workflow relative to the root workflow.
    ///
    /// This is empty for the root workflow. For a workflow evaluated via a
    /// `call` statement, it is the `--`-joined chain of call identifiers
    /// leading to it.
    call_path: String,
}

impl State {
    /// Helper for getting the cancellation token for HTTP operations.
    ///
    /// Returns the second cancellation token if output evaluation has begun or
    /// the first cancellation token if not.
    fn http_cancellation_token(&self) -> &CancellationToken {
        if self.output_evaluated.load(Ordering::SeqCst) {
            self.evaluator.cancellation().second()
        } else {
            self.evaluator.cancellation().first()
        }
    }

    /// Evaluates a subgraph to completion.
    ///
    /// Note that this method is not `async` because it is indirectly recursive.
    ///
    /// The boxed future breaks the cycle that would otherwise exist when trying
    /// to have the Rust compiler create an opaque type for the future returned
    /// by an `async` method.
    fn evaluate_subgraph(
        self: Arc<State>,
        scope: ScopeIndex,
        subgraph: Subgraph,
        id: Arc<String>,
    ) -> BoxFuture<'static, EvaluationResult<()>> {
        async move {
            let cancellation = self.evaluator.cancellation().clone();
            let mut futures = JoinSet::new();
            match self
                .perform_subgraph_evaluation(scope, subgraph, id, &mut futures)
                .await
            {
                Ok(_) => {
                    // There should be no more pending futures
                    assert!(futures.is_empty());
                    Ok(())
                }
                Err(e) => {
                    // Perform a cancellation and wait for the futures to
                    // complete
                    cancellation.error(&e);
                    futures.join_all().await;
                    Err(e)
                }
            }
        }
        .boxed()
    }

    /// Performs subgraph evaluation.
    ///
    /// This exists as a separate function from `evaluate_subgraph` so that we
    /// can gracefully cancel outstanding futures on error.
    async fn perform_subgraph_evaluation(
        self: Arc<State>,
        scope: ScopeIndex,
        mut subgraph: Subgraph,
        id: Arc<String>,
        futures: &mut JoinSet<EvaluationResult<NodeIndex>>,
    ) -> EvaluationResult<()> {
        // The set of nodes being processed
        let mut processing: Vec<NodeIndex> = Vec::new();
        // The set of graph nodes being awaited on
        let mut awaiting: HashSet<NodeIndex> = HashSet::new();

        while !subgraph.0.is_empty() {
            // Add nodes with indegree 0 that we aren't already waiting on
            processing.extend(subgraph.0.iter().filter_map(|(node, indegree)| {
                if *indegree == 0 && !awaiting.contains(node) {
                    Some(*node)
                } else {
                    None
                }
            }));

            // If no graph nodes can be processed, await on any futures
            if processing.is_empty() {
                let node: EvaluationResult<NodeIndex> = futures
                    .join_next()
                    .await
                    .expect("should have a future to wait on")
                    .expect("failed to join future");

                let node = node?;
                match &self.graph[node] {
                    WorkflowGraphNode::Call(stmt) => {
                        let call_name = stmt
                            .alias()
                            .map(|a| a.name())
                            .unwrap_or_else(|| stmt.target().names().last().unwrap());
                        debug!(
                            workflow_id = id.as_str(),
                            workflow_name = self.workflow.name(),
                            document = %self.document.uri(),
                            call_name = call_name.text(),
                            "evaluation of call statement has completed",
                        )
                    }
                    WorkflowGraphNode::ConditionalClause(clause, _) => debug!(
                        workflow_id = id.as_str(),
                        workflow_name = self.workflow.name(),
                        document = %self.document.uri(),
                        clause_kind = format!("{}", clause.kind()),
                        expr = clause.expr().as_ref().map(|e| e.text().to_string()),
                        "evaluation of conditional clause has completed"
                    ),
                    WorkflowGraphNode::Conditional(..) => debug!(
                        workflow_id = id.as_str(),
                        workflow_name = self.workflow.name(),
                        document = %self.document.uri(),
                        "evaluation of conditional statement has completed",
                    ),
                    WorkflowGraphNode::Scatter(stmt, _) => {
                        let variable = stmt.variable();
                        debug!(
                            workflow_id = id.as_str(),
                            workflow_name = self.workflow.name(),
                            document = %self.document.uri(),
                            variable = variable.text(),
                            "evaluation of scatter statement has completed",
                        )
                    }
                    _ => unreachable!(),
                }

                awaiting.remove(&node);
                subgraph.remove_node(&self.graph, node);

                // Continue to see if we can progress further in the subgraph;
                // if not we'll await more futures
                continue;
            }

            // Process the node now or spawn a future
            for node in processing.iter().copied() {
                trace!(
                    workflow_id = id.as_str(),
                    workflow_name = self.workflow.name(),
                    document = %self.document.uri(),
                    "evaluating node `{n:?}` ({node:?})",
                    n = self.graph[node]
                );
                match &self.graph[node] {
                    WorkflowGraphNode::Input(decl) => self
                        .evaluate_input(&id, decl)
                        .await
                        .map_err(|d| EvaluationError::new(self.document.clone(), d))?,
                    WorkflowGraphNode::Decl(decl) => self
                        .evaluate_decl(&id, scope, decl)
                        .await
                        .map_err(|d| EvaluationError::new(self.document.clone(), d))?,
                    WorkflowGraphNode::Output(decl) => self
                        .evaluate_output(&id, decl)
                        .await
                        .map_err(|d| EvaluationError::new(self.document.clone(), d))?,
                    WorkflowGraphNode::Conditional(stmt, _) => {
                        let id = id.clone();
                        let state = self.clone();
                        let stmt = stmt.clone();
                        futures.spawn(async move {
                            state.evaluate_conditional(id, scope, node, &stmt).await?;
                            Ok(node)
                        });
                        awaiting.insert(node);
                    }
                    WorkflowGraphNode::Scatter(stmt, _) => {
                        let id = id.clone();
                        let state = self.clone();
                        let stmt = stmt.clone();
                        futures.spawn(async move {
                            let cancellation = state.evaluator.cancellation().clone();
                            let mut futures = JoinSet::new();
                            match state
                                .evaluate_scatter(id, scope, node, &stmt, &mut futures)
                                .await
                            {
                                Ok(_) => {
                                    // All futures should have completed
                                    assert!(futures.is_empty());
                                    Ok(node)
                                }
                                Err(e) => {
                                    // Perform a cancellation and wait for the
                                    // futures to complete
                                    cancellation.error(&e);
                                    futures.join_all().await;
                                    Err(e)
                                }
                            }
                        });
                        awaiting.insert(node);
                    }
                    WorkflowGraphNode::Call(stmt) => {
                        let id = id.clone();
                        let state = self.clone();
                        let stmt = stmt.clone();
                        futures.spawn(async move {
                            state.evaluate_call(&id, scope, &stmt).await?;
                            Ok(node)
                        });
                        awaiting.insert(node);
                    }
                    WorkflowGraphNode::ConditionalClause(..)
                    | WorkflowGraphNode::ExitConditional(_)
                    | WorkflowGraphNode::ExitScatter(_) => {
                        // Handled directly in `evaluate_conditional` and
                        // `evaluate_scatter`
                        continue;
                    }
                    WorkflowGraphNode::InputValidation(block) => self
                        .evaluate_validation(&id, Io::Input, block)
                        .await
                        .map_err(|d| EvaluationError::new(self.document.clone(), d))?,
                    WorkflowGraphNode::OutputValidation(block) => self
                        .evaluate_validation(&id, Io::Output, block)
                        .await
                        .map_err(|d| EvaluationError::new(self.document.clone(), d))?,
                }
            }

            // Remove nodes that have completed
            for node in processing.drain(..) {
                if awaiting.contains(&node) {
                    continue;
                }

                subgraph.remove_node(&self.graph, node);
            }
        }

        Ok(())
    }

    /// Evaluates a workflow input.
    async fn evaluate_input(&self, id: &str, decl: &Decl<SyntaxNode>) -> Result<(), Diagnostic> {
        let name = decl.name();
        let expected_ty = crate::convert_ast_type_v1(&self.document, &decl.ty())?;
        let expr = decl.expr();

        // Either use the specified input or evaluate the input's expression
        let (value, span) = match self.inputs.get(name.text()) {
            Some(input) => {
                // A `None` value when the expected type is non-optional
                // will invoke the default expression
                if input.is_none()
                    && !expected_ty.is_optional()
                    && let Some(expr) = decl.expr()
                {
                    debug!(
                        workflow_id = id,
                        workflow_name = self.workflow.name(),
                        document = %self.document.uri(),
                        input_name = name.text(),
                        "evaluating input default expression",
                    );

                    (
                        self.evaluate_expr(Scopes::ROOT_INDEX, &expr).await?,
                        expr.span(),
                    )
                } else {
                    (input.clone(), name.span())
                }
            }
            None => {
                if let Some(expr) = expr {
                    debug!(
                        workflow_id = id,
                        workflow_name = self.workflow.name(),
                        document = %self.document.uri(),
                        input_name = name.text(),
                        "evaluating input default expression",
                    );

                    (
                        self.evaluate_expr(Scopes::ROOT_INDEX, &expr).await?,
                        expr.span(),
                    )
                } else {
                    assert!(expected_ty.is_optional(), "type should be optional");
                    (Value::new_none(expected_ty.clone()), name.span())
                }
            }
        };

        // Coerce the value to the expected type
        let scopes = self.scopes.read().await;
        let context = WorkflowEvaluationContext::new(
            self,
            scopes.reference(Scopes::ROOT_INDEX),
            self.http_cancellation_token(),
        );
        let mut value = value
            .coerce(Some(&context), &expected_ty)
            .map_err(|e| runtime_type_mismatch(e, &expected_ty, name.span(), &value.ty(), span))?;
        drop(scopes);

        // Ensure paths exist for WDL 1.2+
        if self
            .document
            .version()
            .expect("document should have a version")
            >= SupportedVersion::V1(V1::Two)
        {
            value = value
                .resolve_paths(
                    expected_ty.is_optional(),
                    super::allows_broken_symlinks(&self.document),
                    self.base_dir.as_local(),
                    Some((self.evaluator.http_client(), self.http_cancellation_token())),
                    &|path| Ok(path.clone()),
                )
                .await
                .map_err(|e| {
                    decl_evaluation_failed(
                        e,
                        self.workflow.name(),
                        false,
                        name.text(),
                        Some(Io::Input),
                        name.span(),
                    )
                })?;
        }

        // Write the value into the root scope
        self.scopes
            .write()
            .await
            .get_mut(Scopes::ROOT_INDEX)
            .insert(name.text(), value);
        Ok(())
    }

    /// Evaluates a workflow private declaration.
    async fn evaluate_decl(
        &self,
        id: &str,
        scope: ScopeIndex,
        decl: &Decl<SyntaxNode>,
    ) -> Result<(), Diagnostic> {
        let name = decl.name();
        let expected_ty = crate::convert_ast_type_v1(&self.document, &decl.ty())?;
        let expr = decl.expr().expect("declaration should have expression");

        debug!(
            workflow_id = id,
            workflow_name = self.workflow.name(),
            document = %self.document.uri(),
            decl_name = name.text(),
            "evaluating private declaration",
        );

        // Evaluate the decl's expression
        let value = self.evaluate_expr(scope, &expr).await?;

        // Coerce the value to the expected type
        let scopes = self.scopes.read().await;
        let context = WorkflowEvaluationContext::new(
            self,
            scopes.reference(scope),
            self.http_cancellation_token(),
        );
        let mut value = value.coerce(Some(&context), &expected_ty).map_err(|e| {
            runtime_type_mismatch(e, &expected_ty, name.span(), &value.ty(), expr.span())
        })?;
        drop(scopes);

        // Ensure paths exist for WDL 1.2+
        if self
            .document
            .version()
            .expect("document should have a version")
            >= SupportedVersion::V1(V1::Two)
        {
            value = value
                .resolve_paths(
                    expected_ty.is_optional(),
                    super::allows_broken_symlinks(&self.document),
                    self.base_dir.as_local(),
                    Some((self.evaluator.http_client(), self.http_cancellation_token())),
                    &|path| Ok(path.clone()),
                )
                .await
                .map_err(|e| {
                    decl_evaluation_failed(
                        e,
                        self.workflow.name(),
                        false,
                        name.text(),
                        None,
                        name.span(),
                    )
                })?;
        }

        self.scopes
            .write()
            .await
            .get_mut(scope)
            .insert(name.text(), value);
        Ok(())
    }

    /// Evaluates an input or output validation block.
    ///
    /// Input validation is evaluated in the root scope and output validation
    /// is evaluated in the output scope.
    async fn evaluate_validation(
        &self,
        id: &str,
        io: Io,
        block: &ValidationBlock<SyntaxNode>,
    ) -> Result<(), Diagnostic> {
        debug!(
            workflow_id = id,
            workflow_name = self.workflow.name(),
            document = %self.document.uri(),
            "evaluating {io} validation",
        );

        let scope = match io {
            Io::Input => Scopes::ROOT_INDEX,
            Io::Output => {
                // Mark the start of evaluating outputs; an output section may
                // contain only a validation block
                self.output_evaluated.store(true, Ordering::SeqCst);
                Scopes::OUTPUT_INDEX
            }
        };

        let scopes = self.scopes.read().await;
        let mut evaluator = ExprEvaluator::new(WorkflowEvaluationContext::new(
            self,
            scopes.reference(scope),
            self.http_cancellation_token(),
        ));
        evaluate_validation(&mut evaluator, block, io, false, self.workflow.name()).await
    }

    /// Evaluates a workflow output.
    async fn evaluate_output(&self, id: &str, decl: &Decl<SyntaxNode>) -> Result<(), Diagnostic> {
        let name = decl.name();
        let expected_ty = crate::convert_ast_type_v1(&self.document, &decl.ty())?;
        let expr = decl.expr().expect("declaration should have expression");

        debug!(
            workflow_id = id,
            workflow_name = self.workflow.name(),
            document = %self.document.uri(),
            output_name = name.text(),
            "evaluating output",
        );

        // Mark the start of evaluating outputs
        self.output_evaluated.store(true, Ordering::SeqCst);

        // Evaluate the decl's expression
        let value = self.evaluate_expr(Scopes::OUTPUT_INDEX, &expr).await?;

        // Coerce the value to the expected type
        let scopes = self.scopes.read().await;
        let context = WorkflowEvaluationContext::new(
            self,
            scopes.reference(Scopes::OUTPUT_INDEX),
            self.http_cancellation_token(),
        );
        let mut value = value.coerce(Some(&context), &expected_ty).map_err(|e| {
            runtime_type_mismatch(e, &expected_ty, name.span(), &value.ty(), expr.span())
        })?;
        drop(scopes);

        // Finally ensure output files exist
        value = value
            .resolve_paths(
                expected_ty.is_optional(),
                super::allows_broken_symlinks(&self.document),
                self.base_dir.as_local(),
                Some((self.evaluator.http_client(), self.http_cancellation_token())),
                &|path| {
                    if path.is_relative() {
                        bail!("relative path `{path}` cannot be used as a workflow output");
                    }

                    Ok(path.clone())
                },
            )
            .await
            .map_err(|e| {
                decl_evaluation_failed(
                    e,
                    self.workflow.name(),
                    false,
                    name.text(),
                    Some(Io::Output),
                    name.span(),
                )
            })?;

        // Write the value into the output scope
        self.scopes
            .write()
            .await
            .get_mut(Scopes::OUTPUT_INDEX)
            .insert(name.text(), value);
        Ok(())
    }

    /// Evaluates a workflow conditional statement.
    async fn evaluate_conditional(
        self: Arc<State>,
        id: Arc<String>,
        parent: ScopeIndex,
        entry: NodeIndex,
        stmt: &ConditionalStatement<SyntaxNode>,
    ) -> EvaluationResult<()> {
        let mut scope_union = ScopeUnion::new();
        for clause in stmt.clauses() {
            if let Some(braced_scope_span) = clause.braced_scope_span(false) {
                let clause_scope = self
                    .document
                    .find_scope_by_position(braced_scope_span.start())
                    .expect("should have scope");

                scope_union.insert(
                    clause_scope,
                    matches!(clause.kind(), ConditionalStatementClauseKind::Else),
                );
            }
        }

        let all_names = scope_union
            .resolve()
            .expect("scope union should resolve without errors");

        for clause in stmt.clauses() {
            // Check if the clause has an expression to evaluate
            if let Some(expr) = clause.expr() {
                debug!(
                    workflow_id = id.as_str(),
                    workflow_name = self.workflow.name(),
                    document = %self.document.uri(),
                    expr = expr.text().to_string(),
                    "evaluating conditional statement expression",
                );

                // Evaluate the conditional expression
                let value = self
                    .evaluate_expr(parent, &expr)
                    .await
                    .map_err(|d| EvaluationError::new(self.document.clone(), d))?;

                // Coerce to boolean and check if the branch should be taken
                if !value
                    .coerce(None, &PrimitiveType::Boolean.into())
                    .map_err(|e| {
                        EvaluationError::new(
                            self.document.clone(),
                            if_conditional_mismatch(e, &value.ty(), expr.span()),
                        )
                    })?
                    .unwrap_boolean()
                {
                    debug!(
                        workflow_id = id.as_str(),
                        workflow_name = self.workflow.name(),
                        document = %self.document.uri(),
                        "conditional statement branch was not taken and subgraph will be skipped"
                    );
                    continue;
                }

                debug!(
                    workflow_id = id.as_str(),
                    workflow_name = self.workflow.name(),
                    document = %self.document.uri(),
                    expr = expr.text().to_string(),
                    "conditional statement branch was taken and subgraph will be evaluated"
                );
            } else {
                // No expression means this is an else clause
                debug!(
                    workflow_id = id.as_str(),
                    workflow_name = self.workflow.name(),
                    document = %self.document.uri(),
                    "else branch was taken and subgraph will be evaluated"
                );
            }

            // If we reach here, this clause should be executed
            let clause_node = self
                .graph
                .edges_directed(entry, Direction::Outgoing)
                .find_map(|edge| {
                    let target = edge.target();
                    match &self.graph[target] {
                        WorkflowGraphNode::ConditionalClause(c, _)
                            if c.inner() == clause.inner() =>
                        {
                            Some(target)
                        }
                        _ => None,
                    }
                })
                .expect("clause node should exist in graph");

            // Intentionally drop the write lock before evaluating the subgraph
            let scope = { self.scopes.write().await.alloc(parent) };

            // Evaluate this clause's subgraph
            self.clone()
                .evaluate_subgraph(scope, self.subgraphs[&clause_node].clone(), id)
                .await?;

            // Set the names into the parent scope
            let mut scopes = self.scopes.write().await;
            for (name, name_info) in all_names {
                let Some(value) = scopes.reference(scope).local(&name).cloned() else {
                    let (parent, _) = scopes.parent_mut(scope);

                    if let Type::Call(call_ty) = name_info.ty() {
                        // A call not in the child scope; set `None` for each of
                        // its outputs
                        parent.insert(
                            name,
                            CallValue::new_unchecked(
                                call_ty.clone(),
                                Outputs::from_iter(
                                    call_ty
                                        .outputs()
                                        .iter()
                                        .map(|(n, o)| (n.clone(), Value::new_none(o.ty().clone()))),
                                )
                                .into(),
                            ),
                        );
                    } else {
                        // Otherwise, just set a `None` value
                        parent.insert(name, Value::new_none(name_info.ty().clone()));
                    }
                    continue;
                };

                // If the value is a call, skip coercions
                if matches!(value, Value::Call(_)) {
                    let (parent, _) = scopes.parent_mut(scope);
                    parent.insert(name, value);
                    continue;
                }

                let context = WorkflowEvaluationContext::new(
                    &self,
                    scopes.reference(Scopes::ROOT_INDEX),
                    self.http_cancellation_token(),
                );

                // Coerce the value to the expected type, handling any runtime
                // type mismatch errors
                let value = value.coerce(Some(&context), name_info.ty()).map_err(|e| {
                    let span = clause
                        .statements()
                        .find_map(|s| {
                            s.into_declaration()
                                .filter(|d| d.name().text() == name)
                                .map(|d| d.name().span())
                        })
                        .unwrap_or_else(|| name_info.span());
                    EvaluationError::new(
                        self.document.clone(),
                        runtime_type_mismatch(
                            e,
                            name_info.ty(),
                            name_info.span(),
                            &value.ty(),
                            span,
                        ),
                    )
                })?;

                let (parent, _) = scopes.parent_mut(scope);
                parent.insert(name, value);
            }

            scopes.free(scope);
            return Ok(());
        }

        debug!(
            workflow_id = id.as_str(),
            workflow_name = self.workflow.name(),
            document = %self.document.uri(),
            "no conditional statement branch was taken"
        );

        // All conditionals evaluated to false; set the expected names to `None`
        // in the parent scope.
        let mut scopes = self.scopes.write().await;
        let parent = scopes.get_mut(parent);

        // Set all names to `None` with appropriate types
        for (name, name_info) in all_names {
            if let Type::Call(call_ty) = name_info.ty() {
                parent.insert(
                    name,
                    CallValue::new_unchecked(
                        call_ty.clone(),
                        Outputs::from_iter(
                            call_ty
                                .outputs()
                                .iter()
                                .map(|(n, o)| (n.clone(), Value::new_none(o.ty().clone()))),
                        )
                        .into(),
                    ),
                );
            } else {
                parent.insert(name, Value::new_none(name_info.ty().clone()));
            }
        }

        Ok(())
    }

    /// Evaluates a workflow scatter statement.
    async fn evaluate_scatter(
        self: Arc<State>,
        id: Arc<String>,
        parent: ScopeIndex,
        entry: NodeIndex,
        stmt: &ScatterStatement<SyntaxNode>,
        futures: &mut JoinSet<EvaluationResult<(usize, ScopeIndex)>>,
    ) -> EvaluationResult<()> {
        /// Awaits the next future in the set of futures.
        async fn await_next(
            futures: &mut JoinSet<EvaluationResult<(usize, ScopeIndex)>>,
            scopes: &RwLock<Scopes>,
            gathers: &mut HashMap<String, Gather>,
            capacity: usize,
        ) -> EvaluationResult<()> {
            let (index, scope) = futures
                .join_next()
                .await
                .expect("should have a future to wait on")
                .expect("failed to join future")?;

            // Append the result to the gather (the first two variables in scope
            // are always the scatter index and variable)
            let mut scopes = scopes.write().await;
            for (name, value) in scopes.get_mut(scope).local().skip(2) {
                match gathers.get_mut(name) {
                    Some(gather) => gather.set(index, value.clone())?,
                    None => {
                        let prev = gathers.insert(
                            name.to_string(),
                            Gather::new(capacity, index, value.clone()),
                        );
                        assert!(prev.is_none());
                    }
                }
            }

            scopes.free(scope);
            Ok(())
        }

        let variable = stmt.variable();
        let expr = stmt.expr();

        debug!(
            workflow_id = id.as_str(),
            workflow_name = self.workflow.name(),
            document = %self.document.uri(),
            variable = variable.text(),
            "evaluating scatter statement",
        );

        // Evaluate the scatter array expression
        let value = self
            .evaluate_expr(parent, &expr)
            .await
            .map_err(|d| EvaluationError::new(self.document.clone(), d))?;

        let array = value
            .as_array()
            .ok_or_else(|| {
                EvaluationError::new(
                    self.document.clone(),
                    type_is_not_array(&value.ty(), expr.span()),
                )
            })?
            .as_slice();

        // If the array is empty, evaluate it specially to promote empty
        // arrays/calls
        if array.is_empty() {
            return self.evaluate_empty_scatter(stmt, parent).await;
        }

        let max_concurrency = self
            .evaluator
            .engine()
            .config()
            .workflow
            .scatter
            .concurrency;

        let mut gathers: HashMap<_, Gather> = HashMap::new();
        for (i, value) in array.iter().enumerate() {
            if self.evaluator.cancellation().state() != CancellationContextState::NotCanceled {
                break;
            }

            // Allocate a scope
            let scope = {
                let mut scopes = self.scopes.write().await;
                let index = scopes.alloc(parent);
                let scope = scopes.get_mut(index);
                scope.insert(
                    SCATTER_INDEX_VAR,
                    i64::try_from(i).map_err(|_| anyhow!("array index out of bounds"))?,
                );
                scope.insert(variable.text(), value.clone());
                index
            };

            // Evaluate the subgraph
            {
                let state = self.clone();
                let subgraph = self.subgraphs[&entry].clone();
                let id = id.clone();
                futures.spawn(async move {
                    state.evaluate_subgraph(scope, subgraph, id).await?;

                    Ok((i, scope))
                });
            }

            // If we've reached the concurrency limit, await one of the futures
            // to complete
            if futures.len() as u64 >= max_concurrency {
                await_next(futures, &self.scopes, &mut gathers, array.len()).await?;
            }
        }

        // Complete any outstanding futures
        while !futures.is_empty() {
            await_next(futures, &self.scopes, &mut gathers, array.len()).await?;
        }

        // Return an error if all the tasks completed but there was a
        // cancellation
        if self.evaluator.cancellation().state() != CancellationContextState::NotCanceled {
            return Err(EvaluationError::Canceled);
        }

        let mut scopes = self.scopes.write().await;
        let scope = scopes.get_mut(parent);
        for (name, gather) in gathers {
            scope.insert(name, gather.into_value());
        }

        Ok(())
    }

    /// Evaluates a scatter statement when the array being scattered over is
    /// empty.
    ///
    /// This promotes the names in the scatter's scope to the parent scope as
    /// empty arrays.
    async fn evaluate_empty_scatter(
        &self,
        stmt: &ScatterStatement<SyntaxNode>,
        parent: ScopeIndex,
    ) -> EvaluationResult<()> {
        let stmt_scope = self
            .document
            .find_scope_by_position(
                stmt.braced_scope_span(false)
                    .expect("should have braces")
                    .start(),
            )
            .expect("should have scope for scatter statement");

        let mut scopes = self.scopes.write().await;
        let scope = scopes.get_mut(parent);

        // Iterate through the names, skipping the first which is always the
        // scatter variable
        for (name, local) in stmt_scope.names().skip(1) {
            let value: Value = if let Type::Call(call_ty) = local.ty() {
                // Value is a call; promote all of the call's output as empty
                // arrays
                CallValue::new_unchecked(
                    call_ty.clone(),
                    Outputs::from_iter(call_ty.outputs().iter().map(|(n, o)| {
                        (
                            n.clone(),
                            Array::new_unchecked(ArrayType::new(o.ty().clone()), Vec::new()).into(),
                        )
                    }))
                    .into(),
                )
                .into()
            } else {
                // Promote the value as an empty array
                Array::new_unchecked(ArrayType::new(local.ty().clone()), Vec::new()).into()
            };

            scope.insert(name.to_string(), value);
        }

        Ok(())
    }

    /// Evaluates a workflow call statement.
    async fn evaluate_call(
        self: Arc<State>,
        id: &str,
        scope: ScopeIndex,
        stmt: &CallStatement<SyntaxNode>,
    ) -> EvaluationResult<()> {
        #[allow(clippy::missing_docs_in_private_items)]
        enum Target<'a> {
            Task(&'a Task),
            Workflow(&'a str),
        }

        impl Target<'_> {
            /// Runs evaluation with the given inputs.
            ///
            /// Returns the passed in context and the result of the evaluation.
            async fn evaluate(
                self,
                evaluator: &Evaluator,
                caller_id: &str,
                document: &Document,
                inputs: Inputs,
                root_dir: &Path,
                callee_id: &str,
            ) -> EvaluationResult<Outputs> {
                match self {
                    Target::Task(task) => {
                        debug!(caller_id, callee_id, "evaluating call to task");
                        evaluator
                            .perform_task_evaluation(
                                document,
                                task,
                                inputs.unwrap_task_inputs(),
                                root_dir,
                                callee_id,
                            )
                            .await?
                            .into_outputs()
                    }
                    Target::Workflow(workflow_name) => {
                        debug!(caller_id, callee_id, "evaluating call to workflow");
                        evaluator
                            .perform_workflow_evaluation(
                                document,
                                workflow_name,
                                inputs.unwrap_workflow_inputs(),
                                root_dir,
                                callee_id,
                                callee_id,
                            )
                            .await
                    }
                }
            }
        }

        let alias = stmt.alias();
        let target = stmt.target();
        let mut names = target.names().peekable();
        let mut namespace = None;
        let mut target = None;

        // Resolve the target and namespace for the call
        while let Some(name) = names.next() {
            if names.peek().is_none() {
                target = Some(name);
                break;
            }

            if namespace.is_some() {
                return Err(EvaluationError::new(
                    self.document.clone(),
                    only_one_namespace(name.span()),
                ));
            }

            let ns = self.document.namespace(name.text()).ok_or_else(|| {
                EvaluationError::new(self.document.clone(), unknown_namespace(&name))
            })?;

            namespace = Some((name, ns));
        }

        let target = target.expect("expected at least one name");

        let alias = alias
            .as_ref()
            .map(|t| t.name())
            .unwrap_or_else(|| target.clone());

        debug!(
            workflow_id = id,
            workflow_name = self.workflow.name(),
            document = %self.document.uri(),
            call_name = alias.text(),
            "evaluating call statement",
        );

        // Check for a directly recursive workflow call
        if namespace.is_none() && target.text() == self.workflow.name() {
            return Err(EvaluationError::new(
                self.document.clone(),
                recursive_workflow_call(target.text(), target.span()),
            ));
        }

        // Determine the inputs and evaluator to use for the task or workflow
        // call
        let inputs = self.inputs.calls().get(alias.text()).cloned();
        let mut document = namespace
            .as_ref()
            .map(|(_, ns)| ns.document())
            .unwrap_or(&self.document);

        // Resolve the call target against the namespaced document (or the
        // local document). A task or workflow re-exported into that
        // document by a scope-merging import resolves to its defining
        // document, so a namespaced call can reach a module's curated
        // surface.
        let (mut inputs, call_target) =
            if let Some(task) = document.local_task_by_name(target.text()) {
                (
                    inputs.unwrap_or_else(|| Inputs::Task(Default::default())),
                    Target::Task(task),
                )
            } else if document.local_workflow_by_name(target.text()).is_some() {
                (
                    inputs.unwrap_or_else(|| Inputs::Workflow(Default::default())),
                    Target::Workflow(target.text()),
                )
            } else if let Some(imported) = document.imported_task_by_name(target.text())
                && let Some(task) = imported.document().local_task_by_name(imported.name())
            {
                document = imported.document();
                (
                    inputs.unwrap_or_else(|| Inputs::Task(Default::default())),
                    Target::Task(task),
                )
            } else if let Some(imported) = document.imported_workflow_by_name(target.text())
                && imported
                    .document()
                    .local_workflow_by_name(imported.name())
                    .is_some()
            {
                document = imported.document();
                (
                    inputs.unwrap_or_else(|| Inputs::Workflow(Default::default())),
                    Target::Workflow(imported.name()),
                )
            } else {
                return Err(EvaluationError::new(
                    self.document.clone(),
                    unknown_task_or_workflow(
                        namespace.as_ref().map(|(_, ns)| ns.span()),
                        target.text(),
                        target.span(),
                    ),
                ));
            };

        // Evaluate the inputs
        let call_ty = self
            .workflow
            .calls()
            .get(alias.text())
            .expect("should have call");
        let scatter_index = self
            .evaluate_call_inputs(stmt, scope, call_ty, &mut inputs)
            .await
            .map_err(|d| EvaluationError::new(self.document.clone(), d))?;

        let dir = format!(
            "{alias}{sep}{scatter_index}",
            alias = alias.text(),
            sep = if scatter_index.is_empty() { "" } else { "-" },
        );

        let relative_id = format_id(
            namespace.as_ref().map(|(n, _)| n.text()),
            target.text(),
            alias.text(),
            &scatter_index,
        );
        let call_id = if self.call_path.is_empty() {
            relative_id
        } else {
            format!("{path}--{relative_id}", path = self.call_path)
        };

        // Finally, evaluate the task or workflow and return the outputs
        let outputs = call_target
            .evaluate(
                &self.evaluator,
                id,
                document,
                inputs,
                &self.calls_dir.join(&dir),
                &call_id,
            )
            .await
            .map_err(|mut e| {
                if let EvaluationError::Source(e) = &mut e {
                    e.backtrace.push(CallLocation {
                        document: self.document.clone(),
                        span: stmt
                            .token::<CallKeyword<SyntaxToken>>()
                            .expect("should have call keyword")
                            .span(),
                    });
                }

                e
            })?
            .with_name(alias.text());

        self.scopes.write().await.get_mut(scope).insert(
            alias.text(),
            Value::Call(CallValue::new_unchecked(call_ty.clone(), Arc::new(outputs))),
        );

        Ok(())
    }

    /// Evaluates an expression.
    ///
    /// This takes a read lock on the scopes.
    async fn evaluate_expr(
        &self,
        scope: ScopeIndex,
        expr: &Expr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let scopes = self.scopes.read().await;
        ExprEvaluator::new(WorkflowEvaluationContext::new(
            self,
            scopes.reference(scope),
            self.http_cancellation_token(),
        ))
        .evaluate_expr(expr)
        .await
    }

    /// Evaluates the call inputs of a call statement.
    ///
    /// Relative `String` values headed for `File` or `Directory` inputs are
    /// resolved against this workflow's document so imported tasks and
    /// workflows do not re-resolve them against their own document, while all
    /// other coercions (such as `File` to `String` container guest-path
    /// translation) remain in the call target's context.
    ///
    /// Returns the scatter index for the provided scope.
    ///
    /// This takes a read lock on the scopes.
    async fn evaluate_call_inputs(
        &self,
        stmt: &CallStatement<SyntaxNode>,
        scope: ScopeIndex,
        call_ty: &CallType,
        inputs: &mut Inputs,
    ) -> Result<String, Diagnostic> {
        let scopes = self.scopes.read().await;
        for input in stmt.inputs() {
            let name = input.name();
            let mut value = match input.expr() {
                Some(expr) => {
                    let mut evaluator = ExprEvaluator::new(WorkflowEvaluationContext::new(
                        self,
                        scopes.reference(scope),
                        self.http_cancellation_token(),
                    ));

                    evaluator.evaluate_expr(&expr).await?
                }
                None => scopes
                    .reference(scope)
                    .lookup(name.text())
                    .cloned()
                    .ok_or_else(|| unknown_name(name.text(), name.span()))?,
            };

            if let Some(ty) = call_ty.inputs().get(name.text()).map(|i| i.ty()) {
                value = value.resolve_relative_paths(ty, &self.base_dir);
            }

            let prev = inputs.set(input.name().text(), value);
            assert!(
                prev.is_none(),
                "attempted to override a specified call input"
            );
        }

        Ok(scopes.scatter_index(scope))
    }
}

impl Evaluator {
    /// Evaluates the named workflow in the given document.
    ///
    /// Upon success, returns the outputs of the workflow.
    pub async fn evaluate_workflow(
        &self,
        document: &Document,
        workflow_name: &str,
        inputs: WorkflowInputs,
        eval_root_dir: impl AsRef<Path>,
    ) -> EvaluationResult<Outputs> {
        let workflow = document
            .local_workflow_by_name(workflow_name)
            .with_context(|| {
                format!("document does not contain a workflow named `{workflow_name}`")
            })?;

        // We cannot evaluate a document with errors
        if document.has_errors() {
            return Err(anyhow!("cannot evaluate a document with errors").into());
        }

        let images = self.workflow_images(document, workflow, &inputs);

        let evaluation = self.perform_workflow_evaluation(
            document,
            workflow.name(),
            inputs,
            eval_root_dir.as_ref(),
            workflow.name(),
            "",
        );

        tokio::pin!(evaluation);

        let result = tokio::select! {
            biased;
            result = &mut evaluation => result,
            () = self.prefetch_images(images) => evaluation.await,
        };

        if self.cancellation().user_canceled()
            && self.cancellation().state() == CancellationContextState::Canceling
        {
            return Err(EvaluationError::Canceled);
        }

        result
    }

    /// Performs the evaluation of the workflow of the given document.
    ///
    /// This method skips checking the document (and its transitive imports) for
    /// analysis errors as the check occurs at the `evaluate` entrypoint.
    ///
    /// `path` is the call path of this workflow relative to the root workflow.
    async fn perform_workflow_evaluation(
        &self,
        document: &Document,
        workflow_name: &str,
        inputs: WorkflowInputs,
        eval_root_dir: &Path,
        id: &str,
        path: &str,
    ) -> EvaluationResult<Outputs> {
        // Validate the inputs for the workflow
        let workflow = document
            .local_workflow_by_name(workflow_name)
            .with_context(|| {
                format!("document does not contain a workflow named `{workflow_name}`")
            })?;
        inputs.validate(document, workflow, None).with_context(|| {
            format!(
                "failed to validate the inputs to workflow `{workflow}`",
                workflow = workflow.name()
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
                    anyhow!("workflow evaluation is only supported for WDL 1.x documents").into(),
                );
            }
        };

        debug!(
            workflow_id = id,
            workflow_name = workflow.name(),
            document = %document.uri(),
            "evaluating workflow",
        );

        // Find the workflow in the AST
        let definition = ast
            .workflows()
            .find(|workflow| workflow.name().text() == workflow_name)
            .with_context(|| {
                format!(
                    "workflow `{workflow_name}` is missing from the AST for document `{document}`",
                    document = document.uri()
                )
            })?;

        // Build an evaluation graph for the workflow
        let mut diagnostics = Diagnostics::default();

        // We need to provide inputs to the workflow graph builder to avoid
        // adding dependency edges from the default expressions if a
        // value was provided
        let graph = WorkflowGraphBuilder::default().build(
            &definition,
            &mut diagnostics,
            |name| inputs.contains(name),
            |name| document.struct_by_name(name).is_some() || document.enum_by_name(name).is_some(),
        );
        assert!(
            diagnostics.is_empty(),
            "workflow evaluation graph should have no diagnostics"
        );

        // Split the root subgraph for every conditional and scatter statement
        let mut subgraph = Subgraph::new(&graph);
        let subgraphs = subgraph.split(&graph);

        // Create the temp directory now as it may be needed for workflow
        // evaluation
        let temp_dir = eval_root_dir.join("tmp");
        fs::create_dir_all(&temp_dir).with_context(|| {
            format!(
                "failed to create directory `{path}`",
                path = temp_dir.display()
            )
        })?;

        // Write the inputs to the workflow's root directory
        write_json_file(eval_root_dir.join(INPUTS_FILE), &inputs)?;

        let calls_dir = eval_root_dir.join("calls");
        fs::create_dir_all(&calls_dir).with_context(|| {
            format!(
                "failed to create directory `{path}`",
                path = temp_dir.display()
            )
        })?;

        let document_path = document.uri();
        let base_dir = EvaluationPath::parent_of(document_path.as_str()).with_context(|| {
            format!(
                "document `{path}` does not have a parent directory",
                path = document.path()
            )
        })?;

        let state = Arc::new(State {
            evaluator: self.clone(),
            document: document.clone(),
            workflow: workflow.clone(),
            inputs,
            scopes: Default::default(),
            graph,
            subgraphs,
            base_dir,
            temp_dir,
            calls_dir,
            output_evaluated: AtomicBool::new(false),
            call_path: path.to_string(),
        });

        // Evaluate the root graph to completion
        state
            .clone()
            .evaluate_subgraph(Scopes::ROOT_INDEX, subgraph, Arc::new(id.to_string()))
            .await?;

        let mut outputs: Outputs = state.scopes.write().await.take(Scopes::OUTPUT_INDEX).into();
        if let Some(section) = definition.output() {
            let indexes: HashMap<_, _> = section
                .declarations()
                .enumerate()
                .map(|(i, d)| (d.name().hashable(), i))
                .collect();
            outputs.sort_by(move |a, b| indexes[a].cmp(&indexes[b]))
        }

        // Write the outputs to the workflow's root directory
        write_json_file(eval_root_dir.join(OUTPUTS_FILE), &outputs)?;
        Ok(outputs)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::read_to_string;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    use crankshaft::events::Event;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;
    use tokio::sync::broadcast::error::RecvError;
    use wdl_analysis::Analyzer;
    use wdl_analysis::Config as AnalysisConfig;
    use wdl_analysis::DiagnosticsConfig;

    use super::*;
    use crate::CancellationContext;
    use crate::ContainerImageOverrides;
    use crate::EngineEvent;
    use crate::Events;
    use crate::config::Config;
    use crate::config::FailureMode;
    use crate::v1::Engine;

    async fn analyze_wdl_1_4(root_dir: &TempDir, source: &str) -> Document {
        fs::write(root_dir.path().join("source.wdl"), source)
            .expect("failed to write WDL source file");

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
        let document = results
            .iter()
            .find(|result| result.document().uri().path().ends_with("source.wdl"))
            .expect("expected `source.wdl` analysis result")
            .document();
        assert!(
            !document.has_errors(),
            "source should analyze without errors"
        );
        document.clone()
    }

    struct PrefetchGate {
        started: AtomicUsize,
        permits: tokio::sync::Semaphore,
    }

    impl PrefetchGate {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                started: AtomicUsize::new(0),
                permits: tokio::sync::Semaphore::new(0),
            })
        }
    }

    async fn prefetch_evaluator(gate: Option<Arc<PrefetchGate>>) -> Evaluator {
        use std::future::pending;

        use tokio::sync::Notify;

        use crate::ImageSource;
        use crate::Object;
        use crate::TaskInputs;
        use crate::backend::ExecuteTaskRequest;
        use crate::backend::TaskExecutionBackend;
        use crate::backend::TaskExecutionConstraints;
        use crate::backend::TaskExecutionResult;
        use crate::http::tests::NotImplementedHttpClient;

        struct Backend {
            later_pull_started: Notify,
            gate: Option<Arc<PrefetchGate>>,
        }

        impl TaskExecutionBackend for Backend {
            fn name(&self) -> &'static str {
                "prefetch-test"
            }

            fn constraints(
                &self,
                _: &TaskInputs,
                _: &Object,
                _: &ContainerImageOverrides,
                _: &Object,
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

            fn prefetch_image<'a>(
                &'a self,
                image: &'a ImageSource,
                cancellation: &'a CancellationToken,
            ) -> BoxFuture<'a, Result<()>> {
                async move {
                    if let Some(gate) = &self.gate {
                        gate.started.fetch_add(1, Ordering::SeqCst);
                        tokio::select! {
                            _ = cancellation.cancelled() => return Ok(()),
                            permit = gate.permits.acquire() => permit?.forget(),
                        }
                        return Ok(());
                    }

                    if image == &ImageSource::Docker("later:test".into()) {
                        self.later_pull_started.notify_one();
                        pending::<()>().await;
                    }
                    bail!("simulated prefetch failure");
                }
                .boxed()
            }

            fn execute<'a>(
                &'a self,
                request: &'a ExecuteTaskRequest<'a>,
            ) -> BoxFuture<'a, Result<Option<TaskExecutionResult>>> {
                async move {
                    assert!(request.name.starts_with("first-"));
                    self.later_pull_started.notified().await;
                    bail!("first task stopped the test");
                }
                .boxed()
            }
        }

        let mut config = Config::default();
        config.task.container = "first:test".into();
        let backend = Backend {
            later_pull_started: Notify::new(),
            gate,
        };
        let engine = Engine::new_with_backend(config, NotImplementedHttpClient, Box::new(backend))
            .await
            .unwrap();
        engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        )
    }

    #[tokio::test]
    async fn it_limits_concurrent_image_prefetches() {
        use std::time::Duration;

        use super::prefetch::MAX_PREFETCHES;
        use crate::ImageSource;

        let total = MAX_PREFETCHES + 3;
        let gate = PrefetchGate::new();
        let evaluator = prefetch_evaluator(Some(gate.clone())).await;
        let images = (0..total)
            .map(|i| ImageSource::Docker(format!("image-{i}:test")))
            .collect();
        let prefetch = evaluator.prefetch_images(images);
        tokio::pin!(prefetch);

        // Hold all pulls open, then allow exactly one to complete at a time.
        for expected in MAX_PREFETCHES..=total {
            assert!(futures::poll!(&mut prefetch).is_pending());
            assert_eq!(gate.started.load(Ordering::SeqCst), expected);
            gate.permits.add_permits(1);
        }

        gate.permits.add_permits(MAX_PREFETCHES - 1);
        tokio::time::timeout(Duration::from_secs(5), prefetch)
            .await
            .expect("prefetch did not complete");
        assert_eq!(gate.started.load(Ordering::SeqCst), total);
    }

    #[tokio::test]
    async fn it_stops_active_and_queued_prefetches_on_workflow_cancellation() {
        use super::prefetch::MAX_PREFETCHES;
        use crate::ImageSource;

        let gate = PrefetchGate::new();
        let evaluator = prefetch_evaluator(Some(gate.clone())).await;
        let images = (0..=MAX_PREFETCHES)
            .map(|i| ImageSource::Docker(format!("image-{i}:test")))
            .collect();
        let prefetch = evaluator.prefetch_images(images);
        tokio::pin!(prefetch);

        // Fill every slot and leave one image queued.
        assert!(futures::poll!(&mut prefetch).is_pending());
        assert_eq!(gate.started.load(Ordering::SeqCst), MAX_PREFETCHES);
        let _ = evaluator.cancellation().cancel();

        // No permits are released and no further pulls should start.
        tokio::time::timeout(std::time::Duration::from_secs(5), prefetch)
            .await
            .expect("prefetch did not stop on cancellation");
        assert_eq!(gate.started.load(Ordering::SeqCst), MAX_PREFETCHES);
    }

    #[tokio::test]
    async fn it_ignores_prefetch_failure_for_a_skipped_conditional_call() {
        let root = TempDir::new().unwrap();
        let document = analyze_wdl_1_4(
            &root,
            r#"version 1.4
task skipped {
    command <<<echo skipped>>>
    requirements { container: "skipped:test" }
}
workflow main {
    if (false) {
        call skipped
    }
}
"#,
        )
        .await;

        // A closed semaphore makes the speculative pull fail immediately.
        let gate = PrefetchGate::new();
        gate.permits.close();
        let evaluator = prefetch_evaluator(Some(gate.clone())).await;
        evaluator
            .evaluate_workflow(
                &document,
                "main",
                WorkflowInputs::default(),
                root.path().join("run"),
            )
            .await
            .expect("a failed pull for a skipped call should not fail the workflow");
        assert_eq!(gate.started.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn it_prefetches_subworkflow_images_during_execution() {
        use std::collections::BTreeSet;
        use std::time::Duration;

        use crate::ImageSource;

        let root = TempDir::new().unwrap();
        fs::write(
            root.path().join("dep.wdl"),
            r#"version 1.4
    task later {
        command <<<echo later>>>
        requirements { container: ["later:test", "fallback:test"] }
    }
    workflow child {
        call later
        call later as same_image
    }
    "#,
        )
        .unwrap();

        let document = analyze_wdl_1_4(
            &root,
            r#"version 1.4
    import "dep.wdl" as dep
    task first {
        command <<<echo first>>>
        requirements { container: "*" }
    }
    workflow main {
        call first
        call dep.child after first
    }
    "#,
        )
        .await;

        let evaluator = prefetch_evaluator(None).await;
        let inputs = WorkflowInputs::default();

        assert_eq!(
            evaluator.workflow_images(
                &document,
                document.local_workflow_by_name("main").unwrap(),
                &inputs,
            ),
            BTreeSet::from([
                ImageSource::Docker("first:test".into()),
                ImageSource::Docker("later:test".into()),
            ]),
        );

        let error = tokio::time::timeout(
            Duration::from_secs(5),
            evaluator.evaluate_workflow(&document, "main", inputs, root.path().join("run")),
        )
        .await
        .expect("evaluation waited for the speculative pull to finish")
        .unwrap_err();
        assert!(error.to_string().contains("first task stopped the test"));
    }

    #[tokio::test]
    async fn it_prefetches_supported_images_from_requirements_and_runtime() {
        use std::collections::BTreeSet;

        use crate::ImageSource;

        let root = TempDir::new().unwrap();
        let document = analyze_wdl_1_4(
            &root,
            r#"version 1.4

task alias_image {
    command <<<echo alias>>>
    requirements { docker: "alias:test" }
}

task candidates {
    command <<<echo candidates>>>
    runtime { docker: ["file:///local.sif", "supported:test", "fallback:test"] }
}

task dynamic_image {
    input { String image }
    command <<<echo dynamic>>>
    requirements { container: [image, "unused:test"] }
}

workflow main {
    call alias_image
    call candidates
    call dynamic_image { image = "dynamic:test" }
}
"#,
        )
        .await;

        let evaluator = prefetch_evaluator(None).await;
        let workflow = document.local_workflow_by_name("main").unwrap();
        assert_eq!(
            evaluator.workflow_images(&document, workflow, &WorkflowInputs::default()),
            BTreeSet::from([
                ImageSource::Docker("alias:test".into()),
                ImageSource::Docker("supported:test".into()),
            ]),
        );
    }

    #[tokio::test]
    async fn it_prefetches_per_call_overrides_for_reexported_tasks() {
        use std::collections::BTreeSet;

        use crate::ImageSource;
        use crate::TaskInputs;

        let root = TempDir::new().unwrap();
        fs::write(
            root.path().join("base.wdl"),
            r#"version 1.4
task example {
    command <<<echo example>>>
    requirements { container: "original:test" }
}
"#,
        )
        .unwrap();
        fs::write(
            root.path().join("entry.wdl"),
            r#"version 1.4
import { example as exposed } from "base.wdl"
struct Marker { Int value }
"#,
        )
        .unwrap();
        let document = analyze_wdl_1_4(
            &root,
            r#"version 1.4
import "entry.wdl"
workflow main {
    call entry.exposed as first
    call entry.exposed as second
    call entry.exposed as third
}
"#,
        )
        .await;

        let mut inputs = WorkflowInputs::default();
        let mut first = TaskInputs::default();
        first.override_requirement("container", "first:override".to_string());
        inputs
            .calls_mut()
            .insert("first".into(), Inputs::Task(first));
        let mut second = TaskInputs::default();
        second.override_requirement(
            "container",
            Array::new_unchecked(
                ArrayType::new(PrimitiveType::String),
                vec![
                    Value::from("file:///local.sif".to_string()),
                    Value::from("second:override".to_string()),
                ],
            ),
        );
        inputs
            .calls_mut()
            .insert("second".into(), Inputs::Task(second));

        let evaluator = prefetch_evaluator(None).await;
        let workflow = document.local_workflow_by_name("main").unwrap();
        assert_eq!(
            evaluator.workflow_images(&document, workflow, &inputs),
            BTreeSet::from([
                ImageSource::Docker("first:override".into()),
                ImageSource::Docker("second:override".into()),
                ImageSource::Docker("original:test".into()),
            ]),
        );
    }

    #[tokio::test]
    async fn it_writes_input_and_output_files() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        fs::write(
            root_dir.path().join("source.wdl"),
            r#"
version 1.2

task foo {
    input {
        String a
        Int b
        Array[String] c
    }

    command <<<>>>

    output {
        String x = a
        Int y = b
        Array[String] z = c
    }
}

workflow test {
    input {
        String a
        Int b
        Array[String] c
    }

    call foo {
        a = "foo",
        b = 10,
        c = ["foo", "bar", "baz"]
    }

    call foo as bar {
        a = "bar",
        b = 1,
        c = []
    }

    output {
        String x = a
        Int y = b
        Array[String] z = c
    }
}
"#,
        )
        .expect("failed to write WDL source file");

        // Analyze the source file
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
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        // Evaluate the `test` workflow in `source.wdl` using the default local
        // backend
        let mut inputs = WorkflowInputs::default();
        inputs.set("a", "qux".to_string());
        inputs.set("b", 1234);
        inputs.set(
            "c",
            Array::new(
                ArrayType::new(PrimitiveType::String),
                ["jam".to_string(), "cakes".to_string()],
            )
            .unwrap(),
        );
        let outputs_dir = root_dir.path().join("outputs");
        let outputs = evaluator
            .evaluate_workflow(
                results.first().expect("should have result").document(),
                "test",
                inputs,
                &outputs_dir,
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow");
        assert_eq!(outputs.iter().count(), 3, "expected three outputs");

        // Check the workflow inputs.json
        assert_eq!(
            read_to_string(outputs_dir.join("inputs.json"))
                .expect("failed to read workflow `inputs.json`"),
            "{\n  \"a\": \"qux\",\n  \"b\": 1234,\n  \"c\": [\n    \"jam\",\n    \"cakes\"\n  ]\n}"
        );

        // Check the workflow outputs.json
        assert_eq!(
            read_to_string(outputs_dir.join("outputs.json"))
                .expect("failed to read workflow `outputs.json`"),
            "{\n  \"x\": \"qux\",\n  \"y\": 1234,\n  \"z\": [\n    \"jam\",\n    \"cakes\"\n  ]\n}"
        );

        // Check the `foo` call inputs.json
        assert_eq!(
            read_to_string(outputs_dir.join("calls/foo/inputs.json"))
                .expect("failed to read foo `inputs.json`"),
            "{\n  \"a\": \"foo\",\n  \"b\": 10,\n  \"c\": [\n    \"foo\",\n    \"bar\",\n    \
             \"baz\"\n  ]\n}"
        );

        // Check the `foo` call outputs.json
        assert_eq!(
            read_to_string(outputs_dir.join("calls/foo/outputs.json"))
                .expect("failed to read foo `outputs.json`"),
            "{\n  \"x\": \"foo\",\n  \"y\": 10,\n  \"z\": [\n    \"foo\",\n    \"bar\",\n    \
             \"baz\"\n  ]\n}"
        );

        // Check the `bar` call inputs.json
        assert_eq!(
            read_to_string(outputs_dir.join("calls/bar/inputs.json"))
                .expect("failed to read bar `inputs.json`"),
            "{\n  \"a\": \"bar\",\n  \"b\": 1,\n  \"c\": []\n}"
        );

        // Check the `bar` call outputs.json
        assert_eq!(
            read_to_string(outputs_dir.join("calls/bar/outputs.json"))
                .expect("failed to read bar `outputs.json`"),
            "{\n  \"x\": \"bar\",\n  \"y\": 1,\n  \"z\": []\n}"
        );
    }

    #[tokio::test]
    async fn it_evaluates_selected_import_calls() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        fs::write(
            root_dir.path().join("lib.wdl"),
            r#"
version 1.4

task make_message {
    command <<<>>>

    output {
        String message = "hello from selected import"
    }
}
"#,
        )
        .expect("failed to write imported WDL source file");
        fs::write(
            root_dir.path().join("source.wdl"),
            r#"
version 1.4

import { make_message } from "lib.wdl"

workflow test {
    call make_message

    output {
        String message = make_message.message
    }
}
"#,
        )
        .expect("failed to write WDL source file");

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
        let document = results
            .iter()
            .find(|result| result.document().uri().path().ends_with("source.wdl"))
            .expect("expected `source.wdl` analysis result")
            .document();

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let outputs_dir = root_dir.path().join("outputs");
        let outputs = evaluator
            .evaluate_workflow(document, "test", WorkflowInputs::default(), &outputs_dir)
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow");

        assert_eq!(
            outputs
                .get("message")
                .expect("expected workflow output")
                .as_string()
                .expect("expected string output")
                .as_str(),
            "hello from selected import"
        );
    }

    #[tokio::test]
    async fn input_validation_gates_workflow_execution() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let marker = root_dir.path().join("marker");
        let document = analyze_wdl_1_4(
            &root_dir,
            &format!(
                r#"
version 1.4

task touch {{
    command <<<touch '{marker}'>>>
}}

workflow test {{
    input {{
        Int n = 2

        validation {{
            false: "the input validation gate is closed",
        }}
    }}

    call touch as top

    scatter (i in range(n)) {{
        if (i >= 0) {{
            call touch as nested
        }}
    }}

    if (true) {{
        call touch as conditional
    }}
}}
"#,
                marker = marker.display()
            ),
        )
        .await;

        let events = Events::default().with_engine(100);
        let mut receiver = events.subscribe_engine().unwrap();
        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            events,
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let outputs_dir = root_dir.path().join("outputs");
        let e = evaluator
            .evaluate_workflow(&document, "test", WorkflowInputs::default(), &outputs_dir)
            .await
            .expect_err("workflow evaluation should fail");
        let EvaluationError::Source(e) = e else {
            panic!("unexpected evaluation error: {e}", e = e.to_string());
        };
        assert_eq!(
            e.diagnostic.message(),
            "input validation failed for workflow `test`:\n  - the input validation gate is closed"
        );

        // No call should have been evaluated
        assert!(!marker.exists(), "a call was executed");
        assert!(
            fs::read_dir(outputs_dir.join("calls"))
                .expect("calls directory should exist")
                .next()
                .is_none(),
            "a call was evaluated"
        );
        while let Ok(event) = receiver.try_recv() {
            assert!(
                !matches!(event, EngineEvent::TaskInitializing { .. }),
                "unexpected task event: {event:?}"
            );
        }
    }

    #[tokio::test]
    async fn output_validation_fails_before_outputs_are_exposed() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let document = analyze_wdl_1_4(
            &root_dir,
            r#"
version 1.4

workflow test {
    input {
        Int value = 0
    }

    output {
        Int result = value

        validation {
            result > 0: "result ~{result} must be positive",
            result < 0: "result ~{result} must be negative",
        }
    }
}
"#,
        )
        .await;

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let outputs_dir = root_dir.path().join("outputs");
        let e = evaluator
            .evaluate_workflow(&document, "test", WorkflowInputs::default(), &outputs_dir)
            .await
            .expect_err("workflow evaluation should fail");
        let EvaluationError::Source(e) = e else {
            panic!("unexpected evaluation error: {e}", e = e.to_string());
        };
        assert_eq!(
            e.diagnostic.message(),
            "output validation failed for workflow `test`:\n  - result 0 must be positive\n  - \
             result 0 must be negative"
        );
        assert!(!outputs_dir.join(OUTPUTS_FILE).exists());
    }

    #[tokio::test]
    async fn it_evaluates_a_non_first_workflow() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let document = analyze_wdl_1_4(
            &root_dir,
            r#"
version 1.4

workflow first {
    output {
        String selected = "first"
    }
}

workflow second {
    output {
        String selected = "second"
    }
}
"#,
        )
        .await;

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let outputs = evaluator
            .evaluate_workflow(
                &document,
                "second",
                WorkflowInputs::default(),
                root_dir.path().join("outputs"),
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate the second workflow");

        assert_eq!(
            outputs
                .get("selected")
                .expect("expected selected output")
                .as_string()
                .expect("expected string output")
                .as_str(),
            "second"
        );
    }

    #[tokio::test]
    async fn it_evaluates_a_same_document_subworkflow() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let document = analyze_wdl_1_4(
            &root_dir,
            r#"
version 1.4

workflow parent {
    input {
        Int value
    }

    call child {
        value = value
    }

    output {
        Int result = child.result
    }
}

workflow child {
    input {
        Int value
    }

    output {
        Int result = value + 1
    }
}
"#,
        )
        .await;

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );
        let mut inputs = WorkflowInputs::default();
        inputs.set("value", 41);

        let outputs = evaluator
            .evaluate_workflow(&document, "parent", inputs, root_dir.path().join("outputs"))
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate the parent workflow");

        assert_eq!(
            outputs
                .get("result")
                .expect("expected result output")
                .as_integer()
                .expect("expected integer output"),
            42
        );
    }

    #[tokio::test]
    async fn it_evaluates_the_unwrap_operator() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let document = analyze_wdl_1_4(
            &root_dir,
            r#"
version 1.4

task unwrap_in_task {
    input {
        Int? maybe_five = 5
        Int? nothing
    }

    command <<<>>>

    output {
        Int untaken = if false then maybe_five! else 0
        Int untaken_none = if false then nothing! else 0
    }
}

workflow test_unwrap {
    Int? maybe_five = 5
    Int? maybe_ten = 10
    Int? nothing = None

    call unwrap_in_task

    output {
        Int certainly_five = maybe_five!
        Int fifteen = maybe_five! + maybe_ten!
        Int untaken = if false then maybe_five! else 0
        Int untaken_none = if true then 0 else nothing!
        Int task_untaken = unwrap_in_task.untaken
        Int task_untaken_none = unwrap_in_task.untaken_none
    }
}
"#,
        )
        .await;

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let outputs = evaluator
            .evaluate_workflow(
                &document,
                "test_unwrap",
                WorkflowInputs::default(),
                root_dir.path().join("outputs"),
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow");

        let get = |name: &str| {
            outputs
                .get(name)
                .unwrap_or_else(|| panic!("expected `{name}` output"))
                .as_integer()
                .expect("expected integer output")
        };
        assert_eq!(get("certainly_five"), 5);
        assert_eq!(get("fifteen"), 15);
        assert_eq!(get("untaken"), 0);
        assert_eq!(get("untaken_none"), 0);
        assert_eq!(get("task_untaken"), 0);
        assert_eq!(get("task_untaken_none"), 0);
    }

    #[tokio::test]
    async fn it_fails_to_unwrap_none() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let document = analyze_wdl_1_4(
            &root_dir,
            r#"
version 1.4

workflow unwrap_none_fail {
    Int? maybe_five = None
    Int five = maybe_five!

    output {
        Int result = five
    }
}
"#,
        )
        .await;

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let error = evaluator
            .evaluate_workflow(
                &document,
                "unwrap_none_fail",
                WorkflowInputs::default(),
                root_dir.path().join("outputs"),
            )
            .await
            .map_err(|e| e.to_string())
            .expect_err("workflow should fail");

        assert!(
            error.contains("cannot unwrap a `None` value"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn it_evaluates_an_unwrap_of_none_in_a_placeholder_to_empty() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let document = analyze_wdl_1_4(
            &root_dir,
            r#"
version 1.4

workflow unwrap_placeholder {
    input {
        String salutation = "hello"
        String? name1
        String? name2 = "Fred"
    }

    output {
        String greeting1 = "~{salutation + ' ' + name1! + ' '}nice to meet you!"
        String greeting2 = "~{salutation + ' ' + name2! + ', '}nice to meet you!"
    }
}
"#,
        )
        .await;

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let outputs = evaluator
            .evaluate_workflow(
                &document,
                "unwrap_placeholder",
                WorkflowInputs::default(),
                root_dir.path().join("outputs"),
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow");

        let get = |name: &str| {
            outputs
                .get(name)
                .unwrap_or_else(|| panic!("expected `{name}` output"))
                .as_string()
                .expect("expected string output")
                .to_string()
        };
        assert_eq!(get("greeting1"), "nice to meet you!");
        assert_eq!(get("greeting2"), "hello Fred, nice to meet you!");
    }

    #[tokio::test]
    async fn it_evaluates_a_reexported_workflow_by_its_defining_name() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        fs::write(
            root_dir.path().join("base.wdl"),
            r#"
version 1.4

workflow child {
    output {
        String message = "from child"
    }
}
"#,
        )
        .expect("failed to write base WDL source file");
        fs::write(
            root_dir.path().join("entry.wdl"),
            r#"
version 1.4

import { child as exposed } from "base.wdl"

struct Marker {
    Int value
}
"#,
        )
        .expect("failed to write entry WDL source file");
        let document = analyze_wdl_1_4(
            &root_dir,
            r#"
version 1.4

import "entry.wdl"

workflow main {
    call entry.exposed

    output {
        String message = exposed.message
    }
}
"#,
        )
        .await;

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let outputs = evaluator
            .evaluate_workflow(
                &document,
                "main",
                WorkflowInputs::default(),
                root_dir.path().join("outputs"),
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate the re-exported workflow");

        assert_eq!(
            outputs
                .get("message")
                .expect("expected message output")
                .as_string()
                .expect("expected string output")
                .as_str(),
            "from child"
        );
    }

    #[tokio::test]
    async fn it_evaluates_namespaced_call_to_reexported_task() {
        // `entry.wdl` re-exports `make_message` from `lib.wdl` into its
        // scope, and `source.wdl` imports `entry.wdl` by namespace. A
        // call to `entry.make_message` must reach the re-exported task.
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        fs::write(
            root_dir.path().join("lib.wdl"),
            r#"
version 1.4

task make_message {
    command <<<>>>

    output {
        String message = "hello from re-exported task"
    }
}
"#,
        )
        .expect("failed to write imported WDL source file");
        fs::write(
            root_dir.path().join("entry.wdl"),
            r#"
version 1.4

import * from "lib.wdl"

task entry_local {
    command <<<>>>
}
"#,
        )
        .expect("failed to write entry WDL source file");
        fs::write(
            root_dir.path().join("source.wdl"),
            r#"
version 1.4

import "entry.wdl"

workflow test {
    call entry.make_message

    output {
        String message = make_message.message
    }
}
"#,
        )
        .expect("failed to write WDL source file");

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
        let document = results
            .iter()
            .find(|result| result.document().uri().path().ends_with("source.wdl"))
            .expect("expected `source.wdl` analysis result")
            .document();

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let outputs_dir = root_dir.path().join("outputs");
        let outputs = evaluator
            .evaluate_workflow(document, "test", WorkflowInputs::default(), &outputs_dir)
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow");

        assert_eq!(
            outputs
                .get("message")
                .expect("expected workflow output")
                .as_string()
                .expect("expected string output")
                .as_str(),
            "hello from re-exported task"
        );
    }

    /// Writes the given files beneath `root`, analyzes them with WDL 1.4
    /// enabled, and returns the analyzed document whose path ends with
    /// `entry`.
    async fn analyze_wdl_1_4_files(root: &Path, files: &[(&str, &str)], entry: &str) -> Document {
        for (path, contents) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("path should have a parent"))
                .expect("failed to create WDL source directory");
            fs::write(path, contents).expect("failed to write WDL source file");
        }

        let analyzer = Analyzer::new(
            AnalysisConfig::default().with_diagnostics_config(DiagnosticsConfig::except_all()),
            |(), _, _, _| async {},
        );
        analyzer
            .add_directory(root)
            .await
            .expect("failed to add directory");
        let results = analyzer
            .analyze(())
            .await
            .expect("failed to analyze document");
        results
            .iter()
            .find(|result| result.document().uri().path().ends_with(entry))
            .unwrap_or_else(|| panic!("expected `{entry}` analysis result"))
            .document()
            .clone()
    }

    /// Evaluates the named workflow and returns its outputs as JSON.
    async fn evaluate_to_json(
        document: &Document,
        name: &str,
        inputs: WorkflowInputs,
        outputs_dir: &Path,
    ) -> Result<serde_json::Value, String> {
        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let outputs = evaluator
            .evaluate_workflow(document, name, inputs, outputs_dir)
            .await
            .map_err(|e| e.to_string())?;
        Ok(serde_json::to_value(&outputs).expect("outputs should serialize"))
    }

    /// A library of callables used by the scope-merging import tests.
    const SCOPE_MERGE_LIB: &str = r#"
version 1.4

struct Record {
    Int value
}

enum Status {
    Ready,
    Done
}

task greet {
    input {
        String name
    }

    command <<<>>>

    output {
        String message = "hello, ~{name}"
    }
}

workflow sub {
    input {
        Int x
    }

    call greet { name = "sub-~{x}" }

    output {
        Int doubled = x * 2
        String message = greet.message
    }
}
"#;

    #[tokio::test]
    async fn it_evaluates_wildcard_import_task_and_workflow() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let document = analyze_wdl_1_4_files(
            root_dir.path(),
            &[
                ("lib.wdl", SCOPE_MERGE_LIB),
                (
                    "source.wdl",
                    r#"
version 1.4

import * from "lib.wdl"

workflow main {
    call greet { name = "world" }
    call sub { x = 21 }

    output {
        String greeting = greet.message
        Int doubled = sub.doubled
        String nested = sub.message
    }
}
"#,
                ),
            ],
            "source.wdl",
        )
        .await;
        assert!(
            !document.has_errors(),
            "source should analyze without errors"
        );

        let outputs = evaluate_to_json(
            &document,
            "main",
            WorkflowInputs::default(),
            &root_dir.path().join("outputs"),
        )
        .await
        .expect("failed to evaluate workflow");
        assert_eq!(
            outputs,
            serde_json::json!({
                "greeting": "hello, world",
                "doubled": 42,
                "nested": "hello, sub-21",
            })
        );
    }

    #[tokio::test]
    async fn it_evaluates_selected_import_with_renames_and_call_aliases() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let document = analyze_wdl_1_4_files(
            root_dir.path(),
            &[
                ("lib.wdl", SCOPE_MERGE_LIB),
                (
                    "source.wdl",
                    r#"
version 1.4

import { greet as say_hi, sub as run_sub } from "lib.wdl"

workflow main {
    call say_hi as hi { name = "alias" }
    call run_sub as pipe { x = 5 }

    output {
        String greeting = hi.message
        Int doubled = pipe.doubled
        String nested = pipe.message
    }
}
"#,
                ),
            ],
            "source.wdl",
        )
        .await;
        assert!(
            !document.has_errors(),
            "source should analyze without errors"
        );

        let outputs_dir = root_dir.path().join("outputs");
        let outputs = evaluate_to_json(&document, "main", WorkflowInputs::default(), &outputs_dir)
            .await
            .expect("failed to evaluate workflow");
        assert_eq!(
            outputs,
            serde_json::json!({
                "greeting": "hello, alias",
                "doubled": 10,
                "nested": "hello, sub-5",
            })
        );

        // Call directories are named after the call aliases
        assert!(outputs_dir.join("calls/hi/outputs.json").is_file());
        assert!(outputs_dir.join("calls/pipe/outputs.json").is_file());
    }

    #[tokio::test]
    async fn it_evaluates_transitively_reexported_callables_and_types() {
        // Each case is `(mid.wdl import, source.wdl import, call prefix, task,
        // workflow, struct, enum)`.
        let cases = [
            (
                "import * from \"base.wdl\"",
                "import * from \"mid.wdl\"",
                "",
                "greet",
                "sub",
                "Record",
                "Status",
            ),
            (
                "import { greet as say_hi, sub as run_sub, Record as Item, Status as Code } from \
                 \"base.wdl\"",
                "import * from \"mid.wdl\"",
                "",
                "say_hi",
                "run_sub",
                "Item",
                "Code",
            ),
            (
                "import * from \"base.wdl\"",
                "import { greet as say_hi, sub as run_sub, Record as Item, Status as Code } from \
                 \"mid.wdl\"",
                "",
                "say_hi",
                "run_sub",
                "Item",
                "Code",
            ),
            (
                "import { greet as g1, sub as s1, Record as R1, Status as S1 } from \"base.wdl\"",
                "import { g1 as say_hi, s1 as run_sub, R1 as Item, S1 as Code } from \"mid.wdl\"",
                "",
                "say_hi",
                "run_sub",
                "Item",
                "Code",
            ),
            (
                "import { greet as say_hi, sub as run_sub, Record as Item, Status as Code } from \
                 \"base.wdl\"",
                "import \"mid.wdl\" as m",
                "m.",
                "say_hi",
                "run_sub",
                "Item",
                "Code",
            ),
        ];

        for (mid_import, source_import, prefix, task, workflow, record, status) in cases {
            let root_dir = TempDir::new().expect("failed to create temporary directory");
            let mid = format!("version 1.4\n\n{mid_import}\n\nstruct Marker {{ Int value }}\n");
            let source = format!(
                r#"
version 1.4

{source_import}

workflow main {{
    input {{
        {record} rec = {record} {{ value: 3 }}
        {status} initial = {status}.Ready
    }}

    call {prefix}{task} as hi {{ name = "transitive" }}
    call {prefix}{workflow} as pipe {{ x = rec.value }}

    output {{
        String greeting = hi.message
        Int doubled = pipe.doubled
        String nested = pipe.message
        Int value = rec.value
        Boolean ready = initial == {status}.Ready
        String done = "~{{{status}.Done}}"
    }}
}}
"#
            );

            let document = analyze_wdl_1_4_files(
                root_dir.path(),
                &[
                    ("base.wdl", SCOPE_MERGE_LIB),
                    ("mid.wdl", &mid),
                    ("source.wdl", &source),
                ],
                "source.wdl",
            )
            .await;
            assert!(
                !document.has_errors(),
                "source should analyze without errors: {:?}\n{source}",
                document
                    .diagnostics()
                    .map(|d| d.message().to_string())
                    .collect::<Vec<_>>()
            );

            let outputs = evaluate_to_json(
                &document,
                "main",
                WorkflowInputs::default(),
                &root_dir.path().join("outputs"),
            )
            .await
            .unwrap_or_else(|e| panic!("failed to evaluate workflow: {e}\n{source}"));
            assert_eq!(
                outputs,
                serde_json::json!({
                    "greeting": "hello, transitive",
                    "doubled": 6,
                    "nested": "hello, sub-3",
                    "value": 3,
                    "ready": true,
                    "done": "Done",
                }),
                "unexpected outputs for {source}"
            );
        }
    }

    #[tokio::test]
    async fn it_evaluates_nested_imported_workflow_with_nested_inputs_and_files() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let wdl_dir = root_dir.path().join("wdl");
        let document = analyze_wdl_1_4_files(
            &wdl_dir,
            &[
                (
                    "tasks/tasks.wdl",
                    r#"
version 1.4

task count_lines {
    input {
        File infile
        String label = "default"
    }

    command <<<
        awk 'END { print NR }' '~{infile}'
        echo '~{label}' > report.txt
    >>>

    output {
        Int lines = read_int(stdout())
        String tag = label
        File report = "report.txt"
    }
}
"#,
                ),
                (
                    "lib/flows.wdl",
                    r#"
version 1.4

import { count_lines as tally } from "../tasks/tasks.wdl"

workflow process {
    input {
        File infile
        File? notes
        Boolean run_extra = true
        String prefix = "flow"
    }

    call tally as primary { infile = infile }

    if (run_extra) {
        call tally as extra { infile = infile, label = prefix }
    }

    scatter (i in [1, 2]) {
        call tally as fan { infile = infile, label = "~{prefix}-~{i}" }
    }

    output {
        Int lines = primary.lines
        String primary_tag = primary.tag
        String primary_report = read_string(primary.report)
        String? extra_tag = extra.tag
        Array[String] fan_tags = fan.tag
        String notes_text = read_string(select_first([notes, infile]))
    }

    hints {
        allow_nested_inputs: true
    }
}
"#,
                ),
                (
                    "main.wdl",
                    r#"
version 1.4

import { process as pipeline } from "lib/flows.wdl"
import * from "tasks/tasks.wdl"

workflow main {
    input {
        File infile
        Boolean run_top = true
    }

    call pipeline as run { infile = infile }

    if (run_top) {
        call count_lines as top { infile = infile }
    }

    output {
        Int lines = run.lines
        String primary_tag = run.primary_tag
        String primary_report = run.primary_report
        String? extra_tag = run.extra_tag
        Array[String] fan_tags = run.fan_tags
        String notes_text = run.notes_text
        Int? top_lines = top.lines
        String? top_tag = top.tag
    }

    hints {
        allow_nested_inputs: true
    }
}
"#,
                ),
            ],
            "main.wdl",
        )
        .await;
        assert!(
            !document.has_errors(),
            "source should analyze without errors"
        );

        // Inputs live in a different directory than the WDL documents
        let inputs_dir = root_dir.path().join("inputs");
        fs::create_dir_all(inputs_dir.join("data")).expect("failed to create inputs directory");
        fs::write(inputs_dir.join("data/input.txt"), "a\nb\nc\n")
            .expect("failed to write input file");
        fs::write(inputs_dir.join("data/notes.txt"), "some notes")
            .expect("failed to write notes file");
        let inputs_path = inputs_dir.join("inputs.json");
        fs::write(
            &inputs_path,
            serde_json::json!({
                "main.infile": "data/input.txt",
                "main.top.label": "top-level",
                "main.run.notes": "data/notes.txt",
                "main.run.prefix": "custom",
                "main.run.primary.label": "deep",
            })
            .to_string(),
        )
        .expect("failed to write inputs file");

        let (name, inputs) = Inputs::parse(&document, &inputs_path)
            .expect("failed to parse inputs")
            .expect("inputs should not be empty");
        assert_eq!(name, "main");

        let workflow = document
            .local_workflow_by_name(&name)
            .expect("workflow should exist");
        let mut inputs = inputs.unwrap_workflow_inputs();
        let origin = EvaluationPath::from(inputs_dir.as_path());
        inputs
            .join_paths(&document, workflow, &|_| Ok(std::slice::from_ref(&origin)))
            .await
            .expect("failed to join input paths");
        inputs
            .validate(&document, workflow, None)
            .expect("inputs should validate");

        let outputs = evaluate_to_json(&document, &name, inputs, &root_dir.path().join("outputs"))
            .await
            .expect("failed to evaluate workflow");
        assert_eq!(
            outputs,
            serde_json::json!({
                "lines": 3,
                "primary_tag": "deep",
                "primary_report": "deep",
                "extra_tag": "custom",
                "fan_tags": ["custom-1", "custom-2"],
                "notes_text": "some notes",
                "top_lines": 3,
                "top_tag": "top-level",
            })
        );
    }

    #[tokio::test]
    async fn it_rejects_evaluation_when_scope_merged_import_has_errors() {
        let lib = r#"
version 1.4

task broken {
    command <<<>>>

    output {
        Int out = true
    }
}
"#;

        for import in [
            "import * from \"lib.wdl\"",
            "import { broken } from \"lib.wdl\"",
            "import { broken as relay } from \"mid.wdl\"",
        ] {
            let root_dir = TempDir::new().expect("failed to create temporary directory");
            let call = if import.contains("relay") {
                "relay"
            } else {
                "broken"
            };
            let body =
                format!("call {call}\n\n    output {{\n        Int out = {call}.out\n    }}");
            let source = format!("version 1.4\n\n{import}\n\nworkflow main {{\n    {body}\n}}\n");
            let document = analyze_wdl_1_4_files(
                root_dir.path(),
                &[
                    ("lib.wdl", lib),
                    (
                        "mid.wdl",
                        "version 1.4\n\nimport * from \"lib.wdl\"\n\nstruct Marker { Int value }\n",
                    ),
                    ("source.wdl", &source),
                ],
                "source.wdl",
            )
            .await;
            assert!(
                document
                    .diagnostics()
                    .all(|d| d.severity() != wdl_ast::Severity::Error),
                "the importing document itself should have no errors"
            );

            let error = evaluate_to_json(
                &document,
                "main",
                WorkflowInputs::default(),
                &root_dir.path().join("outputs"),
            )
            .await
            .expect_err("evaluation should fail");
            assert_eq!(error, "cannot evaluate a document with errors", "{source}");
        }
    }

    #[tokio::test]
    async fn it_handles_conditional_with_different_variables() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        fs::write(
            root_dir.path().join("source.wdl"),
            r#"
version 1.4

task sayColor {
    input {
        String color
    }

    command <<<
      echo "Hello, ~{color} color!"
    >>>

    output {
        String out = read_string(stdout())
    }
}

workflow foo {
    input {
        Boolean useRed = false
        Boolean useGreen = false
        Boolean useBlue = false
    }

    if (useRed) {
        String my_variable = "foo"
        String my_greeting = "Hello"
        call sayColor { input: color = "red" }
    } else if (useGreen) {
        String my_variable = "bar"
        String my_greeting = "Hi"
        call sayColor { input: color = "green" }
    } else if (useBlue) {
        String my_variable = "baz"
        call sayColor { input: color = "blue" }
    } else {
        String my_variable = "quux"
        String my_greeting = "Salutations"
        call sayColor { input: color = "unknown" }
    }

    output {
        String variable = my_variable
        String? greeting = my_greeting
        String out = sayColor.out
    }
}
"#,
        )
        .expect("failed to write WDL source file");

        // Analyze the source file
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
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        let mut inputs = WorkflowInputs::default();
        inputs.set("useBlue", true);
        let outputs_dir = root_dir.path().join("outputs_blue");
        let outputs = evaluator
            .evaluate_workflow(
                results.first().expect("should have result").document(),
                "foo",
                inputs,
                &outputs_dir,
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow with useBlue");

        assert_eq!(
            outputs
                .get("variable")
                .unwrap()
                .clone()
                .unwrap_string()
                .as_str(),
            "baz"
        );
        assert!(
            outputs.get("greeting").unwrap().is_none(),
            "greeting should be `None`"
        );
        assert_eq!(
            outputs.get("out").unwrap().clone().unwrap_string().as_str(),
            "Hello, blue color!"
        );

        let mut inputs = WorkflowInputs::default();
        inputs.set("useRed", true);
        let outputs_dir = root_dir.path().join("outputs_red");
        let outputs = evaluator
            .evaluate_workflow(
                results.first().expect("should have result").document(),
                "foo",
                inputs,
                &outputs_dir,
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow with useRed");

        assert_eq!(
            outputs
                .get("variable")
                .unwrap()
                .clone()
                .unwrap_string()
                .as_str(),
            "foo"
        );
        assert_eq!(
            outputs
                .get("greeting")
                .unwrap()
                .clone()
                .unwrap_string()
                .as_str(),
            "Hello"
        );
        assert_eq!(
            outputs.get("out").unwrap().clone().unwrap_string().as_str(),
            "Hello, red color!"
        );

        let mut inputs = WorkflowInputs::default();
        inputs.set("useGreen", true);
        let outputs_dir = root_dir.path().join("outputs_green");
        let outputs = evaluator
            .evaluate_workflow(
                results.first().expect("should have result").document(),
                "foo",
                inputs,
                &outputs_dir,
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow with useGreen");

        assert_eq!(
            outputs
                .get("variable")
                .unwrap()
                .clone()
                .unwrap_string()
                .as_str(),
            "bar"
        );
        assert_eq!(
            outputs
                .get("greeting")
                .unwrap()
                .clone()
                .unwrap_string()
                .as_str(),
            "Hi"
        );
        assert_eq!(
            outputs.get("out").unwrap().clone().unwrap_string().as_str(),
            "Hello, green color!"
        );

        let inputs = WorkflowInputs::default();
        let outputs_dir = root_dir.path().join("outputs_else");
        let outputs = evaluator
            .evaluate_workflow(
                results.first().expect("should have result").document(),
                "foo",
                inputs,
                &outputs_dir,
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow with else");

        assert_eq!(
            outputs
                .get("variable")
                .unwrap()
                .clone()
                .unwrap_string()
                .as_str(),
            "quux"
        );
        assert_eq!(
            outputs
                .get("greeting")
                .unwrap()
                .clone()
                .unwrap_string()
                .as_str(),
            "Salutations"
        );
        assert_eq!(
            outputs.get("out").unwrap().clone().unwrap_string().as_str(),
            "Hello, unknown color!"
        );
    }

    #[tokio::test]
    async fn it_reports_progress() {
        // Create two test WDL files: one with a no-op workflow to be called and
        // another with a no-op task to be called
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        fs::write(
            root_dir.path().join("other.wdl"),
            r#"
version 1.1
workflow w {}
"#,
        )
        .expect("failed to write WDL source file");

        let source_path = root_dir.path().join("source.wdl");
        fs::write(
            &source_path,
            r#"
version 1.1

import "other.wdl"

task t {
  command <<<>>>
}

workflow w {
  scatter (i in range(10)) {
    call t
  }

  scatter (j in range(25)) {
    call other.w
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
        assert_eq!(results.len(), 2, "expected only two results");

        // Keep track of how many progress events we saw for evaluation
        #[derive(Default)]
        struct State {
            tasks_created: AtomicUsize,
            tasks_started: AtomicUsize,
            tasks_completed: AtomicUsize,
        }

        // Use a progress callback that simply increments the appropriate
        // counter
        let state = Arc::<State>::default();
        let events_state = state.clone();
        let events = Events::default().with_crankshaft(100);
        let mut crankshaft_rx = events.subscribe_crankshaft().unwrap();
        let task = tokio::spawn(async move {
            loop {
                match crankshaft_rx.recv().await {
                    Ok(event) => match event {
                        Event::TaskCreated { name, tes_id, .. } => {
                            assert!(name.starts_with("t-"));
                            assert!(tes_id.is_none());
                            events_state.tasks_created.fetch_add(1, Ordering::SeqCst);
                        }
                        Event::TaskStarted { .. } => {
                            events_state.tasks_started.fetch_add(1, Ordering::SeqCst);
                        }
                        Event::TaskCompleted { exit_statuses, .. } => {
                            assert_eq!(exit_statuses.len(), 1);
                            assert_eq!(exit_statuses[0].code().expect("should have code"), 0);
                            events_state.tasks_completed.fetch_add(1, Ordering::SeqCst);
                        }
                        _ => panic!("unexpected task event"),
                    },
                    Err(RecvError::Closed) => break,
                    Err(e) => panic!("failed to receive event: {e}"),
                }
            }
        });

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            events,
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );

        // Evaluate the `w` workflow in `source.wdl` using the default local
        // backend
        let outputs = evaluator
            .evaluate_workflow(
                results
                    .iter()
                    .find(|r| r.document().uri().as_str().ends_with("source.wdl"))
                    .expect("should have result")
                    .document(),
                "w",
                WorkflowInputs::default(),
                root_dir.path(),
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow");

        drop(engine);
        drop(evaluator);
        task.await.expect("failed to await events task");

        assert_eq!(outputs.iter().count(), 0, "expected no outputs");

        // Ensure the counters are what is expected based on the WDL
        assert_eq!(state.tasks_created.load(Ordering::SeqCst), 10);
        assert_eq!(state.tasks_started.load(Ordering::SeqCst), 10);
        assert_eq!(state.tasks_completed.load(Ordering::SeqCst), 10);
    }

    #[tokio::test]
    async fn it_qualifies_nested_call_ids() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        fs::write(
            root_dir.path().join("other.wdl"),
            r#"
version 1.1

task t {
  command <<<>>>
}

workflow sub {
  call t
}
"#,
        )
        .expect("failed to write WDL source file");
        fs::write(
            root_dir.path().join("source.wdl"),
            r#"
version 1.1

import "other.wdl"

task t {
  command <<<>>>
}

workflow w {
  call t
  call other.sub
}
"#,
        )
        .expect("failed to write WDL source file");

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
        assert_eq!(results.len(), 2, "expected only two results");

        let events = Events::default().with_engine(100);
        let mut engine_rx = events.subscribe_engine().unwrap();
        let ids = tokio::spawn(async move {
            let mut ids = Vec::new();
            loop {
                match engine_rx.recv().await {
                    Ok(EngineEvent::TaskInitializing { id, name, .. }) => {
                        assert!(name.starts_with(&format!("{id}-")));
                        ids.push(id);
                    }
                    Ok(_) => continue,
                    Err(RecvError::Closed) => break,
                    Err(e) => panic!("failed to receive event: {e}"),
                }
            }
            ids
        });

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            events,
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );
        evaluator
            .evaluate_workflow(
                results
                    .iter()
                    .find(|r| r.document().uri().as_str().ends_with("source.wdl"))
                    .expect("should have result")
                    .document(),
                "w",
                WorkflowInputs::default(),
                root_dir.path(),
            )
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow");

        drop(evaluator);
        drop(engine);
        let mut ids = ids.await.expect("failed to await events task");
        ids.sort();
        assert_eq!(ids, ["other-sub--t", "t"]);
        assert!(root_dir.path().join("calls/t/attempts/0").is_dir());
        assert!(
            root_dir
                .path()
                .join("calls/sub/calls/t/attempts/0")
                .is_dir()
        );
    }

    #[tokio::test]
    async fn it_cancels_evaluation() {
        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let source_path = root_dir.path().join("source.wdl");
        fs::write(
            &source_path,
            r#"
version 1.1

task t {
  command <<<sleep 30; exit 1>>>
}

workflow w {
  scatter (i in range(10)) {
    call t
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
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            cancellation.clone(),
            ContainerImageOverrides::default(),
        );

        let mut evaluation = evaluator
            .evaluate_workflow(
                results
                    .iter()
                    .find(|r| r.document().uri().as_str().ends_with("source.wdl"))
                    .expect("should have result")
                    .document(),
                "w",
                WorkflowInputs::default(),
                root_dir.path(),
            )
            .boxed();

        let mut state = CancellationContextState::NotCanceled;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                   match (state, cancellation.cancel()) {
                        (CancellationContextState::NotCanceled, CancellationContextState::Waiting) => {
                            state = CancellationContextState::Waiting;
                        }
                        (CancellationContextState::Waiting, CancellationContextState::Canceling) => {
                            state = CancellationContextState::Canceling;
                        }
                        (CancellationContextState::Canceling, CancellationContextState::Canceling) => {}
                        (_, _) => panic!("unexpected state transition"),
                    }
                },
                res = &mut evaluation => {
                    match res {
                        Ok(_) => panic!("evaluation should not complete"),
                        Err(EvaluationError::Canceled) => break,
                        Err(e) => panic!("expected evaluation to be canceled: {e}", e = e.to_string()),
                    }
                }
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn it_resolves_workflow_symlink_parent_traversal() {
        use std::os::unix::fs::symlink;

        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let data_dir = root_dir.path().join("data");
        let nested_dir = data_dir.join("nested");
        fs::create_dir_all(&nested_dir).expect("failed to create nested directory");
        fs::write(root_dir.path().join("hello.txt"), "wrong").expect("failed to write wrong file");
        fs::write(root_dir.path().join("only_in_root.txt"), "root")
            .expect("failed to write root-only file");
        fs::write(data_dir.join("hello.txt"), "right").expect("failed to write right file");
        fs::write(data_dir.join("only_in_data.txt"), "data")
            .expect("failed to write data-only file");
        symlink(&nested_dir, root_dir.path().join("link")).expect("failed to create symlink");

        let document = analyze_wdl_1_4(
            &root_dir,
            r#"
version 1.4

task read_input {
  input {
    File f
  }

  command <<<
    cat '~{f}'
  >>>

  output {
    String content = read_string(stdout())
  }
}

workflow w {
  File f = "link/../hello.txt"

  call read_input as from_file {
    f = f
  }

  call read_input as from_string {
    f = "link/../hello.txt"
  }

  output {
    Boolean found = exists(f)
    Boolean found_data_only = exists("link/../only_in_data.txt")
    Boolean found_root_only = exists("link/../only_in_root.txt")
    String direct = read_string(f)
    Float byte_size = size(f)
    String task_from_file = from_file.content
    String task_from_string = from_string.content
  }
}
"#,
        )
        .await;

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );
        let outputs = evaluator
            .evaluate_workflow(&document, "w", WorkflowInputs::default(), root_dir.path())
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow");

        assert_eq!(outputs.get("found").and_then(Value::as_boolean), Some(true));
        assert_eq!(
            outputs.get("found_data_only").and_then(Value::as_boolean),
            Some(true)
        );
        assert_eq!(
            outputs.get("found_root_only").and_then(Value::as_boolean),
            Some(false)
        );
        assert_eq!(
            outputs
                .get("direct")
                .and_then(Value::as_string)
                .map(|s| s.as_str()),
            Some("right")
        );
        assert_eq!(
            outputs.get("byte_size").and_then(Value::as_float),
            Some(5.0)
        );
        assert_eq!(
            outputs
                .get("task_from_file")
                .and_then(Value::as_string)
                .map(|s| s.as_str()),
            Some("right")
        );
        assert_eq!(
            outputs
                .get("task_from_string")
                .and_then(Value::as_string)
                .map(|s| s.as_str()),
            Some("right")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn it_preserves_symlinked_ancestor_for_workflow_symlink_traversal() {
        use std::os::unix::fs::symlink;

        use url::Url;

        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let real_project = root_dir.path().join("real-project");
        let data_dir = real_project.join("data");
        let nested_dir = data_dir.join("nested");
        fs::create_dir_all(&nested_dir).expect("failed to create nested directory");
        fs::write(data_dir.join("hello.txt"), "right").expect("failed to write hello.txt");
        symlink("data/nested", real_project.join("link")).expect("failed to create relative link");
        symlink("real-project", root_dir.path().join("project"))
            .expect("failed to create project symlink");

        let project_dir = root_dir.path().join("project");
        let source_path = project_dir.join("source.wdl");
        fs::write(
            &source_path,
            r#"
version 1.4

workflow w {
  File via_link = "link/../hello.txt"
  File direct = "data/hello.txt"

  output {
    Boolean same_path = via_link == direct
    String via_link_path = via_link
    String direct_path = direct
  }
}
"#,
        )
        .expect("failed to write WDL source file");

        let analyzer = Analyzer::new(
            AnalysisConfig::default().with_diagnostics_config(DiagnosticsConfig::except_all()),
            |(), _, _, _| async {},
        );
        analyzer
            .add_document(Url::from_file_path(&source_path).expect("valid file URL"))
            .await
            .expect("failed to add document");
        let results = analyzer
            .analyze(())
            .await
            .expect("failed to analyze document");
        let document = results
            .iter()
            .find(|result| result.document().uri().path().ends_with("source.wdl"))
            .expect("expected `source.wdl` analysis result")
            .document();

        let engine = Engine::new(Config::local()).await.unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );
        let outputs = evaluator
            .evaluate_workflow(document, "w", WorkflowInputs::default(), root_dir.path())
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow");

        let expected = project_dir.join("data/hello.txt");
        let expected = expected.to_str().expect("valid UTF-8 path");
        assert_eq!(
            outputs.get("same_path").and_then(Value::as_boolean),
            Some(true)
        );
        assert_eq!(
            outputs
                .get("via_link_path")
                .and_then(Value::as_string)
                .map(|s| s.as_str()),
            Some(expected)
        );
        assert_eq!(
            outputs
                .get("direct_path")
                .and_then(Value::as_string)
                .map(|s| s.as_str()),
            Some(expected)
        );
    }

    #[tokio::test]
    async fn it_preserves_container_guest_paths_for_call_input_file_to_string_coercion() {
        use futures::future::BoxFuture;

        use crate::Object;
        use crate::PrimitiveValue;
        use crate::TaskInputs;
        use crate::backend::ExecuteTaskRequest;
        use crate::backend::TaskExecutionBackend;
        use crate::backend::TaskExecutionConstraints;
        use crate::backend::TaskExecutionResult;
        use crate::http::tests::NotImplementedHttpClient;

        struct EchoCommandContainerBackend;

        impl TaskExecutionBackend for EchoCommandContainerBackend {
            fn name(&self) -> &'static str {
                "echo-command-container"
            }

            fn guest_inputs_dir(&self) -> Option<&'static str> {
                Some("/mnt/task/inputs/")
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
                    let work_dir = request.work_dir();
                    let stdout = request.stdout_path();
                    let stderr = request.stderr_path();
                    fs::create_dir_all(&work_dir)?;
                    fs::write(&stdout, request.command.trim())?;
                    fs::write(&stderr, "")?;

                    Ok(Some(TaskExecutionResult {
                        execution_name_override: None,
                        image: None,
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

        let root_dir = TempDir::new().expect("failed to create temporary directory");
        let data_dir = root_dir.path().join("data");
        fs::create_dir_all(&data_dir).expect("failed to create data directory");
        fs::write(data_dir.join("hello.txt"), "hello").expect("failed to write input file");

        fs::write(
            root_dir.path().join("source.wdl"),
            r#"
version 1.1

task inspect {
  input {
    File file
    String path = file
  }

  command <<<
    file=~{file}
    path=~{path}
  >>>

  output {
    String rendered = read_string(stdout())
  }
}

workflow w {
  File f = "data/hello.txt"

  call inspect as explicit_file {
    input:
      file = f,
      path = f
  }

  call inspect as default_path {
    input:
      file = f
  }

  call inspect as string_file_arg {
    input:
      file = "data/hello.txt"
  }

  output {
    String explicit_rendered = explicit_file.rendered
    String default_rendered = default_path.rendered
    String string_arg_rendered = string_file_arg.rendered
  }
}
"#,
        )
        .expect("failed to write WDL source file");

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
        let document = results
            .iter()
            .find(|r| r.document().uri().as_str().ends_with("source.wdl"))
            .expect("should have result")
            .document();

        let engine = Engine::new_with_backend(
            Config::local(),
            NotImplementedHttpClient,
            Box::new(EchoCommandContainerBackend),
        )
        .await
        .unwrap();
        let evaluator = engine.create_v1_evaluator(
            Events::default(),
            CancellationContext::default(),
            ContainerImageOverrides::default(),
        );
        let outputs = evaluator
            .evaluate_workflow(document, "w", WorkflowInputs::default(), root_dir.path())
            .await
            .map_err(|e| e.to_string())
            .expect("failed to evaluate workflow");

        let host_root = root_dir.path().to_string_lossy();
        for key in [
            "explicit_rendered",
            "default_rendered",
            "string_arg_rendered",
        ] {
            let rendered = outputs
                .get(key)
                .and_then(Value::as_string)
                .map(|s| s.as_str())
                .unwrap_or_else(|| panic!("missing output `{key}`"));
            let lines: Vec<&str> = rendered.lines().collect();
            assert_eq!(
                lines.len(),
                2,
                "unexpected rendered output for `{key}`: {rendered}"
            );
            let file_path = lines[0]
                .strip_prefix("file=")
                .unwrap_or_else(|| panic!("missing `file=` prefix for `{key}`: {rendered}"));
            let string_path = lines[1]
                .strip_prefix("path=")
                .unwrap_or_else(|| panic!("missing `path=` prefix for `{key}`: {rendered}"));

            assert!(
                file_path.starts_with("/mnt/task/inputs/"),
                "expected guest path for `{key}` `file`, got `{file_path}`"
            );
            assert!(
                file_path.ends_with("/hello.txt"),
                "expected hello.txt guest path for `{key}`, got `{file_path}`"
            );
            assert_eq!(
                string_path, file_path,
                "expected `String path` to receive guest path for `{key}`, got `{string_path}`"
            );
            assert!(
                !string_path.contains(host_root.as_ref()),
                "`String path` leaked host root for `{key}`: `{string_path}`"
            );
        }
    }
}
