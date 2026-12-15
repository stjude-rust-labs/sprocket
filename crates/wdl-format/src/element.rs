//! Elements used during formatting.

use std::iter::Peekable;

use nonempty::NonEmpty;
use wdl_ast::AstNode as _;
use wdl_ast::Element;
use wdl_ast::Node;
use wdl_ast::SupportedVersion;
use wdl_ast::SyntaxTokenExt;

/// An iterator that asserts that all items have been consumed when dropped.
pub struct AssertConsumedIter<I: Iterator>(Peekable<I>);

impl<I> AssertConsumedIter<I>
where
    I: Iterator,
{
    /// Creates a new [`AssertConsumedIter`].
    pub fn new(iter: I) -> Self {
        Self(iter.peekable())
    }
}

impl<I> Iterator for AssertConsumedIter<I>
where
    I: Iterator,
{
    type Item = I::Item;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }
}

impl<I> Drop for AssertConsumedIter<I>
where
    I: Iterator,
{
    fn drop(&mut self) {
        assert!(
            self.0.peek().is_none(),
            "not all iterator items were consumed!"
        );
    }
}

/// Error while creating a [`FormatElement`].
#[derive(thiserror::Error, Debug)]
pub enum FormatError {
    /// Unsupported document version.
    #[error("the document has a missing or unsupported WDL version")]
    UnsupportedVersion,
}

/// A formattable element.
#[derive(Clone, Debug)]
pub struct FormatElement {
    /// The inner element.
    element: Element,

    /// Children as format elements.
    children: Option<NonEmpty<Box<FormatElement>>>,

    /// Version of the document this element is from.
    document_version: SupportedVersion,
}

impl FormatElement {
    /// Creates a new [`FormatElement`].
    pub fn new(
        element: Element,
        children: Option<NonEmpty<Box<FormatElement>>>,
        document_version: SupportedVersion,
    ) -> Self {
        Self {
            element,
            children,
            document_version,
        }
    }

    /// Gets the inner element.
    pub fn element(&self) -> &Element {
        &self.element
    }

    /// Gets the children for this node.
    pub fn children(&self) -> Option<AssertConsumedIter<impl Iterator<Item = &FormatElement>>> {
        self.children
            .as_ref()
            // NOTE: we wrap the iterator in an [`AssertConsumedIter`] to ensure
            // that no children are ever forgotten to be formatted (they must be
            // explicitly consumed and dropped).
            .map(|children| AssertConsumedIter::new(children.iter().map(|c| c.as_ref())))
    }

    /// Gets the version of the document this element is from.
    pub fn document_version(&self) -> SupportedVersion {
        self.document_version
    }

    /// Returns `true` if the underlying syntax for `element` contains a comment
    /// token (in case of a node) or has inline or preceding trivia (in case of
    /// a token).
    ///
    /// `FormatElement` collation drops trivia, so this peeks at the raw syntax
    /// instead.
    pub fn has_comment(&self) -> bool {
        if let Some(node) = self.element().as_node() {
            return node
                .inner()
                .children_with_tokens()
                .any(|c| c.kind() == wdl_ast::SyntaxKind::Comment);
        };
        let token = self.element().as_token().expect("must be node or token");
        token.inner().inline_comment().is_some()
            || token
                .inner()
                .preceding_trivia()
                .any(|t| t.kind() == wdl_ast::SyntaxKind::Comment)
    }
}

/// An extension trait for formatting [`Element`]s.
pub trait AstElementFormatExt {
    /// Consumes `self` and returns the [`Element`] as a [`FormatElement`].
    ///
    /// # Errors
    ///
    /// Returns [`FormatError::UnsupportedVersion`] if the document has no version
    /// statement, or if its version is not recognized and `fallback_version` is
    /// `None`.
    fn into_format_element(
        self,
        fallback_version: Option<SupportedVersion>,
    ) -> Result<FormatElement, FormatError>;
}

impl AstElementFormatExt for Element {
    fn into_format_element(
        self,
        fallback_version: Option<SupportedVersion>,
    ) -> Result<FormatElement, FormatError>
    where
        Self: Sized,
    {
        let root = self.inner().tree_top();
        let version = wdl_ast::Document::cast(root)
              .and_then(|d| d.supported_version(fallback_version))
              .ok_or(FormatError::UnsupportedVersion)?;
        let children = match &self {
            Element::Node(node) => collate(node, version),
            Element::Token(_) => None,
        };

        Ok(FormatElement::new(self, children, version))
    }
}

impl AstElementFormatExt for Node {
    fn into_format_element(
        self,
        fallback_version: Option<SupportedVersion>,
    ) -> Result<FormatElement, FormatError>
    where
        Self: Sized,
    {
        let element = Element::Node(self);
        element.into_format_element(fallback_version)
    }
}

