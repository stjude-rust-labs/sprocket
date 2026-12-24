//! Integration tests for the `textDocument/rename` request.

use async_lsp::lsp_types::request::PrepareRenameRequest;
use async_lsp::lsp_types::request::Rename;
use async_lsp::lsp_types::*;
use pretty_assertions::assert_eq;

use crate::common::TestContext;
use crate::common::TestContextBuilder;

async fn rename_request(
    ctx: &mut TestContext,
    path: &str,
    position: Position,
    new_name: &str,
) -> async_lsp::Result<Option<WorkspaceEdit>> {
    ctx.request::<Rename>(RenameParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri(path),
            },
            position,
        },
        new_name: new_name.to_string(),
        work_done_progress_params: Default::default(),
    })
    .await
}

async fn setup() -> TestContext {
    let mut ctx = TestContextBuilder::new("rename").setup_modules().build();
    ctx.initialize().await;
    ctx
}

#[tokio::test]
async fn should_rename_workspace_wide() {
    let mut ctx = setup().await;

    const NEW_NAME: &str = "renamedTask";

    let edit = rename_request(&mut ctx, "source.wdl", Position::new(10, 13), NEW_NAME)
        .await
        .expect("request should succeed")
        .unwrap();

    let changes = edit.changes.expect("expected changes");
    assert!(changes.iter().any(|(uri, edits)| {
        uri.to_file_path()
            .ok()
            .and_then(|p| p.file_name().map(|n| n == "source.wdl"))
            .unwrap_or(false)
            && edits.iter().any(|e| e.new_text == NEW_NAME)
    }));
    assert!(changes.keys().any(|u| {
        u.to_file_path()
            .ok()
            .and_then(|p| p.file_name().map(|n| n == "foo.wdl"))
            .unwrap_or(false)
    }));
}

#[tokio::test]
async fn should_reject_invalid_identifier() {
    let mut ctx = setup().await;

    let result = rename_request(&mut ctx, "source.wdl", Position::new(10, 13), "1notValid")
        .await
        .expect("request should succeed");

    assert!(result.is_none());
}

#[tokio::test]
async fn should_rename_struct_definition() {
    let mut ctx = setup().await;

    let edit = rename_request(
        &mut ctx,
        "structs.wdl",
        Position::new(2, 9),
        "PersonRenamed",
    )
    .await
    .expect("request should succeed")
    .unwrap();

    let changes = edit.changes.expect("expected changes");
    assert!(changes.keys().any(|u| {
        u.to_file_path()
            .ok()
            .and_then(|p| p.file_name().map(|n| n == "structs.wdl"))
            .unwrap_or(false)
    }));
    assert!(changes.keys().any(|u| {
        u.to_file_path()
            .ok()
            .and_then(|p| p.file_name().map(|n| n == "foo.wdl"))
            .unwrap_or(false)
    }));
}

#[tokio::test]
async fn should_rename_struct_parameter_meta() {
    let mut ctx = setup().await;

    const NEW_NAME: &str = "identifier";

    let edit = rename_request(
        &mut ctx,
        "structs.wdl",
        // Position of `name` in `String name`
        Position::new(3, 12),
        NEW_NAME,
    )
    .await
    .expect("request should succeed")
    .unwrap();

    let changes = edit.changes.expect("expected changes");
    let edits = changes
        .get(&ctx.doc_uri("structs.wdl"))
        .expect("should have edits for structs.wdl");

    let expected_edits = vec![
        // member name
        TextEdit {
            range: Range::new(Position::new(3, 11), Position::new(3, 15)),
            new_text: NEW_NAME.to_string(),
        },
        // `parameter_meta` key
        TextEdit {
            range: Range::new(Position::new(6, 8), Position::new(6, 12)),
            new_text: NEW_NAME.to_string(),
        },
    ];

    assert_eq!(
        edits.len(),
        expected_edits.len(),
        "should have exactly two edits (the struct member and its `parameter_meta` key)"
    );

    for edit in &expected_edits {
        assert!(edits.contains(edit), "missing expected edit: {:?}", edit);
    }
}

#[tokio::test]
async fn should_rename_import_namespace_alias() {
    let mut ctx = setup().await;

    let edit = rename_request(&mut ctx, "source.wdl", Position::new(3, 22), "libx")
        .await
        .expect("request should succeed")
        .unwrap();

    let changes = edit.changes.expect("expected changes");
    assert!(changes.keys().any(|u| {
        u.to_file_path()
            .ok()
            .and_then(|p| p.file_name().map(|n| n == "source.wdl"))
            .unwrap_or(false)
    }));
}

