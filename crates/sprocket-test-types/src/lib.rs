//! Facilities for unit testing WDL documents.

use std::collections::BTreeMap;
use std::collections::HashSet;

use anyhow::Result;
use indexmap::IndexMap;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
mod assertions;
pub use assertions::*;
mod inputs;
pub mod yaml;

use wdl_analysis::Diagnostics;
use wdl_analysis::Document;
use wdl_ast::Diagnostic;
use wdl_ast::Span;

use crate::assertions::RawAssertions;
use crate::inputs::InputMatrix;
use crate::yaml::MaybeMap;
use crate::yaml::Spanned;
use crate::yaml::SpannedField;
use crate::yaml::spanned_fields;

/// Convert a [`serde_saphyr::Span`] to our [`Span`] type.
pub(crate) fn convert_yaml_span(span: serde_saphyr::Span) -> Span {
    // SAFETY: `serde-saphyr` guarantees that byte-level information is
    // available         when parsing from a string, which we always do.
    Span::new(
        span.byte_offset().expect("byte info should be available") as usize,
        span.byte_len().expect("byte info should be available") as usize,
    )
}

/// The parser encountered an unknown field.
fn unknown_field(span: serde_saphyr::Span, field: &str) -> Diagnostic {
    Diagnostic::warning(format!("unknown field `{field}`")).with_highlight(convert_yaml_span(span))
}

/// A target has multiple test definitions with the same name.
fn duplicate_test_definition(first: &Spanned<Value>, duplicate: &Spanned<Value>) -> Diagnostic {
    let Value::String(name) = &first.0.value else {
        unreachable!("should be validated beforehand")
    };
    Diagnostic::error(format!("the name `{name}` is defined multiple times"))
        .with_label(
            "first definition here",
            convert_yaml_span(first.0.defined.span()),
        )
        .with_label(
            format!("`{name}` redefined here",),
            convert_yaml_span(duplicate.0.defined.span()),
        )
}

/// The parser expected a YAML mapping.
fn expected_mapping(field: &Spanned<String>) -> Diagnostic {
    Diagnostic::error(format!(
        "expected a mapping of values in field `{}`",
        field.0.value
    ))
    .with_highlight(convert_yaml_span(field.0.defined.span()))
}

/// Collection of tests for an entire WDL document.
#[derive(Clone, Debug, JsonSchema)]
#[schemars(transparent)]
pub struct DocumentTests {
    /// Tasks or Workflows with test definitions.
    ///
    /// Each task or workflow may have one or more test definitions.
    pub targets: IndexMap<Spanned<String>, Vec<TestDefinition>>,
}

impl DocumentTests {
    /// Attempt to parse a [`DocumentTests`] from a YAML source string.
    pub fn parse(source: &str, diagnostics: &mut Diagnostics) -> Option<Self> {
        #[derive(Debug, Deserialize)]
        #[serde(transparent)]
        struct RawDocumentTests {
            pub targets: IndexMap<Spanned<String>, Vec<Spanned<RawTestDefinition>>>,
        }

        let raw: RawDocumentTests = match serde_saphyr::from_str(source) {
            Ok(map) => map,
            Err(_e) => {
                // TODO(serial): create nice diagnostics from serde-saphyr
                // errors
                diagnostics.add(Diagnostic::error(
                    "expected test document to be a YAML mapping from target names to test \
                     definitions",
                ));
                return None;
            }
        };

        let mut document_tests = DocumentTests {
            targets: IndexMap::with_capacity(raw.targets.len()),
        };

        for (target, definitions) in raw.targets {
            let mut definition_names = HashSet::new();
            let mut parsed_definitions = Vec::with_capacity(definitions.len());
            for definition_val in definitions {
                let name_span = definition_val
                    .0
                    .value
                    .name
                    .as_ref()
                    .map(|name| name.value.clone());
                if let Some(test_definition) = TestDefinition::parse(definition_val, diagnostics) {
                    // SAFETY: The parse would fail if no name was provided
                    let name_span = name_span.unwrap();
                    if definition_names.insert(name_span.clone()) {
                        parsed_definitions.push(test_definition);
                    } else {
                        diagnostics.add(duplicate_test_definition(
                            definition_names
                                .get(&name_span)
                                .expect("just verified it exists"),
                            &name_span,
                        ));
                    }
                }
            }

            document_tests.targets.insert(target, parsed_definitions);
        }

        Some(document_tests)
    }

