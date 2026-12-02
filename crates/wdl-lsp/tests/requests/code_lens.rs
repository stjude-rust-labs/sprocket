//! Integration tests for the `textDocument/codeLens` request.

use async_lsp::lsp_types::CodeLens;
use async_lsp::lsp_types::CodeLensParams;
use async_lsp::lsp_types::Command;
use async_lsp::lsp_types::DidChangeTextDocumentParams;
use async_lsp::lsp_types::DidCloseTextDocumentParams;
use async_lsp::lsp_types::DidOpenTextDocumentParams;
use async_lsp::lsp_types::Position;
use async_lsp::lsp_types::Range;
use async_lsp::lsp_types::TextDocumentContentChangeEvent;
use async_lsp::lsp_types::TextDocumentIdentifier;
use async_lsp::lsp_types::VersionedTextDocumentIdentifier;
use async_lsp::lsp_types::notification::DidChangeTextDocument;
use async_lsp::lsp_types::notification::DidCloseTextDocument;
use async_lsp::lsp_types::notification::DidOpenTextDocument;
use async_lsp::lsp_types::request::CodeLensRequest;
use wdl_analysis::FeatureFlags;
use wdl_lsp::ServerOptions;

use crate::common::TestContext;
use crate::common::TestContextBuilder;

async fn code_lens_request(
    ctx: &mut TestContext,
    path: &str,
) -> async_lsp::Result<Option<Vec<CodeLens>>> {
    ctx.request::<CodeLensRequest>(CodeLensParams {
        text_document: TextDocumentIdentifier {
            uri: ctx.doc_uri(path),
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    })
    .await
}

async fn setup() -> TestContext {
    let mut ctx = TestContextBuilder::new("code_lens").build();
    ctx.initialize().await;
    ctx
}

fn assert_code_lenses(response: Vec<CodeLens>, mut expected: Vec<CodeLens>) {
    for actual in response {
        let matched = expected.iter().position(|expected| {
            expected.range == actual.range
                && expected.command == actual.command
                && expected.data == actual.data
        });

        if let Some(index) = matched {
            expected.remove(index);
        } else {
            panic!("unexpected code lens returned: {actual:?}");
        }
    }

    assert!(
        expected.is_empty(),
        "some expected items were not returned: {expected:?}"
    );
}

#[tokio::test]
async fn should_ignore_unopened_test_yamls() {
    let mut ctx = setup().await;

    let sibling = code_lens_request(&mut ctx, "example.yaml")
        .await
        .expect("request should succeed");
    assert!(sibling.is_none());

    let nested = code_lens_request(&mut ctx, "test/example.yml")
        .await
        .expect("request should succeed");
    assert!(nested.is_none());
}

#[tokio::test]
async fn should_handle_change_notifications() {
    let mut ctx = setup().await;

    let mut doc = ctx.text_document("example.yaml", "yaml");

    // We shouldn't ever be relying on the content from disk
    doc.text = String::from(
        r#"say_hello:
  - name: totally_different_content
"#,
    );

    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams { text_document: doc })
        .unwrap();

    let Some(response) = code_lens_request(&mut ctx, "example.yaml")
        .await
        .expect("request should succeed")
    else {
        panic!("response should contain entries");
    };

    let test_single_range = Range {
        start: Position {
            line: 1,
            character: 10,
        },
        end: Position {
            line: 1,
            character: 35,
        },
    };

    let expected = vec![
        // `say_hello` group
        CodeLens {
            range: Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end: Position {
                    line: 0,
                    character: 9,
                },
            },
            command: Some(Command {
                title: "Run 'say_hello' tests".to_string(),
                command: String::from("sprocket.testTarget"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "say_hello".into(),
                ]),
            }),
            data: None,
        },
        CodeLens {
            range: test_single_range,
            command: Some(Command {
                title: "Run test 'totally_different_content'".to_string(),
                command: String::from("sprocket.testSingle"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "say_hello".into(),
                    "totally_different_content".into(),
                ]),
            }),
            data: None,
        },
    ];

    let expected_target = expected[0].clone();
    assert_code_lenses(response, expected);

    ctx.server
        .notify::<DidChangeTextDocument>(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: ctx.doc_uri("example.yaml"),
                version: 1,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: Some(test_single_range),
                range_length: None,
                text: "switching_up_again🚀".to_string(),
            }],
        })
        .unwrap();

    let Some(response) = code_lens_request(&mut ctx, "example.yaml")
        .await
        .expect("request should succeed")
    else {
        panic!("response should contain target entry");
    };
    assert_code_lenses(response, vec![expected_target]);

    ctx.server
        .notify::<DidChangeTextDocument>(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: ctx.doc_uri("example.yaml"),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 1,
                        character: 28,
                    },
                    end: Position {
                        line: 1,
                        character: 30,
                    },
                }),
                range_length: None,
                text: String::new(),
            }],
        })
        .unwrap();

    let Some(response) = code_lens_request(&mut ctx, "example.yaml")
        .await
        .expect("request should succeed")
    else {
        panic!("response should contain entries");
    };

    let expected = vec![
        // `say_hello` group
        CodeLens {
            range: Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end: Position {
                    line: 0,
                    character: 9,
                },
            },
            command: Some(Command {
                title: "Run 'say_hello' tests".to_string(),
                command: String::from("sprocket.testTarget"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "say_hello".into(),
                ]),
            }),
            data: None,
        },
        CodeLens {
            range: Range {
                start: Position {
                    line: 1,
                    character: 10,
                },
                end: Position {
                    line: 1,
                    character: 28,
                },
            },
            command: Some(Command {
                title: "Run test 'switching_up_again'".to_string(),
                command: String::from("sprocket.testSingle"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "say_hello".into(),
                    "switching_up_again".into(),
                ]),
            }),
            data: None,
        },
    ];

    assert_code_lenses(response, expected);

    ctx.server
        .notify::<DidCloseTextDocument>(DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier::new(ctx.doc_uri("example.yaml")),
        })
        .unwrap();

    let response = code_lens_request(&mut ctx, "example.yaml")
        .await
        .expect("request should succeed");
    assert!(response.is_none(), "file should be closed");
}