#[tokio::test]
async fn should_not_rename_shadowed_declaration() {
    let mut ctx = setup().await;

    const NEW_NAME: &str = "renamed_out_dir";

    let edit = rename_request(&mut ctx, "shadowed.wdl", Position::new(10, 22), NEW_NAME)
        .await
        .expect("request should succeed")
        .unwrap();

    let changes = edit.changes.expect("expected changes");
    let edits = changes
        .get(&ctx.doc_uri("shadowed.wdl"))
        .expect("should have edits for shadowed.wdl");

    let expected_edits = vec![
        TextEdit {
            range: Range::new(Position::new(10, 20), Position::new(10, 32)),
            new_text: NEW_NAME.to_string(),
        },
        TextEdit {
            range: Range::new(Position::new(18, 44), Position::new(18, 56)),
            new_text: NEW_NAME.to_string(),
        },
    ];

    assert_eq!(
        edits.len(),
        expected_edits.len(),
        "should have exactly two edits (the output declaration and its usage)"
    );

    for edit in &expected_edits {
        assert!(edits.contains(edit), "missing expected edit: {:?}", edit);
    }
}

#[tokio::test]
async fn should_not_rename_unrelated_idents() {
    let mut ctx = setup().await;

    const NEW_NAME: &str = "image";

    // Position of `container` in `String container`
    let edit = rename_request(&mut ctx, "requirements.wdl", Position::new(4, 16), NEW_NAME)
        .await
        .expect("request should succeed")
        .unwrap();

    let changes = edit.changes.expect("expected changes");
    let edits = changes
        .get(&ctx.doc_uri("requirements.wdl"))
        .expect("should have edits for requirements.wdl");

    let expected_edits = vec![
        // `container` input
        TextEdit {
            range: Range::new(Position::new(4, 15), Position::new(4, 24)),
            new_text: NEW_NAME.to_string(),
        },
        // `parameter_meta.container`
        TextEdit {
            range: Range::new(Position::new(12, 8), Position::new(12, 17)),
            new_text: NEW_NAME.to_string(),
        },
        // `object.container` value
        TextEdit {
            range: Range::new(Position::new(19, 19), Position::new(19, 28)),
            new_text: NEW_NAME.to_string(),
        },
        // `requirements.container` value
        TextEdit {
            range: Range::new(Position::new(27, 19), Position::new(27, 28)),
            new_text: NEW_NAME.to_string(),
        },
        // `hints.container` value
        TextEdit {
            range: Range::new(Position::new(31, 19), Position::new(31, 28)),
            new_text: NEW_NAME.to_string(),
        },
    ];

    assert_eq!(
        edits.len(),
        expected_edits.len(),
        "should have exactly five edits"
    );

    for edit in &expected_edits {
        assert!(edits.contains(edit), "missing expected edit: {:?}", edit);
    }

    const NEW_NAME2: &str = "sep_renamed";

    // Position of `sep` in `String sep`
    let edit = rename_request(
        &mut ctx,
        "requirements.wdl",
        Position::new(37, 16),
        NEW_NAME2,
    )
    .await
    .expect("request should succeed")
    .unwrap();

    let changes = edit.changes.expect("expected changes");
    let edits = changes
        .get(&ctx.doc_uri("requirements.wdl"))
        .expect("should have edits for requirements.wdl");

    let expected_edits = vec![
        // `sep` input
        TextEdit {
            range: Range::new(Position::new(37, 15), Position::new(37, 18)),
            new_text: NEW_NAME2.to_string(),
        },
    ];

    assert_eq!(
        edits.len(),
        expected_edits.len(),
        "should have exactly one edit"
    );

    for edit in &expected_edits {
        assert!(edits.contains(edit), "missing expected edit: {:?}", edit);
    }

    const NEW_NAME3: &str = "length_renamed";

    // Position of `length` in `Int length`
    let edit = rename_request(
        &mut ctx,
        "requirements.wdl",
        Position::new(38, 16),
        NEW_NAME3,
    )
    .await
    .expect("request should succeed")
    .unwrap();

    let changes = edit.changes.expect("expected changes");
    let edits = changes
        .get(&ctx.doc_uri("requirements.wdl"))
        .expect("should have edits for requirements.wdl");

    let expected_edits = vec![
        // `length` input
        TextEdit {
            range: Range::new(Position::new(38, 12), Position::new(38, 18)),
            new_text: NEW_NAME3.to_string(),
        },
        // `runtime.length` value
        TextEdit {
            range: Range::new(Position::new(49, 16), Position::new(49, 22)),
            new_text: NEW_NAME3.to_string(),
        },
        // `hints.inputs.length` name
        TextEdit {
            range: Range::new(Position::new(54, 12), Position::new(54, 18)),
            new_text: NEW_NAME3.to_string(),
        },
    ];

    assert_eq!(
        edits.len(),
        expected_edits.len(),
        "should have exactly two edits"
    );

    for edit in &expected_edits {
        assert!(edits.contains(edit), "missing expected edit: {:?}", edit);
    }

    // Preparing a rename on the `requirements` key should be rejected.
    let prepare = ctx
        .request::<PrepareRenameRequest>(TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("requirements.wdl"),
            },
            position: Position::new(27, 10),
        })
        .await
        .expect("request should succeed");
    assert!(
        prepare.is_none(),
        "should not allow renaming a requirements key"
    );

    // Same for `runtime` keys
    let prepare = ctx
        .request::<PrepareRenameRequest>(TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("requirements.wdl"),
            },
            position: Position::new(49, 10),
        })
        .await
        .expect("request should succeed");
    assert!(prepare.is_none(), "should not allow renaming a runtime key");
}

