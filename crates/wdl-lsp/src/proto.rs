//! Helper functions from converting to and from LSP structures

use std::collections::HashMap;
use std::sync::LazyLock;

use anyhow::Context;
use anyhow::Result;
use async_lsp::lsp_types::Diagnostic;
use async_lsp::lsp_types::DiagnosticRelatedInformation;
use async_lsp::lsp_types::DiagnosticSeverity;
use async_lsp::lsp_types::DiagnosticTag;
use async_lsp::lsp_types::DocumentDiagnosticParams;
use async_lsp::lsp_types::DocumentDiagnosticReport;
use async_lsp::lsp_types::DocumentDiagnosticReportResult;
use async_lsp::lsp_types::FullDocumentDiagnosticReport;
use async_lsp::lsp_types::Location;
use async_lsp::lsp_types::NumberOrString;
use async_lsp::lsp_types::Position;
use async_lsp::lsp_types::Range;
use async_lsp::lsp_types::RelatedFullDocumentDiagnosticReport;
use async_lsp::lsp_types::RelatedUnchangedDocumentDiagnosticReport;
use async_lsp::lsp_types::UnchangedDocumentDiagnosticReport;
use async_lsp::lsp_types::WorkspaceDiagnosticParams;
use async_lsp::lsp_types::WorkspaceDiagnosticReport;
use async_lsp::lsp_types::WorkspaceDiagnosticReportResult;
use async_lsp::lsp_types::WorkspaceDocumentDiagnosticReport;
use async_lsp::lsp_types::WorkspaceFullDocumentDiagnosticReport;
use async_lsp::lsp_types::WorkspaceUnchangedDocumentDiagnosticReport;
use line_index::LineIndex;
use line_index::WideEncoding;
use tracing::debug;
use url::Url;
use wdl_analysis::AnalysisResult;
use wdl_ast::Severity;
use wdl_ast::Span;
use wdl_lint::Config;
use wdl_lint::Tag;

/// Converts a file byte offset to an LSP position.
pub fn position(index: &LineIndex, offset: usize) -> Result<Position> {
    let line_col = index
        .try_line_col(offset.try_into()?)
        .context("invalid line column")?;
    let line_col = index
        .to_wide(WideEncoding::Utf16, line_col)
        .with_context(|| {
            format!(
                "invalid line column: {line}:{column}",
                line = line_col.line,
                column = line_col.col
            )
        })?;

    Ok(Position::new(line_col.line, line_col.col))
}

/// Converts a diagnostic span into an LSP range.
pub fn range_from_span(index: &LineIndex, span: Span) -> Result<Range> {
    Ok(Range::new(
        position(index, span.start())?,
        position(index, span.end())?,
    ))
}

/// Rules that indicate the usage of a deprecated language feature.
static DEPRECATED_RULES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    wdl_analysis::rules()
        .iter()
        .filter_map(|r| {
            if r.id().starts_with("Deprecated") {
                Some(r.id())
            } else {
                None
            }
        })
        .chain(wdl_lint::rules(&Config::default()).iter().filter_map(|r| {
            if r.tags().contains(Tag::Deprecated) {
                Some(r.id())
            } else {
                None
            }
        }))
        .collect()
});

/// Rules that indicate unused/unnecessary code.
static UNNECESSARY_RULES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    wdl_analysis::rules()
        .iter()
        .filter_map(|r| {
            if r.id().starts_with("Unused")
                || r.id().starts_with("Unnecessary")
                || r.id().starts_with("Meaningless")
            {
                Some(r.id())
            } else {
                None
            }
        })
        .collect()
});

/// Converts a WDL diagnostic into an LSP diagnostic.
pub fn diagnostic(
    uri: &Url,
    index: &LineIndex,
    source: &str,
    diagnostic: &wdl_ast::Diagnostic,
) -> Result<Diagnostic> {
    let mut labels = diagnostic.labels();

    let range = labels
        .next()
        .map(|label| range_from_span(index, label.span()))
        .transpose()?;

    let severity = match diagnostic.severity() {
        Severity::Error => DiagnosticSeverity::ERROR,
        Severity::Warning => DiagnosticSeverity::WARNING,
        Severity::Note => DiagnosticSeverity::INFORMATION,
    };

    let (code, tag) = if let Some(id) = diagnostic.rule() {
        let code = NumberOrString::String(id.to_string());
        let tag = if DEPRECATED_RULES.contains(&id) {
            Some(DiagnosticTag::DEPRECATED)
        } else if UNNECESSARY_RULES.contains(&id) {
            Some(DiagnosticTag::UNNECESSARY)
        } else {
            None
        };

        (Some(code), tag)
    } else {
        (None, None)
    };

    let message = diagnostic.message().to_string();

    let mut related: Vec<_> = labels
        .map(|label| {
            Ok(DiagnosticRelatedInformation {
                location: Location::new(uri.clone(), range_from_span(index, label.span())?),
                message: label.message().to_string(),
            })
        })
        .collect::<Result<_>>()?;

    if let Some(fix) = diagnostic.fix()
        && let Some(span) = diagnostic.labels().next().map(|l| l.span())
    {
        related.push(DiagnosticRelatedInformation {
            location: Location::new(uri.clone(), range_from_span(index, span)?),
            message: format!("fix: {fix}"),
        });
    }

    Ok(Diagnostic::new(
        range.unwrap_or_default(),
        Some(severity),
        code,
        Some(source.to_owned()),
        message,
        Some(related),
        tag.map(|tag| vec![tag]),
    ))
}

