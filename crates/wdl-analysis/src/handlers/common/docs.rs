//! Utilities for generating documentation for LSP handlers.
//!
//! NOTE: This is **NOT** a public API.

use std::fmt::Write;

use lsp_types::Documentation;
use lsp_types::MarkupContent;
use rowan::TextSize;
use wdl_ast::AstNode;
use wdl_ast::AstToken;
use wdl_ast::Comment;
use wdl_ast::DOC_COMMENT_PREFIX;
use wdl_ast::Documented;
use wdl_ast::v1::Decl;
use wdl_ast::v1::EnumDefinition;
use wdl_ast::v1::InputSection;
use wdl_ast::v1::MetadataObject;
use wdl_ast::v1::MetadataSection;
use wdl_ast::v1::MetadataValue;
use wdl_ast::v1::OutputSection;
use wdl_ast::v1::ParameterMetadataSection;
use wdl_ast::v1::StructDefinition;
use wdl_ast::v1::TaskDefinition;
use wdl_ast::v1::WorkflowDefinition;
use wdl_ast::v1::format_meta_value;
use wdl_ast::v1::get_param_meta;
use wdl_grammar::SyntaxNode;
use crate::document::Callable;
use crate::document::EnumRef;
use crate::document::Namespace;
use crate::document::StructRef;
use crate::document::TaskRef;
use crate::document::WorkflowRef;

/// Makes a LSP documentation from a definition text.
pub fn make_md_docs(definition: String) -> Option<Documentation> {
    Some(Documentation::MarkupContent(MarkupContent {
        kind: lsp_types::MarkupKind::Markdown,
        value: definition,
    }))
}

/// Strips [`DOC_COMMENT_PREFIX`] from each comment, then strips the minimum
/// common leading whitespace from all non-empty lines (matching what `wdl-doc`
/// does). Returns the normalized lines; empty lines represent paragraph breaks.
fn normalize_doc_comments(comments: &[Comment]) -> Vec<String> {
    // Strip the `##` prefix; skip any comment that doesn't start with it.
    let raw: Vec<&str> = comments
        .iter()
        .filter_map(|c| c.inner().text().strip_prefix(DOC_COMMENT_PREFIX))
        .collect();

    // Minimum indentation among non-blank lines (usually 1 for the space after
    // `##`).
    let min_indent = raw
        .iter()
        .filter(|line| line.chars().any(|c| !c.is_whitespace()))
        .map(|line| line.chars().take_while(|c| *c == ' ' || *c == '\t').count())
        .min()
        .unwrap_or(0);

    raw.into_iter()
        .map(|line| {
            if line.chars().all(char::is_whitespace) {
                String::new()
            } else {
                line[min_indent..].to_string()
            }
        })
        .collect()
}

/// Converts a list of doc comments to a Markdown string.
///
/// Strips [`DOC_COMMENT_PREFIX`] and normalizes indentation. Returns `None` if
/// the list is empty. All paragraphs are included.
pub(crate) fn comments_to_string(comments: Vec<Comment>) -> Option<String> {
    if comments.is_empty() {
        return None;
    }
    let lines = normalize_doc_comments(&comments);
    Some(lines.join("\n")).filter(|s| !s.trim().is_empty())
}

/// Returns the first paragraph of doc comments as a Markdown string.
///
/// A paragraph ends at the first empty line (bare `##` with no text). Returns
/// `None` if the list is empty.
fn first_paragraph_doc(comments: Vec<Comment>) -> Option<String> {
    if comments.is_empty() {
        return None;
    }
    let lines = normalize_doc_comments(&comments);
    let para: Vec<&str> = lines
        .iter()
        .map(String::as_str)
        .take_while(|line| !line.is_empty())
        .collect();
    if para.is_empty() {
        None
    } else {
        Some(para.join("\n"))
    }
}

/// Returns the literal string value of `key` in a metadata object.
///
/// Returns `None` if the key is absent, or if its value is not a literal
/// string (an interpolated string included, since it has no literal text).
pub(crate) fn object_string_value(obj: &MetadataObject, key: &str) -> Option<String> {
    obj.items()
        .filter(|item| item.name().text() == key)
        .find_map(|item| match item.value() {
            MetadataValue::String(s) => s.text().map(|t| t.text().to_string()),
            _ => None,
        })
}

