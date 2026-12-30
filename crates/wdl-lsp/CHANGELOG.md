# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## Unreleased

### Added

* Added `textDocument/codeAction` quick fixes to suppress a lint rule with an `#@ except` directive,
  either locally or for the whole document
  ([#1548](https://github.com/stjude-rust-labs/sprocket/pull/1548)).
* Scatter variables now show their inferred element type as an inlay hint
  ([#1530](https://github.com/stjude-rust-labs/sprocket/pull/1530)).
* Added support for the `textDocument/typeDefinition` request
  ([#1442](https://github.com/stjude-rust-labs/sprocket/pull/1442)).
* Added support for struct literals in the `textDocument/signatureHelp` request
  ([#1541](https://github.com/stjude-rust-labs/sprocket/pull/1541)).
* Added support for applying nested `sprocket.toml` configurations to the documents within their
  directory trees. The nearest configuration file takes precedence and is layered over the root
  configuration. The rules, `disable`, `format`, and feature flag settings can be scoped this way.
  This adds `ServerOptions::settings_resolver`, `SettingsResolver`, and `ScopedSettings` to the
  public API ([#1567](https://github.com/stjude-rust-labs/sprocket/pull/1567)).

### Changed

* Completing `validation` in a WDL 1.4 `input` or `output` section now inserts a block snippet with
  condition and message placeholders instead of just the keyword
  ([#1480](https://github.com/stjude-rust-labs/sprocket/pull/1480)).

### Fixed

* Requests doing symbol lookup (e.g., `textDocument/definition`, `textDocument/rename`, etc.) will
  no longer consider unrelated identifiers (e.g., `requirements` section keys)
  ([#1443](https://github.com/stjude-rust-labs/sprocket/pull/1443)).

## 0.25.3 - 2026-12-09

### Added

* Added support for the `textDocument/prepareRename` request
  ([#1388](https://github.com/stjude-rust-labs/sprocket/pull/1388)).
* Added support for `textDocument/willRenameFiles` requests, to automatically update WDL import
  paths and refresh test YAMLs ([#1346](https://github.com/stjude-rust-labs/sprocket/pull/1346)).
* `textDocument/hover` requests on call aliases will now render the documentation of the source
  task/workflow ([#1421](https://github.com/stjude-rust-labs/sprocket/pull/1421)).
* Completion and definition requests support WDL 1.4 input and output `validation` blocks from
  [`openwdl/wdl#778`](https://github.com/openwdl/wdl/pull/778)
  ([#1429](https://github.com/stjude-rust-labs/sprocket/pull/1429)).

### Fixed

* `textDocument/definition` now resolves struct members and enum choices for structs and enums
  brought into scope under an alias by a wildcard import, including when a local struct or enum
  shadows the original name ([#1433](https://github.com/stjude-rust-labs/sprocket/pull/1433)).
* `textDocument/completion` requests within `call` statements will now only produce valid call
  targets ([#1423](https://github.com/stjude-rust-labs/sprocket/pull/1423)).
* `textDocument/definition` requests on imported task/workflow inputs and outputs will now resolve
  the defining document ([#1414](https://github.com/stjude-rust-labs/sprocket/pull/1414)).

## 0.25.2 - 2026-11-18

## 0.25.1 - 2026-11-18

### Added

* Added support for the `textDocument/documentLink` request
  ([#1381](https://github.com/stjude-rust-labs/sprocket/pull/1381)).

### Fixed

* `textDocument/documentSymbol` requests will now respect the configured fallback version
  ([#1381](https://github.com/stjude-rust-labs/sprocket/pull/1381)).
* `textDocument/definition` requests on re-exported structs/enums will now resolve the defining
  document, rather than the exporting document
  ([#1410](https://github.com/stjude-rust-labs/sprocket/pull/1410)).

## 0.25.0 - 2026-10-29

### Added

* Extended `textDocument/hover` to render preamble comments of import documents
  ([#1288](https://github.com/stjude-rust-labs/sprocket/pull/1288)).
* Completion, hover, definition, reference, and call hierarchy requests support WDL 1.4
  multi-workflow documents ([openwdl/wdl#798](https://github.com/openwdl/wdl/pull/798)).

## 0.24.0 - 2026-10-07

### Added

* `LintOptions::config` now sets the severity of analysis rules as well as lint rules
  ([#963](https://github.com/stjude-rust-labs/sprocket/pull/963)).
* Added `unnecessary` and `deprecated` `DiagnosticTag`s to applicable diagnostics
  ([#1235](https://github.com/stjude-rust-labs/sprocket/pull/1235)).

### Changed

* `exceptions` list in `ServerOptions` has been renamed to `disable`
  ([#1265](https://github.com/stjude-rust-labs/sprocket/pull/1265)).

## 0.23.0 - 2026-09-16

### Added

* Added support for the `textDocument/codeLens` request on `sprocket test` YAML files
  ([#1130](https://github.com/stjude-rust-labs/sprocket/pull/1130)).

## 0.22.0 - 2026-08-26

## 0.21.1 - 2026-08-05

## 0.21.0 - 2026-07-15

### Added

* Added support for the `textDocument/codeLens` request on tasks/workflows with no required inputs
  ([#981](https://github.com/stjude-rust-labs/sprocket/pull/981)).

### Changed

* `[format]` configuration now honored when formatting documents, matching `sprocket format` output
  ([#986](https://github.com/stjude-rust-labs/sprocket/pull/986)).

## 0.20.1 - 2026-06-26

## 0.20.0 - 2026-06-03

### Added

* Added support for the `textDocument/prepareCallHierarchy`, `callHierarchy/incomingCalls`, and
  `callHierarchy/outgoingCalls` requests
  ([#874](https://github.com/stjude-rust-labs/sprocket/pull/874)).
* Added support for the `textDocument/foldingRange` request
  ([#867](https://github.com/stjude-rust-labs/sprocket/pull/867)).

### Changed

* Improved `textDocument/semanticTokens` output, allowing for better syntax highlighting
  ([#870](https://github.com/stjude-rust-labs/sprocket/pull/870)).
* Extended hover to render docs when the cursor is over a doc comment or the file preamble
  ([#873](https://github.com/stjude-rust-labs/sprocket/pull/873)).
* Switched from [`tower-lsp`](https://crates.io/crates/tower-lsp) to
  [`async-lsp`](https://crates.io/crates/async-lsp)
  ([#888](https://github.com/stjude-rust-labs/sprocket/pull/888)).
* `Server::new()` and `Server::run()` now take a `UserOptions`
  ([#888](https://github.com/stjude-rust-labs/sprocket/pull/888)).

## 0.19.1 - 2026-05-14

## 0.19.0 - 2026-04-22

## 0.18.0 - 2026-04-02

### Added

* Added support for the `workspace/didChangeConfiguration` notification, allowing for configuration
  updates without restarting the server
  ([#722](https://github.com/stjude-rust-labs/sprocket/pull/722)).

## 0.17.2 - 2026-03-12

## 0.17.1 - 2026-02-12

### Dependencies

* Bumps dependencies.

## 0.17.0 - 02-11-2026

### Dependencies

* Bumps dependencies.

## 0.16.1 - 01-12-2026

### Dependencies

* Bumps dependencies.

## 0.16.0 - 01-12-2026

### Added

* Added LSP support for WDL enumerations in preparation for WDL v1.3
  ([#445](https://github.com/stjude-rust-labs/sprocket/pull/445)).

## 0.15.0 - 11-21-2025

## 0.14.0 - 10-14-2025

* Added support for signature help ([#409](https://github.com/stjude-rust-labs/sprocket/pull/409)).

## 0.13.0 - 09-15-2025

### Added

* Added support for workspace symbols ([#588](https://github.com/stjude-rust-labs/wdl/pull/588)).
* Added support for snippets ([#577](https://github.com/stjude-rust-labs/wdl/pull/577)).
* Added support for document symbols ([#582](https://github.com/stjude-rust-labs/wdl/pull/582)).

## 0.12.0 - 08-13-2025

### Added

* Added support for semantic highlighting
  ([#569](https://github.com/stjude-rust-labs/wdl/pull/569)).
* Added support for renaming ([#563](https://github.com/stjude-rust-labs/wdl/pull/563)).
* Added support for hover ([#540](https://github.com/stjude-rust-labs/wdl/pull/540)).

## 0.11.0 - 07-31-2025

### Added

* Added support for completions ([#519](https://github.com/stjude-rust-labs/wdl/pull/519)).
* Added `exceptions` to `ServerOptions` ([#542](https://github.com/stjude-rust-labs/wdl/pull/542)).

## 0.10.0 - 07-09-2025

### Added

* Added `goto_definition`, `find_all_references` tests
  ([#489](https://github.com/stjude-rust-labs/wdl/pull/489)).

### Fixed

* Ensure the server is fully initialized before responding
  ([#487](https://github.com/stjude-rust-labs/wdl/pull/487)).

## 0.9.0 - 05-27-2025

### Dependencies

* Bumps dependencies.

## 0.8.2 - 05-05-2025

### Dependencies

* Bumps dependencies.

## 0.8.1 - 05-02-2025

_A patch bump was required because an error was made during the release of `wdl` v0.13.0 regarding
dependencies._

## 0.8.0 - 05-01-2025

### Dependencies

* Bumps dependencies.

## 0.7.0 - 04-01-2025

### Changed

* Updated to Rust 2024 edition ([#353](https://github.com/stjude-rust-labs/wdl/pull/353)).

#### Fixed

* Fixed an issue where the LSP was expecting a directory URI instead of file URI
  ([#362](https://github.com/stjude-rust-labs/wdl/pull/362)).

## 0.6.0 - 01-17-2025

## 0.5.0 - 10-22-2024

### Added

* Added formatting to the LSP ([#247](https://github.com/stjude-rust-labs/wdl/pull/247)).

#### Fixed

* Fixed an issue on Windows where request URIs were not being normalized
  ([#231](https://github.com/stjude-rust-labs/wdl/pull/231)).

## 0.4.0 - 10-16-2024

### Fixed

* Added "fixes" to LSP diagnostics ([#214](https://github.com/stjude-rust-labs/wdl/pull/214)).

## 0.3.0 - 09-16-2024

### Changed

* Use `tracing` events instead of the `log` crate
  ([#172](https://github.com/stjude-rust-labs/wdl/pull/172))

## 0.2.0 - 08-22-2024

* bump wdl-* dependency versions

## 0.1.0 - 07-17-2024

### Added

* Added the `wdl-lsp` crate for implementing an LSP server
  ([#143](https://github.com/stjude-rust-labs/wdl/pull/143)).

#### Changed

* Removed `Workspace` caching layer ([#146](https://github.com/stjude-rust-labs/wdl/pull/146)).
