//! Integration tests for the LSP requests.

mod call_hierarchy;
mod code_action;
mod code_lens;
mod completions;
mod diagnostics;
mod document_link;
mod find_all_references;
mod folding_range;
mod goto_definition;
mod hover;
mod inlay_hints;
mod rename;
mod semantic_tokens;
mod shutdown;
mod signature_help;
mod symbols;
mod type_definition;
mod will_rename_files;

#[path = "../common.rs"]
mod common;