#[tokio::test]
async fn should_generate_code_lenses_for_sibling_test() {
    let mut ctx = setup().await;

    let doc = ctx.text_document("example.yaml", "yaml");
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams { text_document: doc })
        .unwrap();

    let Some(response) = code_lens_request(&mut ctx, "example.yaml")
        .await
        .expect("request should succeed")
    else {
        panic!("response should contain entries");
    };

    let expected = vec![
        // `say_hello` group
        CodeLens {
            range: Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end: Position {
                    line: 0,
                    character: 9,
                },
            },
            command: Some(Command {
                title: "Run 'say_hello' tests".to_string(),
                command: String::from("sprocket.testTarget"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "say_hello".into(),
                ]),
            }),
            data: None,
        },
        CodeLens {
            range: Range {
                start: Position {
                    line: 1,
                    character: 10,
                },
                end: Position {
                    line: 1,
                    character: 21,
                },
            },
            command: Some(Command {
                title: "Run test 'greet_world'".to_string(),
                command: String::from("sprocket.testSingle"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "say_hello".into(),
                    "greet_world".into(),
                ]),
            }),
            data: None,
        },
        CodeLens {
            range: Range {
                start: Position {
                    line: 2,
                    character: 10,
                },
                end: Position {
                    line: 2,
                    character: 23,
                },
            },
            command: Some(Command {
                title: "Run test 'greet_world_2'".to_string(),
                command: String::from("sprocket.testSingle"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "say_hello".into(),
                    "greet_world_2".into(),
                ]),
            }),
            data: None,
        },
        // `wrap_say_hello` group
        CodeLens {
            range: Range {
                start: Position {
                    line: 3,
                    character: 0,
                },
                end: Position {
                    line: 3,
                    character: 14,
                },
            },
            command: Some(Command {
                title: "Run 'wrap_say_hello' tests".to_string(),
                command: String::from("sprocket.testTarget"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "wrap_say_hello".into(),
                ]),
            }),
            data: None,
        },
        CodeLens {
            range: Range {
                start: Position {
                    line: 4,
                    character: 10,
                },
                end: Position {
                    line: 4,
                    character: 18,
                },
            },
            command: Some(Command {
                title: "Run test 'greeting'".to_string(),
                command: String::from("sprocket.testSingle"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "wrap_say_hello".into(),
                    "greeting".into(),
                ]),
            }),
            data: None,
        },
    ];

    assert_code_lenses(response, expected);
}