/// Renders a `parameter_meta` value as documentation text.
///
/// A plain string is rendered as prose so that it reads identically to an
/// equivalent doc comment, as is an object's `description`, which is the short
/// summary of the parameter. Any other structured value keeps its nested list
/// form, where the indentation and bullets carry meaning.
///
/// An object's `help` is deliberately left out: it is the longer text, shown
/// only when its target is hovered directly.
///
/// Returns `None` for an interpolated string, which has no literal text to
/// render.
fn render_param_meta_doc(value: &MetadataValue) -> Option<String> {
    match value {
        MetadataValue::String(s) => s.text().map(|t| t.text().to_string()),
        MetadataValue::Object(obj) => {
            object_string_value(obj, "description").or_else(|| format_meta_value_string(value))
        }
        _ => format_meta_value_string(value),
    }
}

/// Renders a `parameter_meta` value as an indented nested list.
fn format_meta_value_string(value: &MetadataValue) -> Option<String> {
    let mut buf = String::new();
    format_meta_value(&mut buf, value, 2).ok()?;
    Some(buf)
}

/// Writes declarations under `header`, preferring doc comments over
/// `param_meta` for each entry's description.
///
/// When `show_default` is `true`, bound declarations include their default
/// value expression (used for inputs; outputs omit it).
fn write_documented_decls(
    f: &mut impl Write,
    header: &str,
    decls: impl Iterator<Item = Decl>,
    param_meta: Option<&ParameterMetadataSection>,
    show_default: bool,
) -> std::fmt::Result {
    let decls: Vec<Decl> = decls.collect();
    if decls.is_empty() {
        return Ok(());
    }
    writeln!(f, "\n{header}")?;
    for decl in decls {
        let name_text = decl.name().text().to_string();
        let ty_text = decl.ty().inner().text().to_string();
        let doc = match &decl {
            Decl::Unbound(u) => first_paragraph_doc(u.doc_comments().unwrap_or_default()),
            Decl::Bound(b) => first_paragraph_doc(b.doc_comments().unwrap_or_default()),
        };
        write!(f, "- **{}**: `{}`", name_text, ty_text)?;
        if show_default && let Some(val) = decl.expr().map(|e| e.text().to_string()) {
            write!(f, " = *`{}`*", val.trim_start_matches(" = "))?;
        }
        let doc = doc.or_else(|| {
            get_param_meta(&name_text, param_meta)
                .as_ref()
                .and_then(render_param_meta_doc)
        });
        if let Some(doc_str) = doc {
            writeln!(f, "\n{doc_str}")?;
        } else {
            writeln!(f)?;
        }
    }
    Ok(())
}

/// Formats the input section with doc comments preferred over parameter
/// metadata for each declaration's description.
fn write_documented_inputs(
    f: &mut impl Write,
    input: Option<&InputSection>,
    param_meta: Option<&ParameterMetadataSection>,
) -> std::fmt::Result {
    let Some(input) = input else {
        return Ok(());
    };
    write_documented_decls(f, "**Inputs**", input.declarations(), param_meta, true)
}

/// Formats the output section with doc comments preferred over parameter
/// metadata for each declaration's description.
fn write_documented_outputs(
    f: &mut impl Write,
    output: Option<&OutputSection>,
    param_meta: Option<&ParameterMetadataSection>,
) -> std::fmt::Result {
    let Some(output) = output else {
        return Ok(());
    };
    write_documented_decls(
        f,
        "**Outputs**",
        output.declarations().map(Decl::Bound),
        param_meta,
        false,
    )
}

/// Shared rendering logic for task and workflow definitions.
///
/// Renders the code fence header, optional description paragraph, and input /
/// output sections.
fn render_runnable_doc(
    keyword: &str,
    name: &str,
    doc: Option<String>,
    input: Option<&InputSection>,
    output: Option<&OutputSection>,
    param_meta: Option<&ParameterMetadataSection>,
) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "```wdl\n{keyword} {name}\n```\n---");
    if let Some(desc) = doc {
        let _ = writeln!(s, "{desc}\n");
    }
    let _ = write_documented_inputs(&mut s, input, param_meta);
    let _ = write_documented_outputs(&mut s, output, param_meta);
    s
}