#[tokio::test]
async fn should_rename_local_variable_used_in_output_section() {
    let mut ctx = setup().await;

    const NEW_NAME: &str = "greeting";

    let edit = rename_request(&mut ctx, "local_output.wdl", Position::new(3, 11), NEW_NAME)
        .await
        .expect("request should succeed")
        .unwrap();

    let changes = edit.changes.expect("expected changes");
    assert_eq!(changes.len(), 1);

    let edits = changes
        .get(&ctx.doc_uri("local_output.wdl"))
        .expect("should have edits for local_output.wdl");

    let expected_edits = vec![
        TextEdit {
            range: Range::new(Position::new(3, 11), Position::new(3, 12)),
            new_text: NEW_NAME.to_string(),
        },
        TextEdit {
            range: Range::new(Position::new(6, 21), Position::new(6, 22)),
            new_text: NEW_NAME.to_string(),
        },
    ];

    assert_eq!(edits.len(), expected_edits.len());
    for edit in &expected_edits {
        assert!(edits.contains(edit), "missing expected edit: {:?}", edit);
    }
}

#[tokio::test]
async fn should_rename_enum() {
    let mut ctx = setup().await;

    // Position of `Status` in `enum Status`
    let edit = rename_request(&mut ctx, "enum.wdl", Position::new(2, 7), "State")
        .await
        .expect("request should succeed")
        .unwrap();

    let changes = edit.changes.expect("expected changes");
    let edits = changes
        .get(&ctx.doc_uri("enum.wdl"))
        .expect("should have edits for enum.wdl");

    assert_eq!(edits.len(), 5); // enum definition + two variable declarations + two member access
}

#[tokio::test]
async fn should_rename_enum_choice() {
    let mut ctx = setup().await;

    // Position of `Active` in choice definition
    let edit = rename_request(&mut ctx, "enum.wdl", Position::new(3, 4), "Running")
        .await
        .expect("request should succeed")
        .unwrap();

    let changes = edit.changes.expect("expected changes");
    let edits = changes
        .get(&ctx.doc_uri("enum.wdl"))
        .expect("should have edits for enum.wdl");

    assert_eq!(edits.len(), 2); // choice definition + one usage
}

#[tokio::test]
async fn should_rename_imported_type_alias() {
    let mut ctx = setup().await;

    let edit = rename_request(&mut ctx, "aliases.wdl", Position::new(2, 39), "Patient")
        .await
        .expect("request should succeed")
        .unwrap();

    let changes = edit.changes.expect("expected changes");
    assert_eq!(changes.len(), 1);

    let edits = changes
        .get(&ctx.doc_uri("aliases.wdl"))
        .expect("should have edits for aliases.wdl");

    let expected_edits = vec![
        TextEdit {
            range: Range::new(Position::new(2, 37), Position::new(2, 42)),
            new_text: "Patient".to_string(),
        },
        TextEdit {
            range: Range::new(Position::new(7, 8), Position::new(7, 13)),
            new_text: "Patient".to_string(),
        },
    ];

    assert_eq!(edits.len(), expected_edits.len());
    for edit in &expected_edits {
        assert!(edits.contains(edit), "missing expected edit: {:?}", edit);
    }
}