    /// Validate the test definition against the associated WDL document.
    pub fn validate(&self, associated_wdl: &Document) -> Result<(), Diagnostics> {
        let mut diagnostics = Diagnostics::default();

        for (target, definitions) in &self.targets {
            let target_callable = match associated_wdl.callable_by_name(&target.0.value) {
                Some(callable) => callable,
                None => {
                    diagnostics.add(
                        Diagnostic::error(format!(
                            "no target named `{name}` in `{path}`",
                            name = target.0.value,
                            path = associated_wdl.path()
                        ))
                        .with_highlight(convert_yaml_span(target.0.defined.span())),
                    );
                    continue;
                }
            };

            for definition in definitions {
                definition
                    .assertions
                    .validate(target_callable, &mut diagnostics);
            }
        }

        if diagnostics.is_empty() {
            Ok(())
        } else {
            Err(diagnostics)
        }
    }
}

/// A test definition. Defines at least a single execution, but may define many
/// executions.
#[derive(Clone, Debug, JsonSchema)]
pub struct TestDefinition {
    /// Name for the test.
    #[schemars(length(min = 1), pattern("^[A-Za-z0-9_-]+$"))]
    pub name: Spanned<String>,
    /// Any tags associated with the test.
    #[schemars(default)]
    pub tags: HashSet<String>,
    /// Matrix of inputs to combinatorially execute.
    #[schemars(default)]
    pub inputs: InputMatrix,
    /// Assertions (shared for all executions).
    ///
    /// If no assertions defined, it is assumed that failing execution for any
    /// reason is considered a test fail.
    #[schemars(default)]
    pub assertions: Assertions,
}

spanned_fields! {
    #[derive(Debug)]
    struct RawTestDefinition {
        name: Option<SpannedField<Spanned<Value>>>,
        tags: Option<SpannedField<Value>>,
        inputs: Option<SpannedField<MaybeMap<MaybeMap<Value>>>>,
        assertions: Option<SpannedField<RawAssertions>>,
    }
}

impl TestDefinition {
    /// Attempt to parse a [`TestDefinition`] within the given callable
    /// `target`.
    fn parse(raw: Spanned<RawTestDefinition>, diagnostics: &mut Diagnostics) -> Option<Self> {
        let parsed_name = match raw.0.value.name {
            Some(raw_name) => {
                let Value::String(name) = raw_name.value.0.value else {
                    diagnostics.add(
                        Diagnostic::error("`name` must be a string")
                            .with_highlight(convert_yaml_span(raw_name.value.0.defined.span())),
                    );
                    return None;
                };
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    diagnostics.add(
                        Diagnostic::error("invalid test name")
                            .with_highlight(convert_yaml_span(raw_name.value.0.defined.span()))
                            .with_help(
                                "test names must be nonempty and contain only ASCII letters, \
                                 digits, '-' or '_'",
                            ),
                    );
                    return None;
                }
                Some(Spanned(serde_saphyr::Spanned {
                    value: name,
                    defined: raw_name.value.0.defined,
                    referenced: raw_name.value.0.referenced,
                }))
            }
            None => None,
        };

        let parsed_tags = match raw.0.value.tags {
            Some(tags) => match serde_json::from_value::<HashSet<String>>(tags.value) {
                Ok(tags) => tags,
                Err(e) => {
                    diagnostics.add(Diagnostic::error("invalid tags").with_help(e.to_string()));
                    HashSet::new()
                }
            },
            None => HashSet::new(),
        };
        let parsed_inputs = match raw.0.value.inputs {
            Some(inputs) => match InputMatrix::parse(inputs) {
                Ok(inputs) => inputs,
                Err(d) => {
                    diagnostics.extend(d);
                    InputMatrix::default()
                }
            },
            None => InputMatrix::default(),
        };
        let parsed_assertions = raw
            .0
            .value
            .assertions
            .map(|assertions| Assertions::parse(assertions.value, diagnostics))
            .unwrap_or_default();

        for (unknown, _) in raw.0.value.unknown_fields {
            diagnostics.add(unknown_field(unknown.0.defined.span(), &unknown.0.value));
        }

        let Some(name) = parsed_name else {
            diagnostics.add(
                Diagnostic::error("missing required field `name`")
                    .with_highlight(convert_yaml_span(raw.0.defined.span())),
            );
            return None;
        };

        Some(Self {
            name,
            tags: parsed_tags,
            inputs: parsed_inputs,
            assertions: parsed_assertions,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::path::PathBuf;

    use schemars::schema_for;
    use wdl_analysis::Analyzer;
    use wdl_analysis::path_to_uri;

    use super::*;

    fn json_schema_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("jsonschemas")
            .join("sprocket-test.json")
    }

    fn json_schema() -> String {
        std::fs::read_to_string(json_schema_path()).unwrap()
    }

    fn full_test_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("full-test.yaml")
    }

    #[test]
    fn public_schema_up_to_date() {
        let current_schema = schema_for!(DocumentTests);
        let current_schema_pretty = serde_json::to_string_pretty(&current_schema).unwrap();

        pretty_assertions::assert_eq!(
            current_schema_pretty,
            json_schema().trim(),
            "The `sprocket test` schema at `{}` is out of date! Update it with the output of \
             `sprocket test schema`.",
            json_schema_path().display()
        );
    }

