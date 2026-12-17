from typing import Any

from docutils import nodes
from docutils.parsers.rst import directives
from myst_parser.parsers.sphinx_ import MystParser
from sphinx import addnodes
from sphinx.application import Sphinx
from sphinx.util.docutils import SphinxDirective
from sphinx.util.typing import ExtensionMetadata

# Rustdoc intra-doc links to Rust-only items that aren't exposed in
# `sprocket_bio`, keyed by the autodoc object name. Unwrapping only these known
# entries keeps `myst.xref_missing` strict for genuine broken cross-references.
RUST_ONLY_XREFS: dict[str, set[str]] = {
    "sprocket_bio.ast.v1.Ast": {"crate::SyntaxTree"},
}


def _unwrap_xref(xref: addnodes.pending_xref) -> nodes.inline:
    """Converts a `pending_xref` into a plain inline node."""
    target = xref.get("reftarget", "")
    replacement = nodes.inline()

    children = list(xref.children)
    if (
        len(children) == 1
        and isinstance(children[0], nodes.inline)
        and "xref" in children[0].get("classes", [])
    ):
        children = list(children[0].children)

    for child in children:
        child.parent = None
        replacement.append(child)

    if not replacement.children:
        replacement.append(nodes.literal(target, target))

    return replacement


class EvalMystDirective(SphinxDirective):
    has_content = True
    option_spec = {"object": directives.unchanged}

    def run(self) -> list[nodes.Node]:
        document = self.state.document
        # Keep Sphinx's document state while isolating the nodes produced here.
        previous_children = document.children
        previous_substitution_defs = dict(document.substitution_defs)
        previous_substitution_names = dict(document.substitution_names)
        parsed_children: list[nodes.Node] = []
        document.children = parsed_children

        try:
            MystParser().parse("\n".join(self.content), document)
        finally:
            document.children = previous_children
            document.substitution_defs = previous_substitution_defs
            document.substitution_names = previous_substitution_names

        allowed_targets = RUST_ONLY_XREFS.get(self.options.get("object", ""))
        if allowed_targets:
            matches = [
                node
                for child in parsed_children
                for node in child.findall(addnodes.pending_xref)
                if node.get("reftype") == "myst"
                and node.get("reftarget") in allowed_targets
            ]
            for xref in matches:
                replacement = _unwrap_xref(xref)
                if xref.parent is None:
                    parsed_children[parsed_children.index(xref)] = replacement
                else:
                    xref.replace_self(replacement)

        return [
            child
            for child in parsed_children
            if not isinstance(child, nodes.substitution_definition)
        ]


def process_docstring(
    app: Sphinx,
    what: str,
    name: str,
    obj: Any,
    options: dict[str, bool],
    lines: list[str],
) -> None:
    if not lines:
        return

    header = [".. eval-myst::"]
    if name:
        header.append(f"    :object: {name}")
    header.append("")
    lines[:] = header + [f"    {line}" for line in lines]


def setup(app: Sphinx) -> ExtensionMetadata:
    app.setup_extension("sphinx.ext.autodoc")
    app.setup_extension("myst_parser")

    app.add_directive("eval-myst", EvalMystDirective)
    app.connect("autodoc-process-docstring", process_docstring, priority=0)

    return {
        "env_version": 2,
        "parallel_read_safe": True,
        "parallel_write_safe": True,
    }