/// Converts analysis results into an LSP document diagnostic report.
pub fn analysis_document_diagnostic_report(
    params: DocumentDiagnosticParams,
    results: Vec<AnalysisResult>,
    source: &str,
    mut matcher: Option<&mut wdl_lint::BaselineMatcher<'_>>,
) -> Option<DocumentDiagnosticReportResult> {
    let result = results
        .iter()
        .find(|r| r.document().uri().as_ref() == &params.text_document.uri)?;

    document_diagnostic_report(
        params,
        result.document().id().as_ref(),
        result.document().diagnostics(),
        source,
        result.lines().expect("should have line index"),
        move |d| {
            if let Some(matcher) = &mut matcher {
                return !matcher.is_suppressed(d, result.document());
            }
            true
        },
    )
    .ok()
}

/// Converts a collection of [`Diagnostic`]s into an LSP document diagnostic
/// report.
///
/// [`Diagnostic`]: wdl_ast::Diagnostic
pub fn document_diagnostic_report<'a, F>(
    params: DocumentDiagnosticParams,
    result_id: &str,
    diagnostics: impl IntoIterator<Item = &'a wdl_ast::Diagnostic>,
    source: &str,
    lines: &LineIndex,
    mut filter: F,
) -> Result<DocumentDiagnosticReportResult>
where
    F: FnMut(&'a wdl_ast::Diagnostic) -> bool,
{
    if let Some(previous) = params.previous_result_id {
        if previous == result_id {
            debug!(
                "diagnostics for document `{uri}` have not changed (client has latest)",
                uri = params.text_document.uri,
            );
            return Ok(DocumentDiagnosticReportResult::Report(
                DocumentDiagnosticReport::Unchanged(RelatedUnchangedDocumentDiagnosticReport {
                    related_documents: None,
                    unchanged_document_diagnostic_report: UnchangedDocumentDiagnosticReport {
                        result_id: previous,
                    },
                }),
            ));
        }

        debug!(
            "diagnostics for document `{uri}` have changed since last client request",
            uri = params.text_document.uri
        );
    }

    let items = diagnostics
        .into_iter()
        .filter(|d| filter(d))
        .map(|d| diagnostic(&params.text_document.uri, lines, source, d))
        .collect::<Result<Vec<_>>>()?;

    Ok(DocumentDiagnosticReportResult::Report(
        DocumentDiagnosticReport::Full(RelatedFullDocumentDiagnosticReport {
            related_documents: None,
            full_document_diagnostic_report: FullDocumentDiagnosticReport {
                result_id: Some(result_id.to_string()),
                items,
            },
        }),
    ))
}

/// Converts analysis results into an LSP workspace diagnostic report.
pub fn workspace_diagnostic_report(
    params: WorkspaceDiagnosticParams,
    results: Vec<AnalysisResult>,
    source: &str,
    mut matcher: Option<&mut wdl_lint::BaselineMatcher<'_>>,
) -> WorkspaceDiagnosticReportResult {
    let ids = params
        .previous_result_ids
        .into_iter()
        .map(|id| (id.uri, id.value))
        .collect::<HashMap<_, _>>();

    let mut items = Vec::new();
    for result in results {
        // Only store local file results
        if result.document().uri().scheme() != "file" {
            continue;
        }

        if let Some(previous) = ids.get(&*result.document().uri())
            && previous == result.document().id().as_ref()
        {
            debug!(
                "diagnostics for document `{uri}` have not changed (client has latest)",
                uri = result.document().uri(),
            );

            items.push(WorkspaceDocumentDiagnosticReport::Unchanged(
                WorkspaceUnchangedDocumentDiagnosticReport {
                    uri: result.document().uri().as_ref().clone(),
                    version: result.version().map(|v| v as i64),
                    unchanged_document_diagnostic_report: UnchangedDocumentDiagnosticReport {
                        result_id: result.document().id().as_ref().clone(),
                    },
                },
            ));
            continue;
        }

        debug!(
            "diagnostics for document `{uri}` have changed since last client request",
            uri = result.document().uri()
        );

        let diagnostics = result
            .document()
            .diagnostics()
            .filter(|d| {
                if let Some(matcher) = &mut matcher {
                    return !matcher.is_suppressed(d, result.document());
                }
                true
            })
            .filter_map(|d| {
                diagnostic(
                    &result.document().uri(),
                    result.lines().expect("should have line index"),
                    source,
                    d,
                )
                .ok()
            })
            .collect();

        items.push(WorkspaceDocumentDiagnosticReport::Full(
            WorkspaceFullDocumentDiagnosticReport {
                uri: result.document().uri().as_ref().clone(),
                version: result.version().map(|v| v as i64),
                full_document_diagnostic_report: FullDocumentDiagnosticReport {
                    result_id: Some(result.document().id().as_ref().clone()),
                    items: diagnostics,
                },
            },
        ))
    }

    WorkspaceDiagnosticReportResult::Report(WorkspaceDiagnosticReport { items })
}
