# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## Unreleased

### Fixed

* It is no longer a hard error to not have Node.js and `pagefind` installed when building WDL
  documentation. However, when these dependencies aren't met a warning is logged and the site's
  search bar will be non-functional
  ([#1581](https://github.com/stjude-rust-labs/sprocket/pull/1581)).

### Removed

* The `install_theme()`, `build_web_components()` and `build_stylesheet()` methods have all been
  removed. Run these steps manually before invoking `sprocket` if you are changing the CSS or JS of
  the `wdl-doc` crate. The corresponding commands to run from the `theme/` directory are
  `npm install`, `npm run build`, and `npx @tailwindcss/cli -i src/main.css -o dist/style.css`
  ([#1581](https://github.com/stjude-rust-labs/sprocket/pull/1581)).
* Removed the ability to supply a custom theme from a `DocsTreeBuilder` (methods `custom_theme()`
  and `maybe_custom_theme()`) ([#1581](https://github.com/stjude-rust-labs/sprocket/pull/1581)).

## 0.18.2 - 2026-12-09

### Changed

* The literal code for enums and structs now renders beneath their documentation content
  ([#1465](https://github.com/stjude-rust-labs/sprocket/pull/1465)).
* `pagefind` was updated to `1.6.0`
  ([#1479](https://github.com/stjude-rust-labs/sprocket/pull/1479)).

## 0.18.1 - 2026-11-18

## 0.18.0 - 2026-10-29

### Removed

* Experimental `enable_doc_comments` field of `Config` now that doc comments are stable
  ([#1304](https://github.com/stjude-rust-labs/sprocket/pull/1304)).

### Fixed

* Relative paths for configured index pages are now resolved relative to the root workspace
  ([#1304](https://github.com/stjude-rust-labs/sprocket/pull/1304)).

## 0.17.0 - 2026-10-07

## 0.16.2 - 2026-09-16

### Fixed

* CSS classes in authored Markdown HTML are preserved in generated documentation pages
  ([#1167](https://github.com/stjude-rust-labs/sprocket/pull/1167)).

## 0.16.1 - 2026-08-26

### Fixed

* Task and workflow pages no longer render an empty Outputs section when no outputs are declared
  ([#199](https://github.com/stjude-rust-labs/sprocket/issues/199)).

## 0.16.0 - 2026-08-05

## 0.15.3 - 2026-07-15

## 0.15.2 - 2026-06-26

## 0.15.1 - 2026-06-03

## 0.15.0 - 2026-05-14

## 0.14.1 - 2026-04-22

### Fixed

* Large logos will no longer break the layout
  ([#789](https://github.com/stjude-rust-labs/sprocket/pull/789)).

## 0.14.0 - 2026-04-02

### Changed

* `homepage` has been renamed to `index_page` to disambiguate it from `homepage_url`
  ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).
* `additional_javascript` has been generalized to `additional_html` and now supports inserting HTML
  in multiple locations at once ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).
* `init_on_full_directory` configuration field has been removed. The "Full Directory" view is now
  always the initial view ([#675](https://github.com/stjude-rust-labs/sprocket/pull/675)).

## 0.13.0 - 2026-03-12

### Added

* Added doc comment support for workflows and tasks
  ([#656](https://github.com/stjude-rust-labs/sprocket/pull/656))
* Added content-aware search backed by [Pagefind](https://pagefind.app/)
  ([#616](https://github.com/stjude-rust-labs/sprocket/pull/616)).

#### Fixed

* Line breaks in doc comments (including preambles) are now preserved
  ([#653](https://github.com/stjude-rust-labs/sprocket/pull/653)).

## 0.12.1 - 2026-02-12

### Dependencies

* Bumps dependencies.

## 0.12.0 - 02-11-2026

### Added

* Added `DocError` for concrete error reporting
  ([#559](https://github.com/stjude-rust-labs/sprocket/pull/559))
* Added support for enumerations ([#551](https://github.com/stjude-rust-labs/sprocket/pull/551))
* Added support for `meta`/`parameter_meta` sections on structs in WDL >=v1.2
  ([#551](https://github.com/stjude-rust-labs/sprocket/pull/551))
* Added experimental support for documentation comments on enumerations and structs
  ([#551](https://github.com/stjude-rust-labs/sprocket/pull/551)). The
  [design discussion](https://github.com/openwdl/wdl/issues/757) is still ongoing, so this feature
  is subject to change.

#### Changed

* Literal workflow names get code formatting in the H1 header. Explicitly named workflow headers are
  unchanged ([#619](https://github.com/stjude-rust-labs/sprocket/pull/619)).
* Moved the Table of Contents of index pages to the top (above user markdown)
  ([#619](https://github.com/stjude-rust-labs/sprocket/pull/619)).
* Documents with analysis errors will now **fail** to prevent invalid documentation (See
  [#555](https://github.com/stjude-rust-labs/sprocket/issues/555))
  ([#559](https://github.com/stjude-rust-labs/sprocket/pull/559))

#### Fixed

* The Unix/Windows toggle selection now persists between page navs
  ([#619](https://github.com/stjude-rust-labs/sprocket/pull/619)).

## 0.11.0 - 01-12-2026

### Added

* Added documentation generation placeholder for WDL enumerations in preparation for WDL v1.3
  ([#445](https://github.com/stjude-rust-labs/sprocket/pull/445)).

#### Fixed

* Dark mode is now properly initialized by default
  ([#478](https://github.com/stjude-rust-labs/sprocket/pull/478)).

## 0.10.0 - 11-21-2025

## 0.9.0 - 10-14-2025

### Added

* Added a toggle for dark/light mode switching
  ([#367](https://github.com/stjude-rust-labs/sprocket/pull/367)).

#### Changed

* WDL documents with analysis errors **but not parse errors** can now be processed
  ([#402](https://github.com/stjude-rust-labs/sprocket/pull/402)).
  * prior to this, analysis errors prevented processing

## 0.8.0 - 09-15-2025

### Changed

* A JavaScript file can be provided that will be read and have its contents embedded in the HTML
  source of each page ([#591](https://github.com/stjude-rust-labs/wdl/pull/591)).
* The initial left sidebar view is now set to the "Full Directory" view instead of the "Workflows"
  view and is also now configurable ([#591](https://github.com/stjude-rust-labs/wdl/pull/591)).

## 0.7.0 - 08-13-2025

### Added

* Added support for ignorefiles, although by default it is not enabled
  ([#565](https://github.com/stjude-rust-labs/wdl/pull/565)).
* Custom logo support for the top of the left sidebar
  ([#559](https://github.com/stjude-rust-labs/wdl/pull/559)).

#### Removed

* Removed "smooth" left sidebar scroll animation. Scrolling the current page into view is now
  instant ([#571](https://github.com/stjude-rust-labs/wdl/pull/571)).

## 0.6.0 - 07-31-2025

### Changed

* `sprocket run --name` changed to `sprocket run --entrypoint` to match downstream API change
  ([#550](https://github.com/stjude-rust-labs/wdl/pull/550)).

## 0.5.0 - 07-09-2025

### Added

* `wdl-doc` crate is feature-complete-enough for a beta release :tada:
  ([#339](https://github.com/stjude-rust-labs/wdl/pull/339)).

## 0.4.0 - 05-27-2025

### Dependencies

* Bumps dependencies.

## 0.3.2 - 05-05-2025

### Dependencies

* Bumps dependencies.

## 0.3.1 - 05-02-2025

_A patch bump was required because an error was made during the release of `wdl` v0.13.0 regarding
dependencies._

## 0.3.0 - 05-01-2025

### Dependencies

* Bumps dependencies.

## 0.2.0 - 04-01-2025

### Added

* Basic CSS styling using TailwindCSS ([#262](https://github.com/stjude-rust-labs/wdl/pull/262)).

#### Changed

* Updated to use new `wdl-ast` API ([#355](https://github.com/stjude-rust-labs/wdl/pull/355)).
* Updated to Rust 2024 edition ([#353](https://github.com/stjude-rust-labs/wdl/pull/353)).
* `wdl-doc` crate is now implemented using a `DocsTree` struct which simplifies the API of doc
  generation ([#262](https://github.com/stjude-rust-labs/wdl/pull/262)).

## 0.1.0 - 01-17-2025

### Added

* `wdl-doc` crate for documenting WDL codebases
  ([#258](https://github.com/stjude-rust-labs/wdl/pull/248)).
