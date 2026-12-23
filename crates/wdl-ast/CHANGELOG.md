# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## Unreleased

## 0.28.1 - 2026-12-23

### Added

* Added a `Document::supported_version()` method
  ([#1524](https://github.com/stjude-rust-labs/sprocket/pull/1524)).
* Added a `LiteralObject::keyword()` method
  ([#1557](https://github.com/stjude-rust-labs/sprocket/pull/1557)).

## 0.28.0 - 2026-12-09

### Added

* Added WDL 1.4 support for the `preemptible` task hint and `task.preemptible` field from
  [`openwdl/wdl#728`](https://github.com/openwdl/wdl/pull/728) and
  [`openwdl/wdl#811`](https://github.com/openwdl/wdl/pull/811)
  ([#1432](https://github.com/stjude-rust-labs/sprocket/pull/1432)).
* Added `Expr::Unwrap` and `UnwrapExpr` for the WDL 1.4 postfix unwrap operator (`x!`) from
  [`openwdl/wdl#777`](https://github.com/openwdl/wdl/pull/777)
  ([#1379](https://github.com/stjude-rust-labs/sprocket/pull/1379)).
* Added the `ValidationBlock` and `ValidationClause` AST nodes, the `ValidationKeyword` token,
  `InputSection::validation()` and `OutputSection::validation()`, and the
  `TASK_REQUIREMENT_RETRY_ON_VALIDATION_FAILURE` and `TASK_FIELD_RETRY_ON_VALIDATION_FAILURE`
  constants and completion metadata for WDL 1.4 input and output validation blocks and the
  `retry_on_validation_failure` requirement from
  [`openwdl/wdl#778`](https://github.com/openwdl/wdl/pull/778)
  ([#1429](https://github.com/stjude-rust-labs/sprocket/pull/1429)).

### Changed

* Changed `v1::SymbolicModulePath` from an `AstNode` to an `AstToken` backed by
  `SyntaxKind::SymbolicModulePath`: `v1::ImportSource::ModulePath` now holds
  `SymbolicModulePath<N::Token>`, `SymbolicModulePath::components()` yields `&str`,
  `SymbolicModulePath::text()` returns `&str` via `AstToken`, and `SymbolicModulePath` moved from
  `Node` to `Token` ([#1493](https://github.com/stjude-rust-labs/sprocket/pull/1493)).

### Fixed

* Fixed `WorkflowDefinition::allows_nested_inputs()` returning `false` for WDL 1.4 workflows
  ([#1430](https://github.com/stjude-rust-labs/sprocket/pull/1430)).

## 0.27.3 - 2026-11-18

### Added

* `LiteralInteger::value()` and `LiteralInteger::negate()` now support `0o`/`0O` octal and `0b`/`0B`
  binary integer literals from [`openwdl/wdl#791`](https://github.com/openwdl/wdl/pull/791).

## 0.27.2 - 2026-10-29

## 0.27.1 - 2026-10-07

## 0.27.0 - 2026-09-16

### Removed

* `crate::doc_comments()` is no longer a public API, use the `Documented` trait instead
  ([#1185](https://github.com/stjude-rust-labs/sprocket/pull/1185)).

## 0.26.2 - 2026-08-26

## 0.26.1 - 2026-08-05

## 0.26.0 - 2026-07-15

### Added

* Added the `unstable-python` feature flag, which enables APIs related to Sprocket's Python bindings
  ([#941](https://github.com/stjude-rust-labs/sprocket/pull/941)).

## 0.25.0 - 2026-06-26

### Changed

* Renamed enum terminology from `variant` to `choice`
  ([#638](https://github.com/stjude-rust-labs/sprocket/pull/638)).

#### Fixed

* `Directive::from_str` no longer treats a trailing comma in an `except` directive's rule list as an
  empty rule id ([#925](https://github.com/stjude-rust-labs/sprocket/issues/925)).

## 0.24.0 - 2026-06-03

### Added

* `CommentKind` and `Comment::kind()` to determine the type of a comment
  ([#867](https://github.com/stjude-rust-labs/sprocket/pull/867)).

#### Changed

* Replaced `Comment::is_{directive,doc_comment}` with `CommentKind`
  ([#867](https://github.com/stjude-rust-labs/sprocket/pull/867)).
* `AstNode::{braced,heredoc}_scope_span` now takes a boolean to control whether to include the
  braces in the span ([#867](https://github.com/stjude-rust-labs/sprocket/pull/867)).

## 0.23.0 - 2026-05-14

### Added

* Support for the WDL 1.4 three-form import syntax, including new `ImportForm` and `ImportSource`
  enums on `ImportStatement` and new `SymbolicModulePath`, `ImportMembers`, and `ImportMember` AST
  nodes ([#831](https://github.com/stjude-rust-labs/sprocket/pull/831)).

## 0.22.1 - 2026-04-02

## 0.22.0 - 2026-03-12

### Added

* Support for identifying and parsing comments with special meaning (i.e. directives and doc
  comments) ([#614](https://github.com/stjude-rust-labs/sprocket/pull/614)).
* `Documented` trait for extracting doc comments from supported node types
  ([#659](https://github.com/stjude-rust-labs/sprocket/pull/659)).

## 0.21.1 - 02-11-2026

### Dependencies

* Bumps `wdl-grammar` to v0.21.0.

## 0.21.0 - 02-11-2026

### Added

* Support for printing `EnumDefinition`s via `EnumDefinition::display()` and `StructDefinition`s via
  `Display` ([#551](https://github.com/stjude-rust-labs/sprocket/pull/551)).
* Support `keyword` method on `CommandSection`, `RequirementsSection`, `MetadataSection`,
  `ParameterMetadataSection`, `ScatterStatement` and `CallStatement` for accessing the associated
  keyword for the syntax node ([#590](https://github.com/stjude-rust-labs/sprocket/pull/590)).
* Adds an `is_inline_comment` method to `Comment`
  ([#590](https://github.com/stjude-rust-labs/sprocket/pull/590)).

## 0.20.0 - 01-12-2026

### Fixed

* Fixed `allows_nested_inputs()` not handling WDL v1.3 workflows
  ([#534](https://github.com/stjude-rust-labs/sprocket/pull/534)).

## 0.19.0 - 11-21-2025

### Added

* Added AST representation for WDL enumerations in preparation for WDL v1.3
  ([#445](https://github.com/stjude-rust-labs/sprocket/pull/445)).
* Added support for `else if` and `else` clauses in conditional statements (in support of WDL v1.3)
  ([#411](https://github.com/stjude-rust-labs/sprocket/pull/411)).

#### Removed

* Removed the `codespan` cargo feature in favor of enabling codespan reporting always
  ([#462](https://github.com/stjude-rust-labs/sprocket/pull/462)).

## 0.18.0 - 10-14-2025

### Changed

* `LiteralString::text()` method signature changed to return an
  `Option<LiteralStringText<N::Token>>` instead of `Option<StringText<N::Token>>`
  ([#388](https://github.com/stjude-rust-labs/sprocket/pull/388)).

#### Removed

* `CommandSection::text()` method was removed
  ([#388](https://github.com/stjude-rust-labs/sprocket/pull/388)).

## 0.17.0 - 09-15-2025

* Bump for release ([#604](https://github.com/stjude-rust-labs/wdl/pull/604)).

## 0.16.0 - 08-13-2025

### Fixed

* Workflow markdown styling ([#540](https://github.com/stjude-rust-labs/wdl/pull/540)).

## 0.15.1 - 07-31-2025

### Added

* Added support used by LSP hovers and completions
  ([#519](https://github.com/stjude-rust-labs/wdl/pull/519)).

## 0.15.0 - 07-30-2025

Mistaken release, please use `0.15.1`

## 0.14.0 - 07-09-2025

### Changed

* Removed inherent impls of `can_cast()`, `cast()`, and `inner()` for `Expr` and `PlaceholderOption`
  that were redundant with methods on `AstNode`
  ([#480](https://github.com/stjude-rust-labs/wdl/pull/480)).

## 0.13.0 - 05-27-2025

### Fixed

* If a WDL >=v1.2 workflow has a non-boolean value for the "allow nested inputs" hint, the metadata
  will also be searched for `allowNestedInputs: <bool>` instead of prematurely dis-allowing nested
  inputs ([#445](https://github.com/stjude-rust-labs/wdl/pull/445)).

#### Dependencies

* Bumps dependencies.

## 0.12.1 - 05-02-2025

_A patch bump was required because an error was made during the release of `wdl` v0.13.0 regarding
dependencies._

## 0.12.0 - 05-01-2025

### Changed

* AST validation has been moved from this crate to `wdl-analysis`
  ([#341](https://github.com/stjude-rust-labs/wdl/pull/341)).
  * This removed the `validation` and `visitor` modules from this crate.

## 0.11.0 - 04-01-2025

### Changed

* Refactored AST API to support different syntax tree element representations
  ([#355](https://github.com/stjude-rust-labs/wdl/pull/355)).
* Updated to Rust 2024 edition ([#353](https://github.com/stjude-rust-labs/wdl/pull/353)).
* Refactored whitespace counting out of `strip_whitespace` into `count_whitespace` method
  ([#317](https://github.com/stjude-rust-labs/wdl/pull/317)).

#### Fixed

* AST validation now checks for duplicate `hints` sections in 1.2 documents
  ([#355](https://github.com/stjude-rust-labs/wdl/pull/355)).

## 0.10.0 - 01-17-2025

### Added

* Added AST support for the WDL 1.2 `env` declaration modifier
  ([#296](https://github.com/stjude-rust-labs/wdl/pull/296)).
* Added `braced_scope_span` and `heredoc_scope_span` methods to `AstNodeExt`
  ([#292](https://github.com/stjude-rust-labs/wdl/pull/292))
* Added constants for the task variable fields, task requirement names, and task hint names
  ([#265](https://github.com/stjude-rust-labs/wdl/pull/265)).
* Added `allows_nested_inputs` function to `Workflow`
  ([#241](https://github.com/stjude-rust-labs/wdl/pull/241)).
* `strip_whitespace()` method to `LiteralString` and `CommandSection` AST nodes
  ([#238](https://github.com/stjude-rust-labs/wdl/pull/238)).

#### Changed

* Reduced allocations in stripping whitespace from commands and multiline strings and provided
  unescaping of escape sequences ([#265](https://github.com/stjude-rust-labs/wdl/pull/265)).

#### Fixed

* Fixed a bug in `strip_whitespace` that left a trailing carriage return at the end of commands and
  multiline strings when using Windows line endings
  ([#291](https://github.com/stjude-rust-labs/wdl/pull/291)).
* Fixed bug in `strip_whitespace()` that erroneously stripped characters from the first line when it
  had content. Closed [issue #268](https://github.com/stjude-rust-labs/wdl/issues/268)
  ([#271](https://github.com/stjude-rust-labs/wdl/pull/271)).
* Fixed same #268 bug in mutliline strings as well as command sections
  ([#272](https://github.com/stjude-rust-labs/wdl/pull/272)).

## 0.9.0 - 10-22-2024

### Changed

* Refactored the AST token struct definitions to use macros
  ([#233](https://github.com/stjude-rust-labs/wdl/pull/233)).

## 0.8.0 - 10-16-2024

### Changed

* Introduce a guarantee that each CST element (node or token) has one and only one analogous AST
  element ([#133](https://github.com/stjude-rust-labs/wdl/pull/133))

#### Fixed

* Detect duplicate call inputs ([#199](https://github.com/stjude-rust-labs/wdl/pull/199)).
* Split hint section representation into `TaskHintsSection` and `WorkflowHintsSection` as workflow
  hints
  [do not support expressions](https://github.com/openwdl/wdl/blob/wdl-1.2/SPEC.md#workflow-hints)
  ([#176](https://github.com/stjude-rust-labs/wdl/pull/176))

## 0.7.1 - 09-16-2024

### Fixed

* updated to latest wdl-grammar (v0.8.0)

## 0.7.0 - 09-16-2024

### Added

* moved "except comment" logic from `wdl-lint` into `wdl-ast`. This is for future support of
  disabling certain diagnostics such as "unused import" and the like.
  ([#162](https://github.com/stjude-rust-labs/wdl/pull/162))

#### Changed

* Removed `span_of` function in favor of `AstNode` extension trait
  ([#163](https://github.com/stjude-rust-labs/wdl/pull/163)).

#### Fixed

* Fixed detection of duplicate aliased keys in a task `hints` section
  ([#170](https://github.com/stjude-rust-labs/wdl/pull/170)).
* Fixed ignoring duplicate task definitions for the "counts" validation
  ([#170](https://github.com/stjude-rust-labs/wdl/pull/170)).

## 0.6.0 - 08-22-2024

### Added

* Specified the MSRV for the crate ([#144](https://github.com/stjude-rust-labs/wdl/pull/144)).
* Add `as_*()` and `into_*()` methods for each enum item in `Expr` and `LiteralExpr`
  ([#142](https://github.com/stjude-rust-labs/wdl/pull/142)).
* Add parsing of `container` elements within `runtime` and `requirements` blocks according to the
  [current version of the WDL specification](https://github.com/openwdl/wdl/blob/wdl-1.2/SPEC.md#container)
  ([#142](https://github.com/stjude-rust-labs/wdl/pull/142)).

#### Fixed

* Added validation to ensure there is at most one placeholder option on a placeholder
  ([#159](https://github.com/stjude-rust-labs/wdl/pull/159)).
* Moved validation of import statements to `wdl-ast`
  ([#158](https://github.com/stjude-rust-labs/wdl/pull/158)).

#### Changed

* Section methods on `TaskDefinition` and `WorkflowDefinition` now return `Option` instead of
  iterator. ([#157](https://github.com/stjude-rust-labs/wdl/pull/157)).

## 0.5.0 - 07-17-2024

### Added

* Add support for `meta` and `parameter_meta` sections in struct definitions in WDL 1.2
  ([#127](https://github.com/stjude-rust-labs/wdl/pull/127)).
* Add support for omitting `input` keyword in call statement bodies in WDL 1.2
  ([#125](https://github.com/stjude-rust-labs/wdl/pull/125)).
* Add support for the `Directory` type in WDL 1.2
  ([#124](https://github.com/stjude-rust-labs/wdl/pull/124)).
* Add support for multi-line strings in WDL 1.2
  ([#123](https://github.com/stjude-rust-labs/wdl/pull/123)).
* Add support for `hints` sections in WDL 1.2
  ([#121](https://github.com/stjude-rust-labs/wdl/pull/121)).
* Add support for `requirements` sections in WDL 1.2
  ([#117](https://github.com/stjude-rust-labs/wdl/pull/117)).
* Add support for the exponentiation operator in WDL 1.2
  ([#111](https://github.com/stjude-rust-labs/wdl/pull/111)).

#### Changed

* Removed `Send` and `Sync` constraints from the `Visitor` trait
  ([#128](https://github.com/stjude-rust-labs/wdl/pull/128)).
* Changed the API for parsing documents; `Document::parse` now returns `(Document, Vec<Diagnostic>)`
  rather than a `Parse` type ([#110](https://github.com/stjude-rust-labs/wdl/pull/110)).
* The `Type` enumeration, and friends, in `wdl-ast` no longer implement `PartialOrd` and `Ord`;
  those implementations have moved to the sort lint rule
  ([#110](https://github.com/stjude-rust-labs/wdl/pull/110)).
* The `PartialEq` implementation of the `Type` enumeration, and friends, is now implemented in terms
  of WDL type equivalence and not by CST node equivalence
  ([#110](https://github.com/stjude-rust-labs/wdl/pull/110)).

## 0.4.0 - 06-28-2024

### Added

* Added a method to `ImportStatement` for deriving the namespace from the import URI
  ([#91](https://github.com/stjude-rust-labs/wdl/pull/91)).
* Added validation of unique names, such as task, struct, and declarations
  ([#91](https://github.com/stjude-rust-labs/wdl/pull/91)).

#### Fixed

* Fixed the validation diagnostics to be ordered by the start of the primary label
  ([#85](https://github.com/stjude-rust-labs/wdl/pull/85)).

#### Changed

* Refactored the `Visitor` trait and validation visitors so that they are not in a `v1` module
  ([#95](https://github.com/stjude-rust-labs/wdl/pull/95)).

## 0.3.0 - 06-13-2024

### Fixed

* Fixed the experimental parser validation to check negative numbers in metadata sections
  ([#66](https://github.com/stjude-rust-labs/wdl/pull/66)).

#### Added

* Added `parent` method to section representations in the experimental AST
  ([#70](https://github.com/stjude-rust-labs/wdl/pull/70)).
* Added validation rules for the experimental AST
  ([#65](https://github.com/stjude-rust-labs/wdl/pull/65)).
* Added a new experimental AST for the experimental parser; this implementation is currently
  feature-gated behind the `experimental` feature
  ([#64](https://github.com/stjude-rust-labs/wdl/pull/64)).

#### Changed

* Removed the old AST implementation in favor of new new parser; this also removes the
  `experimental` feature from the crate ([#79](https://github.com/stjude-rust-labs/wdl/pull/79)).
* Removed dependency on `miette` and `thiserror` in the experimental parser, re-exported key items
  from `wdl-grammar`'s experimental parser implementation, and changed errors to use `Diagnostic`
  ([#68](https://github.com/stjude-rust-labs/wdl/pull/68)).

## 0.2.0 - 5-31-2024

* Fix ignoring comments in expressions ([#23](https://github.com/stjude-rust-labs/wdl/pull/23)).

### Changed

* Conform to definition of body as outlined in #12 (#62, contributed by @a-frantz)
* Changes the singular `Group` feature of lint warnings to one or more `Tags` (#37, contributed by
  @a-frantz)

## 0.1.0 — 12-17-2023

### Added

* Adds the initial version of the crate.
