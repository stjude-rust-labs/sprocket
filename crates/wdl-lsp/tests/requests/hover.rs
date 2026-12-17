//! Integration tests for the `textDocument/completion` request.

use core::panic;

use async_lsp::lsp_types::Hover;
use async_lsp::lsp_types::HoverContents;
use async_lsp::lsp_types::HoverParams;
use async_lsp::lsp_types::MarkupContent;
use async_lsp::lsp_types::Position;
use async_lsp::lsp_types::TextDocumentIdentifier;
use async_lsp::lsp_types::TextDocumentPositionParams;
use async_lsp::lsp_types::request::HoverRequest;

use crate::common::TestContext;
use crate::common::TestContextBuilder;

async fn hover_request(
    ctx: &mut TestContext,
    path: &str,
    position: Position,
) -> async_lsp::Result<Option<Hover>> {
    ctx.request::<HoverRequest>(HoverParams {
        text_document_position_params: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri(path),
            },
            position,
        },
        work_done_progress_params: Default::default(),
    })
    .await
}

fn assert_hover_content(hover: &Option<Hover>, expected: &str) {
    let Some(hover) = hover else {
        panic!("expected a hover response, but got none.");
    };

    let HoverContents::Markup(MarkupContent { value, .. }) = &hover.contents else {
        panic!("expected markup content in hover response.");
    };

    assert!(
        value.contains(expected),
        "hover content did not contain expected string.\nExpected to find: `{expected}`\nActual: \
         `{value}`"
    );
}

fn assert_no_hover(hover: &Option<Hover>) {
    assert!(
        hover.is_none(),
        "expected no hover response, but got `{hover:?}`"
    );
}

async fn setup() -> TestContext {
    let mut ctx = TestContextBuilder::new("hover").build();
    ctx.initialize().await;
    ctx
}

#[tokio::test]
async fn should_hover_local_variable() {
    let mut ctx = setup().await;
    let response = hover_request(&mut ctx, "source.wdl", Position::new(6, 15))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "```wdl\n(variable) name: String\n```");
}

#[tokio::test]
async fn should_hover_struct_definition() {
    let mut ctx = setup().await;
    // Position of `Person` in `struct Person`
    let response = hover_request(&mut ctx, "lib.wdl", Position::new(19, 7))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "struct Person {");
    assert_hover_content(&response, "**Members**\n- **name**: `String`");
}

#[tokio::test]
async fn should_hover_struct_object() {
    let mut ctx = setup().await;
    // Position of `Person` in `Person p`
    let response = hover_request(&mut ctx, "source.wdl", Position::new(9, 4))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "struct Person");
}

#[tokio::test]
async fn should_hover_task_definition() {
    let mut ctx = setup().await;
    // Position of `greet` in `task greet`
    let response = hover_request(&mut ctx, "lib.wdl", Position::new(5, 7))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "task greet");
    // Inputs
    assert_hover_content(&response, "**name**: `String`");
    // Outputs
    assert_hover_content(&response, "**out**: `String`");
}

#[tokio::test]
async fn should_hover_task_call() {
    let mut ctx = setup().await;
    // Position of `greet` in `call greet`
    let response = hover_request(&mut ctx, "source.wdl", Position::new(14, 9))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "task greet");
}

#[tokio::test]
async fn should_hover_imported_task_call() {
    let mut ctx = setup().await;
    // Position of `greet` in `call lib.greet`
    let response = hover_request(&mut ctx, "source.wdl", Position::new(16, 13))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "```wdl\ntask greet\n```");
    assert_hover_content(&response, "**Outputs**\n- **out**: `String`");
}

#[tokio::test]
async fn should_hover_import_namespace() {
    let mut ctx = setup().await;
    // Position of `lib` in `import "lib.wdl" as lib`
    let response = hover_request(&mut ctx, "source.wdl", Position::new(2, 20))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "(import) lib");
    assert_hover_content(&response, "Imports from `");
    let imported_doc_path = ctx.doc_uri("lib.wdl");
    assert_hover_content(&response, imported_doc_path.as_ref());
    assert_hover_content(&response, "Utilities to greet a person");

    // Position of `lib` in `call lib.greet`
    let response = hover_request(&mut ctx, "source.wdl", Position::new(16, 9))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "(import) lib");
    assert_hover_content(&response, "Imports from `");
    let imported_doc_path = ctx.doc_uri("lib.wdl");
    assert_hover_content(&response, imported_doc_path.as_ref());
    assert_hover_content(&response, "Utilities to greet a person");
}