// https://github.com/stjude-rust-labs/sprocket/issues/1390
#[tokio::test]
async fn should_rename_selected_imports() {
    let mut ctx = TestContextBuilder::new("rename_selected").build();
    ctx.initialize().await;

    // Rename `say_hello`

    const NEW_NAME: &str = "say_greeting";

    let edit = rename_request(&mut ctx, "source.wdl", Position::new(6, 11), "say_greeting")
        .await
        .expect("request should succeed")
        .unwrap();

    let changes = edit.changes.expect("expected changes");
    assert_eq!(changes.len(), 2, "should have edits for both documents");

    let edits = changes
        .get(&ctx.doc_uri("source.wdl"))
        .expect("should have edits for source.wdl");

    let expected_edits = vec![
        // Both import members
        TextEdit {
            range: Range::new(Position::new(2, 9), Position::new(2, 18)),
            new_text: NEW_NAME.to_string(),
        },
        TextEdit {
            range: Range::new(Position::new(3, 9), Position::new(3, 18)),
            new_text: NEW_NAME.to_string(),
        },
        // call statement
        TextEdit {
            range: Range::new(Position::new(6, 9), Position::new(6, 18)),
            new_text: NEW_NAME.to_string(),
        },
    ];

    assert_eq!(edits.len(), expected_edits.len());
    for edit in &expected_edits {
        assert!(edits.contains(edit), "missing expected edit: {:?}", edit);
    }

    // Rename `say_hello_but_aliased`

    const NEW_NAME_ALIASED: &str = "say_greeting_but_aliased";

    let edit = rename_request(
        &mut ctx,
        "source.wdl",
        Position::new(7, 11),
        "say_greeting_but_aliased",
    )
    .await
    .expect("request should succeed")
    .unwrap();

    let changes = edit.changes.expect("expected changes");
    assert_eq!(changes.len(), 1, "edits should be local");

    let edits = changes
        .get(&ctx.doc_uri("source.wdl"))
        .expect("should have edits for source.wdl");

    let expected_edits = vec![
        // Import alias
        TextEdit {
            range: Range::new(Position::new(3, 22), Position::new(3, 43)),
            new_text: NEW_NAME_ALIASED.to_string(),
        },
        // call statement
        TextEdit {
            range: Range::new(Position::new(7, 9), Position::new(7, 30)),
            new_text: NEW_NAME_ALIASED.to_string(),
        },
    ];

    assert_eq!(edits.len(), expected_edits.len());
    for edit in &expected_edits {
        assert!(edits.contains(edit), "missing expected edit: {:?}", edit);
    }
}

#[tokio::test]
async fn should_rename_call_alias() {
    let mut ctx = setup().await;

    let edit = rename_request(&mut ctx, "aliases.wdl", Position::new(10, 26), "job")
        .await
        .expect("request should succeed")
        .unwrap();

    let changes = edit.changes.expect("expected changes");
    assert_eq!(changes.len(), 1);

    let edits = changes
        .get(&ctx.doc_uri("aliases.wdl"))
        .expect("should have edits for aliases.wdl");

    let expected_edits = vec![
        TextEdit {
            range: Range::new(Position::new(10, 24), Position::new(10, 30)),
            new_text: "job".to_string(),
        },
        TextEdit {
            range: Range::new(Position::new(13, 24), Position::new(13, 30)),
            new_text: "job".to_string(),
        },
    ];

    assert_eq!(edits.len(), expected_edits.len());
    for edit in &expected_edits {
        assert!(edits.contains(edit), "missing expected edit: {:?}", edit);
    }
}

#[tokio::test]
async fn should_prepare_valid_renames() {
    let ctx = setup().await;

    // Rename `main`
    let response = ctx
        .request::<PrepareRenameRequest>(TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.wdl"),
            },
            position: Position::new(5, 9),
        })
        .await
        .unwrap()
        .expect("should have a response");

    assert_eq!(
        response,
        PrepareRenameResponse::RangeWithPlaceholder {
            range: Range::new(Position::new(5, 9), Position::new(5, 13)),
            placeholder: String::from("main"),
        }
    );

    // Rename `module_task`. Renames across module boundaries are valid if the
    // module is in the same workspace
    let response = ctx
        .request::<PrepareRenameRequest>(TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("external.wdl"),
            },
            position: Position::new(12, 10),
        })
        .await
        .unwrap()
        .expect("should have a response");

    assert_eq!(
        response,
        PrepareRenameResponse::RangeWithPlaceholder {
            range: Range::new(Position::new(12, 9), Position::new(12, 20)),
            placeholder: String::from("module_task"),
        }
    );
}

#[tokio::test]
async fn should_not_prepare_invalid_renames() {
    let ctx = setup().await;

    // Renaming the `version` keyword should fail
    let response = ctx
        .request::<PrepareRenameRequest>(TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("source.wdl"),
            },
            position: Position::new(0, 0),
        })
        .await
        .unwrap();
    assert_eq!(response, None);

    // Same with renaming a stdlib function
    let response = ctx
        .request::<PrepareRenameRequest>(TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("foo.wdl"),
            },
            position: Position::new(14, 23),
        })
        .await
        .unwrap();
    assert_eq!(response, None);

    // Same with renaming external symbols

    // Item from external URI namespace
    let response = ctx
        .request::<PrepareRenameRequest>(TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("external.wdl"),
            },
            position: Position::new(7, 15),
        })
        .await
        .unwrap();
    assert_eq!(response, None);

    // Item from external module
    let response = ctx
        .request::<PrepareRenameRequest>(TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: ctx.doc_uri("external.wdl"),
            },
            position: Position::new(14, 5),
        })
        .await
        .unwrap();
    assert_eq!(response, None);
}