/// Collates the children of a particular node.
///
/// This function ignores trivia.
fn collate(
    node: &Node,
    document_version: SupportedVersion,
) -> Option<NonEmpty<Box<FormatElement>>> {
    let mut results = Vec::new();
    let stream = node.inner().children_with_tokens().filter_map(|syntax| {
        if syntax.kind().is_trivia() {
            None
        } else {
            Some(Element::cast(syntax))
        }
    });

    for element in stream {
        let children = match element {
            Element::Node(ref node) => collate(node, document_version),
            Element::Token(_) => None,
        };

        results.push(Box::new(FormatElement {
            element,
            children,
            document_version,
        }));
    }

    if !results.is_empty() {
        let mut results = results.into_iter();
        // SAFETY: we just checked to ensure that `results` wasn't empty, so
        // this will always unwrap.
        let mut children = NonEmpty::new(results.next().unwrap());
        children.extend(results);
        Some(children)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use wdl_ast::Document;
    use wdl_ast::Node;
    use wdl_ast::SyntaxKind;

    use crate::element::AstElementFormatExt as _;

    #[test]
    fn smoke() {
        let (document, diagnostics) = Document::parse(
            "## WDL
version 1.2  # This is a comment attached to the version.

# This is a comment attached to the task keyword.
task foo # This is an inline comment on the task ident.
{

} # This is an inline comment on the task close brace.

# This is a comment attached to the workflow keyword.
workflow bar # This is an inline comment on the workflow ident.
{
  # This is attached to the call keyword.
  call foo {}
} # This is an inline comment on the workflow close brace.",
            None,
        );

        assert!(diagnostics.is_empty());
        let document = document.ast().into_v1().unwrap();

        let format_element = Node::Ast(document).into_format_element(None).unwrap();
        let mut children = format_element.children().unwrap();

        // Version statement.

        let version = children.next().expect("version statement element");
        assert_eq!(
            version.element().inner().kind(),
            SyntaxKind::VersionStatementNode
        );

        let mut version_children = version.children().unwrap();
        assert_eq!(
            version_children.next().unwrap().element().kind(),
            SyntaxKind::VersionKeyword
        );
        assert_eq!(
            version_children.next().unwrap().element().kind(),
            SyntaxKind::Version
        );

        // Task Definition.

        let task = children.next().expect("task element");
        assert_eq!(
            task.element().inner().kind(),
            SyntaxKind::TaskDefinitionNode
        );

        // Children.

        let mut task_children = task.children().unwrap();
        assert_eq!(
            task_children.next().unwrap().element().kind(),
            SyntaxKind::TaskKeyword
        );

        let ident = task_children.next().unwrap();
        assert_eq!(ident.element().kind(), SyntaxKind::Ident);

        assert_eq!(
            task_children.next().unwrap().element().kind(),
            SyntaxKind::OpenBrace
        );
        assert_eq!(
            task_children.next().unwrap().element().kind(),
            SyntaxKind::CloseBrace
        );

        assert!(task_children.next().is_none());

        // Workflow Definition.

        let workflow = children.next().expect("workflow element");
        assert_eq!(
            workflow.element().inner().kind(),
            SyntaxKind::WorkflowDefinitionNode
        );

        // Children.

        let mut workflow_children = workflow.children().unwrap();

        assert_eq!(
            workflow_children.next().unwrap().element().kind(),
            SyntaxKind::WorkflowKeyword
        );

        let ident = workflow_children.next().unwrap();
        assert_eq!(ident.element().kind(), SyntaxKind::Ident);

        assert_eq!(
            workflow_children.next().unwrap().element().kind(),
            SyntaxKind::OpenBrace
        );

        let call = workflow_children.next().unwrap();
        assert_eq!(call.element().kind(), SyntaxKind::CallStatementNode);

        assert_eq!(
            workflow_children.next().unwrap().element().kind(),
            SyntaxKind::CloseBrace
        );

        assert!(workflow_children.next().is_none());
    }

    #[test]
    #[should_panic]
    fn unconsumed_children_nodes_panic() {
        let (document, diagnostics) = Document::parse(
            "## WDL
version 1.2  # This is a comment attached to the version.

# This is a comment attached to the task keyword.
task foo # This is an inline comment on the task ident.
{

} # This is an inline comment on the task close brace.",
            None,
        );

        assert!(diagnostics.is_empty());
        let document = document.ast().into_v1().unwrap();

        let format_element = Node::Ast(document).into_format_element(None).unwrap();
        fn inner(format_element: &crate::element::FormatElement) {
            let mut _children = format_element.children().unwrap();
        }
        inner(&format_element);
    }
}