/// Reads the `description` key from a metadata section as a plain string.
fn read_meta_description(meta: Option<MetadataSection>) -> Option<String> {
    let meta = meta?;
    let desc = meta.items().find(|i| i.name().text() == "description")?;
    if let MetadataValue::String(s) = desc.value() {
        s.text().map(|t| t.text().to_string())
    } else {
        None
    }
}

/// Renders markdown documentation for a task definition.
///
/// Doc comments are preferred over `meta.description` for the description
/// paragraph. Inputs and outputs prefer doc comments over `parameter_meta`.
fn render_task_doc(n: &TaskDefinition) -> String {
    let doc = comments_to_string(n.doc_comments().unwrap_or_default())
        .or_else(|| read_meta_description(n.metadata()));
    render_runnable_doc(
        "task",
        n.name().text(),
        doc,
        n.input().as_ref(),
        n.output().as_ref(),
        n.parameter_metadata().as_ref(),
    )
}

/// Renders markdown documentation for a workflow definition.
///
/// Doc comments are preferred over `meta.description` for the description
/// paragraph. Inputs and outputs prefer doc comments over `parameter_meta`.
fn render_workflow_doc(n: &WorkflowDefinition) -> String {
    let doc = comments_to_string(n.doc_comments().unwrap_or_default())
        .or_else(|| read_meta_description(n.metadata()));
    render_runnable_doc(
        "workflow",
        n.name().text(),
        doc,
        n.input().as_ref(),
        n.output().as_ref(),
        n.parameter_metadata().as_ref(),
    )
}

/// Renders markdown documentation for a struct definition.
///
/// Doc comments are preferred over `meta.description` for the description
/// paragraph. Members prefer doc comments (first paragraph) over
/// `parameter_meta`.
fn render_struct_doc(n: &StructDefinition) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "```wdl");
    let _ = writeln!(s, "{n}");
    let _ = writeln!(s, "```\n---");

    let description = comments_to_string(n.doc_comments().unwrap_or_default())
        .or_else(|| read_meta_description(n.metadata().next()));
    if let Some(desc) = description {
        let _ = writeln!(s, "{desc}\n");
    }

    let members: Vec<_> = n.members().collect();
    if !members.is_empty() {
        let _ = writeln!(s, "\n**Members**");
        for member in members {
            let name = member.name();
            let _ = write!(s, "- **{}**: `{}`", name.text(), member.ty().inner().text());
            let doc =
                first_paragraph_doc(member.doc_comments().unwrap_or_default()).or_else(|| {
                    get_param_meta(name.text(), n.parameter_metadata().next().as_ref())
                        .as_ref()
                        .and_then(render_param_meta_doc)
                });
            if let Some(d) = doc {
                let _ = writeln!(s, "\n{d}");
            } else {
                let _ = writeln!(s);
            }
        }
    }

    s
}

/// Renders markdown documentation for an enum definition.
///
/// Doc comments are used for the description paragraph if present.
fn render_enum_doc(n: &EnumDefinition, computed_type: Option<&str>) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "```wdl");
    let _ = write!(s, "{}", n.display(computed_type));
    let _ = write!(s, "```");
    if let Some(desc) = comments_to_string(n.doc_comments().unwrap_or_default()) {
        let _ = write!(s, "\n\n---\n{desc}\n");
    }
    s
}

/// Provides documentation for a local or scope-merged workflow.
pub fn provide_callable_documentation(
    callable: Callable<'_>,
    root: &wdl_ast::Document,
) -> Option<String> {
    match callable {
        Callable::Task(task) => provide_task_documentation(&task, root),
        Callable::Workflow(wf) => provide_workflow_documentation(&wf, root),
    }
}

/// Get the description of a [`Callable`].
pub fn provide_callable_description(
    callable: Callable<'_>,
    root: &wdl_ast::Document,
) -> Option<String> {
    match callable {
        Callable::Task(task) => find_task_definition(&task, root)
            .and_then(|task| item_description(&task, task.metadata())),
        Callable::Workflow(wf) => {
            find_workflow_definition(&wf, root).and_then(|wf| item_description(&wf, wf.metadata()))
        }
    }
}

