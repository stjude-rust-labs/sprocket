//! Handler for `textDocument/diagnostic` requests in Sprocket test YAML files.

use anyhow::Result;
use async_lsp::lsp_types::DocumentDiagnosticParams;
use async_lsp::lsp_types::DocumentDiagnosticReport;
use async_lsp::lsp_types::DocumentDiagnosticReportResult;
use async_lsp::lsp_types::RelatedFullDocumentDiagnosticReport;

use crate::ServerOptions;
use crate::proto::document_diagnostic_report;
use crate::server::ServerState;

/// Create an empty diagnostic report.
fn empty_diagnostics() -> DocumentDiagnosticReportResult {
    DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(
        RelatedFullDocumentDiagnosticReport::default(),
    ))
}

/// Computes the diagnostic report for the given Sprocket test YAML, if
/// applicable.
///
/// Implementation of [`textDocument/diagnostic`]
///
/// [`textDocument/diagnostic`]: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocument_diagnostic
pub async fn document_diagnostic<S>(
    params: DocumentDiagnosticParams,
    state: &ServerState<S>,
    options: &ServerOptions,
) -> Result<DocumentDiagnosticReportResult> {
    let Some(result) = state
        .test_yamls
        .analyze_document(params.text_document.uri.clone(), &state.config.analyzer)
        .await?
    else {
        return Ok(empty_diagnostics());
    };

    document_diagnostic_report(
        params,
        &result.id,
        result.diagnostics.iter(),
        &options.name,
        &result.document.lines,
        |_| true,
    )
}