#[tokio::test]
async fn should_hover_import_source() {
    let mut ctx = setup().await;
    // Position of `lib.wdl` in `import "lib.wdl" as lib`
    let response = hover_request(&mut ctx, "source.wdl", Position::new(2, 8))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "(import) lib");
    assert_hover_content(&response, "Imports from `");
    let imported_doc_path = ctx.doc_uri("lib.wdl");
    assert_hover_content(&response, imported_doc_path.as_ref());
    assert_hover_content(&response, "Utilities to greet a person");
}

#[tokio::test]
async fn should_hover_stdlib_function() {
    let mut ctx = setup().await;
    // Position of `read_string`
    let response = hover_request(&mut ctx, "source.wdl", Position::new(20, 24))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "read_string(file: File) -> String");
    assert_hover_content(&response, "Reads an entire file as a `String`");
}

#[tokio::test]
async fn should_hover_version_filtering() {
    let mut ctx = setup().await;
    let wdl = "version_filtering.wdl";
    // Position of `basename`
    let response = hover_request(&mut ctx, wdl, Position::new(9, 19))
        .await
        .expect("request should succeed");
    assert_hover_content(
        &response,
        "basename(path: File, <suffix: String>) -> String",
    );
    assert_hover_content(
        &response,
        "basename(path: String, <suffix: String>) -> String",
    );
    assert_hover_content(
        &response,
        "basename(path: Directory, <suffix: String>) -> String",
    );
    assert_hover_content(
        &response,
        "Returns the \"basename\" of a path, file, or directory",
    );
    assert_hover_content(&response, "version 1.2");
    // Position of `split`
    let response = hover_request(&mut ctx, wdl, Position::new(12, 23))
        .await
        .expect("request should succeed");
    assert_hover_content(
        &response,
        "split(input: String, delimiter: String) -> Array[String]",
    );
    // Position of `contains_key`
    let response = hover_request(&mut ctx, wdl, Position::new(16, 22))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "contains_key(map: Map[K, V], key: K)");
}

#[tokio::test]
async fn should_hover_version_filtering_v1_0() {
    let mut ctx = setup().await;
    let wdl = "version_filtering_v1_0.wdl";
    // Position of `basename`
    let response = hover_request(&mut ctx, wdl, Position::new(9, 19))
        .await
        .expect("request should succeed");
    assert_hover_content(
        &response,
        "basename(path: File, <suffix: String>) -> String",
    );
    assert_hover_not_content(
        &response,
        "basename(path: String, <suffix: String>) -> String",
    );
    assert_hover_not_content(
        &response,
        "basename(path: Directory, <suffix: String>) -> String",
    );
    assert_hover_content(&response, "basename of a file path passed to it");
    assert_hover_not_content(&response, "file or directory");
    // Position of `split`
    let response = hover_request(&mut ctx, wdl, Position::new(12, 23))
        .await
        .expect("request should succeed");
    assert_no_hover(&response);
    // Position of `contains_key`
    let response = hover_request(&mut ctx, wdl, Position::new(16, 22))
        .await
        .expect("request should succeed");
    assert_no_hover(&response);
}

#[tokio::test]
async fn should_hover_struct_member_access() {
    let mut ctx = setup().await;
    // Position of `name` in `p.name`
    let response = hover_request(&mut ctx, "source.wdl", Position::new(11, 24))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "(property) name: String");
}

#[tokio::test]
async fn should_hover_call_output_access() {
    let mut ctx = setup().await;
    // Position of `out` in `t.out`
    let response = hover_request(&mut ctx, "source.wdl", Position::new(20, 38))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "(property) out: String");
}

#[tokio::test]
async fn should_hover_workflow_definition() {
    let mut ctx = setup().await;
    // Position of `out` in `t.out`
    let response = hover_request(&mut ctx, "source.wdl", Position::new(4, 9))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "workflow main");
    // Inputs
    assert_hover_content(&response, "**name**: `String` = *`\"world\"`*");
    // Outputs
    assert_hover_content(&response, "**result**: `String`");
}

#[tokio::test]
async fn should_hover_local_variable_docs() {
    let mut ctx = setup().await;
    let response = hover_request(&mut ctx, "meta.wdl", Position::new(23, 16))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "(variable) message: String");
    assert_hover_content(&response, "Text to be printed");
}

#[tokio::test]
async fn should_hover_object_param_meta_uses_description_key() {
    // Hover over `name` in `~{name}` inside the `object_meta` task
    // command. Its `parameter_meta` entry is an object literal with a
    // `description` key plus an unrelated `something_else: true`. The
    // hover doc should be the *description string only*.
    let mut ctx = setup().await;
    let response = hover_request(&mut ctx, "meta.wdl", Position::new(55, 16))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "The name of the person to greet");
    assert_hover_not_content(&response, "something_else");
    assert_hover_not_content(&response, "{ description");
}

