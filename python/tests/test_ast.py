import pytest

from sprocket_bio.ast import Ast, Document, Version, VersionStatement
from sprocket_bio.grammar import Severity, SupportedVersion
from sprocket_bio.grammar.version import V1

# `999.0` is not a real WDL version, so parsing this requires a fallback.
UNSUPPORTED_VERSION_SOURCE = """\
version 999.0

workflow test {}
"""


def test_document_parse() -> None:
    document, diagnostics = Document.parse("version 1.1", None)

    assert diagnostics == []

    statement = document.version_statement()
    assert isinstance(statement, VersionStatement)
    assert isinstance(statement.version(), Version)

    match document.ast():
        case Ast.V1(ast):
            assert ast.items() == []
        case _:
            pytest.fail("should be a V1 AST")


def test_document_parse_missing_version_statement() -> None:
    document, [diagnostic] = Document.parse("", None)

    assert diagnostic.severity is Severity.ERROR
    assert "missing version statement" in diagnostic.message

    assert document.version_statement() is None
    assert isinstance(document.ast(), Ast.Unsupported)


def test_document_parse_unsupported_version() -> None:
    document, [diagnostic] = Document.parse(UNSUPPORTED_VERSION_SOURCE, None)

    assert diagnostic.severity is Severity.ERROR
    assert "unsupported WDL version" in diagnostic.message

    # The statement is still present, even though its version is not recognized.
    assert document.version_statement() is not None
    assert isinstance(document.ast(), Ast.Unsupported)

    # A fallback of `None` is equivalent to calling `ast()`.
    assert isinstance(document.ast_with_version_fallback(None), Ast.Unsupported)


def test_document_version_fallback() -> None:
    fallback_version = SupportedVersion.V1(V1.ZERO)

    document, diagnostics = Document.parse(UNSUPPORTED_VERSION_SOURCE, fallback_version)

    assert diagnostics == []

    # The fallback given to `parse()` is not remembered by the document.
    assert isinstance(document.ast(), Ast.Unsupported)

    match document.ast_with_version_fallback(fallback_version):
        case Ast.V1(ast):
            assert len(ast.workflows()) == 1
        case _:
            pytest.fail("should be a V1 AST")