/// Get the item's description, from either the doc comments or `meta` section.
pub fn item_description(
    item: &impl Documented<SyntaxNode>,
    meta: Option<MetadataSection>,
) -> Option<String> {
    first_paragraph_doc(item.doc_comments().unwrap_or_default()).or_else(|| {
        let description = meta?.items().find(|i| i.name().text() == "description")?;

        let MetadataValue::String(s) = description.value() else {
            return None;
        };

        s.text().map(|s| s.text().to_string())
    })
}

fn find_task_definition(task: &TaskRef<'_>, root: &wdl_ast::Document) -> Option<TaskDefinition> {
    let (root, name_span) = match task {
        TaskRef::Local(t) => (root.inner().clone(), t.name_span()),
        TaskRef::Imported(t) => {
            let root = t.document().root();
            let ast = root.ast();
            let mut tasks = ast.as_v1()?.tasks();
            let target = tasks.find(|task| task.name().text() == t.name())?;
            (root.inner().clone(), target.name().span())
        }
    };

    match TextSize::try_from(name_span.start()) {
        Ok(offset) => root
            .token_at_offset(offset)
            .left_biased()
            .and_then(|t| t.parent_ancestors().find_map(TaskDefinition::cast)),
        Err(_) => None,
    }
}

/// Provides documentation for tasks which includes `inputs`, `outputs`,
/// `metadata`, `runtime`
pub fn provide_task_documentation(task: &TaskRef<'_>, root: &wdl_ast::Document) -> Option<String> {
    find_task_definition(task, root)
        .as_ref()
        .map(render_task_doc)
}

fn find_workflow_definition(
    workflow: &WorkflowRef<'_>,
    root: &wdl_ast::Document,
) -> Option<WorkflowDefinition> {
    let (root, name_span) = match workflow {
        WorkflowRef::Local(wf) => (root.inner().clone(), wf.name_span()),
        WorkflowRef::Imported(wf) => {
            let root = wf.document().root();
            let ast = root.ast();
            let mut workflows = ast.as_v1()?.tasks();
            let target = workflows.find(|workflow| workflow.name().text() == wf.name())?;
            (root.inner().clone(), target.name().span())
        }
    };

    match TextSize::try_from(name_span.start()) {
        Ok(offset) => root
            .token_at_offset(offset)
            .left_biased()
            .and_then(|wf| wf.parent_ancestors().find_map(WorkflowDefinition::cast)),
        Err(_) => None,
    }
}

/// Provides documentation for workflows which includes `inputs`, `outputs`,
/// `metadata`
pub fn provide_workflow_documentation(
    workflow: &WorkflowRef<'_>,
    root: &wdl_ast::Document,
) -> Option<String> {
    find_workflow_definition(workflow, root)
        .as_ref()
        .map(render_workflow_doc)
}

/// Provides documentation for namespaces.
pub fn provide_namespace_documentation(namespace: &Namespace) -> Option<String> {
    let import_doc = namespace.document();

    let mut s = format!(
        "```wdl\n(import) {}\n```\nImports from `{}`",
        namespace.name(),
        namespace.source()
    );

    if let Some(desc) = comments_to_string(import_doc.root().doc_comments().unwrap_or_default()) {
        let _ = write!(&mut s, "\n\n---\n{desc}\n");
    }

    Some(s)
}

/// Provides documentation for structs.
pub fn provide_struct_documentation(
    struct_info: &StructRef<'_>,
    root: &wdl_ast::Document,
) -> Option<String> {
    let ast = root.ast();
    let target = ast
        .as_v1()?
        .structs()
        .find(|s| s.name().text() == struct_info.name())?;
    Some(render_struct_doc(&target))
}

/// Provides documentation for enums.
pub fn provide_enum_documentation(
    enum_info: &EnumRef<'_>,
    root: &wdl_ast::Document,
) -> Option<String> {
    let ast = root.ast();
    let target = ast
        .as_v1()?
        .enums()
        .find(|e| e.name().text() == enum_info.name())?;
    let computed_type = enum_info
        .ty()
        .and_then(|ty| ty.as_enum())
        .map(|enum_ty| enum_ty.inner_value_type().to_string());
    Some(render_enum_doc(&target, computed_type.as_deref()))
}