#[tokio::test]
async fn should_hover_object_param_meta_concats_description_and_help() {
    // Hover over `message` in `~{message}`. The parameter_meta object
    // has both `description` and `help`; both should appear in the
    // rendered hover, separated by a blank line, mirroring the
    // wdl-doc `full_description` behavior.
    let mut ctx = setup().await;
    let response = hover_request(&mut ctx, "meta.wdl", Position::new(55, 24))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "Text to be printed");
    assert_hover_content(&response, "Use double quotes for multi-word values.");
}

#[tokio::test]
async fn should_hover_object_param_meta_falls_back_to_help_only() {
    // Hover over `only_help` in `~{only_help}`. The parameter_meta
    // object has *only* a `help` key, no `description`.
    let mut ctx = setup().await;
    let response = hover_request(&mut ctx, "meta.wdl", Position::new(55, 35))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "Only the help string is provided here.");
    assert_hover_not_content(&response, "{ help");
}

#[tokio::test]
async fn should_hover_local_struct_member_access_docs() {
    let mut ctx = setup().await;
    let response = hover_request(&mut ctx, "meta.wdl", Position::new(20, 22))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "(property) name: String");
    assert_hover_content(&response, "Name of the person");
}

#[tokio::test]
async fn should_hover_local_struct_literal_docs() {
    let mut ctx = setup().await;
    let response = hover_request(&mut ctx, "meta.wdl", Position::new(29, 8))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "(property) name: String");
    assert_hover_content(&response, "Name of the person");
}

#[tokio::test]
async fn should_hover_enum_definition() {
    let mut ctx = setup().await;
    // Position of `Status` in `enum Status`
    let response = hover_request(&mut ctx, "enum.wdl", Position::new(2, 7))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "enum Status");
}

#[tokio::test]
async fn should_hover_enum_type() {
    let mut ctx = setup().await;
    // Position of `Status` in `Status s`
    let response = hover_request(&mut ctx, "enum.wdl", Position::new(9, 4))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "enum Status");
}

#[tokio::test]
async fn should_hover_enum_choice() {
    let mut ctx = setup().await;
    // Position of `Active` in `Status.Active`
    let response = hover_request(&mut ctx, "enum.wdl", Position::new(9, 22))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "Status.Active");
}

#[tokio::test]
async fn should_hover_task_doc_comment_only() {
    let mut ctx = setup().await;
    // Position of `doc_only` in `task doc_only`
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(6, 7))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "task doc_only");
    assert_hover_content(
        &response,
        "Greets someone by name.\nUsed for hover doc tests.",
    );
}

#[tokio::test]
async fn should_hover_task_doc_comment_over_meta() {
    let mut ctx = setup().await;
    // Position of `doc_and_meta` in `task doc_and_meta`
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(22, 7))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "task doc_and_meta");
    assert_hover_content(&response, "This doc comment should win over meta.");
}

fn assert_hover_not_content(hover: &Option<Hover>, unexpected: &str) {
    let hover = hover
        .as_ref()
        .expect("expected a hover response, but got None");

    let HoverContents::Markup(MarkupContent { value, .. }) = &hover.contents else {
        panic!("unexpected hover contents type");
    };

    assert!(
        !value.contains(unexpected),
        "hover content should NOT contain: `{unexpected}`\nActual: `{value}`"
    );
}

#[tokio::test]
async fn should_hover_task_doc_comment_not_meta() {
    let mut ctx = setup().await;
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(22, 7))
        .await
        .expect("request should succeed");
    assert_hover_not_content(&response, "This meta description should NOT appear");
}

#[tokio::test]
async fn should_hover_task_meta_fallback() {
    let mut ctx = setup().await;
    // Position of `meta_only` in `task meta_only`
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(40, 7))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "task meta_only");
    assert_hover_content(&response, "A simple greeting task");
}

#[tokio::test]
async fn should_hover_input_doc_comment() {
    let mut ctx = setup().await;
    // Position of `name` in `String name` inside doc_only task input
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(9, 15))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "(variable) name: String");
    assert_hover_content(&response, "The person's name to greet");
}
#[tokio::test]
async fn should_hover_workflow_doc_comment() {
    let mut ctx = setup().await;
    // Position of `doc_workflow` in `workflow doc_workflow`
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(60, 9))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "workflow doc_workflow");
    assert_hover_content(
        &response,
        "A workflow that orchestrates greetings.\nUseful for testing workflow doc comments.",
    );
}

#[tokio::test]
async fn should_hover_struct_doc_comment() {
    let mut ctx = setup().await;
    // Position of `DocPerson` in `struct DocPerson`
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(75, 7))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "struct DocPerson");
    assert_hover_content(
        &response,
        "A person with a name and age.\nUsed to test struct doc comments.",
    );
}

