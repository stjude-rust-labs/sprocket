"""Tests that `#[ast]` and `#[ast_methods]` generate working Python bindings.

These cover each kind of binding the macros can generate, rather than every AST element.
"""

import pytest

from sprocket_bio.ast import Ast, AstNode, AstToken, Document, v1

SOURCE = """\
version 1.2

struct Person {
    String name
    Int? age
}

task greet {
    input {
        String greeting
        Int count = 1 + 2
    }

    command <<<
        echo "~{greeting}"
    >>>
}

workflow test {
    if (true) {
        call greet
    } else {
        call greet as other
    }
}
"""


@pytest.fixture
def ast() -> v1.Ast:
    document, [] = Document.parse(SOURCE, None)

    match document.ast():
        case Ast.V1(ast):
            return ast
        case _:
            pytest.fail("should be a V1 AST")


def test_node_struct(ast: v1.Ast) -> None:
    [struct] = ast.structs()

    assert isinstance(struct, v1.StructDefinition)
    assert isinstance(struct, AstNode)
    assert not isinstance(struct, AstToken)


def test_token_struct(ast: v1.Ast) -> None:
    [struct] = ast.structs()
    keyword = struct.keyword()

    assert isinstance(keyword, v1.StructKeyword)
    assert isinstance(keyword, AstToken)
    assert not isinstance(keyword, AstNode)


def test_struct_eq(ast: v1.Ast) -> None:
    [struct] = ast.structs()
    [same_struct] = ast.structs()
    name, age = struct.members()

    # Each call creates a new Python object, but they refer to the same node.
    assert struct is not same_struct
    assert struct == same_struct
    assert name != age


def test_str(ast: v1.Ast) -> None:
    [struct] = ast.structs()

    # A node struct, a token struct, and an enum.
    assert str(struct).startswith("struct Person {")
    assert str(struct.keyword()) == "struct"
    assert [str(member.ty()) for member in struct.members()] == ["String", "Int?"]


def test_union_enum_match(ast: v1.Ast) -> None:
    match ast.items():
        case [
            v1.DocumentItem.Struct(struct),
            v1.DocumentItem.Task(task),
            v1.DocumentItem.Workflow(workflow),
        ]:
            assert [struct] == ast.structs()
            assert [task] == ast.tasks()
            assert [workflow] == ast.workflows()
        case items:
            pytest.fail(f"unexpected document items: {items}")


def test_union_enum_new(ast: v1.Ast) -> None:
    [task] = ast.tasks()
    [struct_item, task_item, _] = ast.items()

    item = v1.DocumentItem.Task(task)

    assert isinstance(item, v1.DocumentItem)
    assert item == task_item
    assert item != struct_item


def test_union_enum_methods(ast: v1.Ast) -> None:
    [task] = ast.tasks()
    section = task.input()
    assert section is not None

    [unbound, bound] = section.declarations()
    assert isinstance(unbound, v1.Decl.Unbound)
    assert isinstance(bound, v1.Decl.Bound)

    # These methods are defined on `Decl` itself, not on its variants' contents.
    assert str(unbound.ty()) == "String"
    assert str(bound.ty()) == "Int"


def test_unit_enum(ast: v1.Ast) -> None:
    [workflow] = ast.workflows()
    [statement] = workflow.statements()
    assert isinstance(statement, v1.WorkflowStatement.Conditional)

    [if_clause, else_clause] = statement._0.clauses()

    assert if_clause.kind() == v1.ConditionalStatementClauseKind.IF
    assert else_clause.kind() == v1.ConditionalStatementClauseKind.ELSE
    assert if_clause.kind() != else_clause.kind()


def test_method_returns_list(ast: v1.Ast) -> None:
    [struct] = ast.structs()

    # `impl Iterator` is converted to a list.
    members = struct.members()
    assert isinstance(members, list)
    assert all(isinstance(member, v1.UnboundDecl) for member in members)

    # An empty iterator is an empty list, not `None`.
    assert ast.imports() == []


def test_method_returns_optional(ast: v1.Ast) -> None:
    [task] = ast.tasks()

    assert isinstance(task.command(), v1.CommandSection)
    assert task.output() is None


def test_method_returns_tuple(ast: v1.Ast) -> None:
    [task] = ast.tasks()
    section = task.input()
    assert section is not None

    [_, count] = section.declarations()
    expr = count.expr()
    assert isinstance(expr, v1.Expr.Addition)

    operands = expr._0.operands()
    assert isinstance(operands, tuple)

    lhs, rhs = operands
    assert isinstance(lhs, v1.Expr.Literal)
    assert isinstance(rhs, v1.Expr.Literal)
    assert lhs != rhs


def test_skipped_methods_are_not_exposed() -> None:
    assert hasattr(v1.Type, "is_optional")

    # These are public in Rust, but are annotated with `#[skip]`.
    assert not hasattr(v1.Type, "can_cast")
    assert not hasattr(v1.Type, "cast")