    #[test]
    fn schema_matches_config() {
        let config_str = std::fs::read_to_string(full_test_path()).unwrap();

        let schema = serde_yaml_ng::from_str::<Value>(&json_schema()).unwrap();
        let config = serde_yaml_ng::from_str::<Value>(&config_str).unwrap();

        let mut failed = false;
        let validator = jsonschema::draft202012::new(&schema).unwrap();
        for error in validator.iter_errors(&config) {
            failed = true;
            eprintln!("{error}");
        }
        assert!(
            !failed,
            "the generated schema does not match the current `TestDefinition` spec!"
        );
    }

    #[test]
    fn input_validation_fails_rejects_a_quoted_boolean() {
        let source = r#"
main:
  - name: check
    assertions:
      input_validation_fails: "true"
      should_fail: true
"#;
        let mut diagnostics = Diagnostics::default();
        let tests = DocumentTests::parse(source, &mut diagnostics).unwrap();
        let assertions = &tests.targets[0][0].assertions;
        assert!(assertions.input_validation_fails.is_none());
        assert!(assertions.should_fail());
        let mut errors = diagnostics.iter();
        let error = errors.next().unwrap();
        assert!(error.severity().is_error());
        assert_eq!(
            error.help(),
            Some("`input_validation_fails` must be a `boolean`, found `string`")
        );
        assert!(errors.next().is_none());
    }

    #[tokio::test]
    async fn input_validation_fails_requires_a_workflow_only_when_enabled() {
        let analyzer = Analyzer::default();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/targets.wdl");
        analyzer
            .add_document(path_to_uri(path).unwrap())
            .await
            .unwrap();
        let results = analyzer.analyze(()).await.unwrap();
        let document = results[0].document();
        assert!(!document.has_errors());

        for (target, enabled, valid) in [
            ("main", true, true),
            ("greet", false, true),
            ("greet", true, false),
        ] {
            let source = format!(
                "{target}:\n  - name: check\n    assertions:\n      input_validation_fails: \
                 {enabled}"
            );
            let mut diagnostics = Diagnostics::default();
            let tests = DocumentTests::parse(&source, &mut diagnostics).unwrap();
            assert!(diagnostics.is_empty());
            assert_eq!(tests.validate(document).is_ok(), valid, "{source}");
        }
    }

    #[test]
    fn test_name_validation_matches_schema() {
        let schema = serde_json::to_value(schema_for!(DocumentTests)).unwrap();
        let validator = jsonschema::draft202012::new(&schema).unwrap();
        for (names, valid) in [
            (
                vec![
                    "abc",
                    "ABC_123-x",
                    "_",
                    "-",
                    "123",
                    "Foo",
                    "foo",
                    "CON",
                    "NUL",
                ],
                true,
            ),
            (
                vec![
                    "",
                    ".",
                    "..",
                    "/tmp/x",
                    "../x",
                    "a/b",
                    "a\\b",
                    "C:\\x",
                    "two words",
                    " ",
                    "a\t",
                    "a\n",
                    "a\r",
                    "a\r\n",
                    "a\u{2028}",
                    "a\u{2029}",
                    "é",
                    "测试",
                ],
                false,
            ),
        ] {
            for name in names {
                let source = format!(
                    "main:\n  - name: {}\n",
                    serde_json::to_string(name).unwrap()
                );
                let mut diagnostics = Diagnostics::default();
                let parsed = DocumentTests::parse(&source, &mut diagnostics).unwrap();
                assert_eq!(!diagnostics.has_errors(), valid, "parser: {name:?}");
                let config = serde_json::json!({"main": [{"name": name}]});
                assert_eq!(validator.is_valid(&config), valid, "schema: {name:?}");
                let definitions = parsed.targets.values().next().unwrap();
                if valid {
                    assert!(diagnostics.is_empty());
                    assert_eq!(definitions.len(), 1);
                    assert_eq!(definitions[0].name.0.value, name);
                } else {
                    assert!(definitions.is_empty(), "{name:?}");
                }
            }
        }
    }

    #[test]
    fn invalid_test_name_is_excluded_with_diagnostic() {
        let source = "main:\n  - name: valid\n  - name: \"../escape\"\n";
        let mut diagnostics = Diagnostics::default();
        let parsed = DocumentTests::parse(source, &mut diagnostics).unwrap();
        let definitions = parsed.targets.values().next().unwrap();
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].name.0.value, "valid");
        assert!(diagnostics.has_errors());
        let diagnostic = diagnostics.iter().next().unwrap();
        assert!(diagnostic.severity().is_error());
        assert_eq!(
            diagnostic.labels().next().unwrap().span(),
            Span::new(source.find("\"../escape\"").unwrap(), "\"../escape\"".len()),
        );
    }
}