#[tokio::test]
async fn should_hover_enum_doc_comment() {
    let mut ctx = setup().await;
    // Position of `DocStatus` in `enum DocStatus`
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(83, 5))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "enum DocStatus");
    assert_hover_content(&response, "A status indicator enum.");
}

#[tokio::test]
async fn should_hover_blank_line_doc_merges_paragraphs() {
    let mut ctx = setup().await;
    // Position of `blank_line_doc` in `task blank_line_doc`
    // Doc comments separated by a blank `##` line are all collected.
    // This documents the current behavior: blank separator lines are included.
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(91, 5))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "task blank_line_doc");
    assert_hover_content(&response, "First paragraph of doc.");
    assert_hover_content(&response, "Second paragraph after blank line.");
}

#[tokio::test]
async fn should_render_docs_on_comment_hover() {
    let mut ctx = setup().await;
    // Hovering over doc comments should produce the same content as hovering
    // over the item name.
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(5, 4))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "task doc_only");
    assert_hover_content(&response, "Greets someone by name.");
    assert_hover_content(&response, "Used for hover doc tests.");
}

#[tokio::test]
async fn should_render_preamble_on_hover() {
    let mut ctx = setup().await;
    // Hovering over preamble should render like hovering over an item
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(0, 4))
        .await
        .expect("request should succeed");
    assert_hover_content(&response, "This is a preamble comment");
}

#[tokio::test]
async fn should_not_render_standalone_docs_on_hover() {
    let mut ctx = setup().await;
    // Only ever render doc comments when they're attached to a node
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(95, 4))
        .await
        .expect("request should succeed");
    assert!(response.is_none());
}

#[tokio::test]
async fn should_not_render_line_comments_on_hover() {
    let mut ctx = setup().await;
    let response = hover_request(&mut ctx, "doc_comments.wdl", Position::new(97, 4))
        .await
        .expect("request should succeed");
    assert!(response.is_none());
}

#[tokio::test]
async fn should_hover_select_imported_task() {
    let mut ctx = TestContextBuilder::new("hover_selected").build();
    ctx.initialize().await;

    // Position of `add` in `call add` in source.wdl
    let response = hover_request(&mut ctx, "source.wdl", Position::new(5, 9))
        .await
        .expect("request should succeed");

    assert_hover_content(&response, "task add");
}

#[tokio::test]
async fn should_render_string_param_meta_as_prose_on_runnable() {
    let mut ctx = setup().await;

    // Position of `example` in `task example`
    let response = hover_request(&mut ctx, "meta.wdl", Position::new(10, 5))
        .await
        .expect("request should succeed");

    assert_hover_content(&response, "- **message**: `String`\nText to be printed");
    assert_hover_not_content(&response, "- `Text to be printed`");
}

#[tokio::test]
async fn should_render_object_param_meta_as_prose_on_runnable() {
    let mut ctx = setup().await;

    // Position of `object_meta` in `task object_meta`
    let response = hover_request(&mut ctx, "meta.wdl", Position::new(33, 5))
        .await
        .expect("request should succeed");

    assert_hover_content(
        &response,
        "- **name**: `String`\nThe name of the person to greet",
    );
    assert_hover_content(&response, "- **message**: `String`\nText to be printed");

    // `help` is the longer text, shown only when its target is hovered
    // directly, so it is left out of the input list.
    assert_hover_not_content(&response, "Use double quotes for multi-word values.");
    assert_hover_not_content(&response, "- **description**");

    // Without a `description`, the object keeps its nested list form.
    assert_hover_content(&response, "- **help**");
}

#[tokio::test]
async fn should_keep_structured_param_meta_as_list_on_runnable() {
    let mut ctx = setup().await;

    // Position of `structured_meta` in `task structured_meta`
    let response = hover_request(&mut ctx, "meta.wdl", Position::new(59, 5))
        .await
        .expect("request should succeed");

    // Neither `description` nor `help` is present, so the object keeps its
    // nested list form.
    assert_hover_content(&response, "- **x**");
}

#[tokio::test]
async fn should_render_string_param_meta_as_prose_on_struct_member() {
    let mut ctx = setup().await;

    // Position of `Person` in `struct Person`
    let response = hover_request(&mut ctx, "meta.wdl", Position::new(2, 7))
        .await
        .expect("request should succeed");

    assert_hover_content(&response, "- **name**: `String`\nName of the person");
    assert_hover_not_content(&response, "- `Name of the person`");
}

#[tokio::test]
async fn should_hover_call_alias() {
    let mut ctx = setup().await;

    // Position of `t` in `call lib.greet as t` in source.wdl
    let response = hover_request(&mut ctx, "source.wdl", Position::new(16, 22))
        .await
        .expect("request should succeed");

    assert_hover_content(&response, "(call) t: call to task `lib.greet`");
    assert_hover_content(&response, "The docs for `greet`");
}