#[tokio::test]
async fn should_generate_code_lenses_for_nested_test() {
    let mut ctx = setup().await;

    let doc = ctx.text_document("test/example.yml", "yaml");
    ctx.server
        .notify::<DidOpenTextDocument>(DidOpenTextDocumentParams { text_document: doc })
        .unwrap();

    let Some(response) = code_lens_request(&mut ctx, "test/example.yml")
        .await
        .expect("request should succeed")
    else {
        panic!("response should contain entries");
    };

    let expected = vec![
        // `say_hello` group
        CodeLens {
            range: Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end: Position {
                    line: 0,
                    character: 9,
                },
            },
            command: Some(Command {
                title: "Run 'say_hello' tests".to_string(),
                command: String::from("sprocket.testTarget"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "say_hello".into(),
                ]),
            }),
            data: None,
        },
        CodeLens {
            range: Range {
                start: Position {
                    line: 1,
                    character: 10,
                },
                end: Position {
                    line: 1,
                    character: 21,
                },
            },
            command: Some(Command {
                title: "Run test 'test_in_dir'".to_string(),
                command: String::from("sprocket.testSingle"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "say_hello".into(),
                    "test_in_dir".into(),
                ]),
            }),
            data: None,
        },
    ];

    assert_code_lenses(response, expected);
}

#[tokio::test]
async fn should_generate_code_lenses_for_wdl_targets() {
    let mut ctx = setup().await;
    let Some(response) = code_lens_request(&mut ctx, "example.wdl")
        .await
        .expect("request should succeed")
    else {
        panic!("response should contain entries");
    };

    let expected = vec![
        CodeLens {
            range: Range {
                start: Position {
                    line: 2,
                    character: 5,
                },
                end: Position {
                    line: 2,
                    character: 14,
                },
            },
            command: Some(Command {
                title: "Run 'say_hello'".to_string(),
                command: String::from("sprocket.run"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "say_hello".into(),
                ]),
            }),
            data: None,
        },
        CodeLens {
            range: Range {
                start: Position {
                    line: 8,
                    character: 9,
                },
                end: Position {
                    line: 8,
                    character: 23,
                },
            },
            command: Some(Command {
                title: "Run 'wrap_say_hello'".to_string(),
                command: String::from("sprocket.run"),
                arguments: Some(vec![
                    ctx.doc_uri("example.wdl").to_string().into(),
                    "wrap_say_hello".into(),
                ]),
            }),
            data: None,
        },
    ];

    assert_code_lenses(response, expected);
}

#[tokio::test]
async fn should_ignore_wdl_targets_with_inputs() {
    let mut ctx = setup().await;
    let response = code_lens_request(&mut ctx, "example2.wdl")
        .await
        .expect("request should succeed");
    assert!(response.is_none(), "response should be empty: {response:?}");
}

#[tokio::test]
async fn should_not_generate_code_lens_for_imported_targets() {
    let mut ctx = TestContextBuilder::new("code_lens_selected")
        .server_options(ServerOptions {
            feature_flags: FeatureFlags::default().with_wdl_1_4(),
            ..ServerOptions::default()
        })
        .build();
    ctx.initialize().await;

    let Some(response) = code_lens_request(&mut ctx, "source.wdl")
        .await
        .expect("request should succeed")
    else {
        panic!("response should contain entries");
    };

    let expected = vec![CodeLens {
        range: Range {
            start: Position {
                line: 4,
                character: 9,
            },
            end: Position {
                line: 4,
                character: 13,
            },
        },
        command: Some(Command {
            title: "Run 'main'".to_string(),
            command: String::from("sprocket.run"),
            arguments: Some(vec![
                ctx.doc_uri("source.wdl").to_string().into(),
                "main".into(),
            ]),
        }),
        data: None,
    }];

    assert_code_lenses(response, expected);
}
