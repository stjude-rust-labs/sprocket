//! A wrapper for formatting [`Node`]s.

use wdl_ast::Element;
use wdl_ast::Node;
use wdl_ast::SupportedVersion;

use crate::element::FormatElement;
use crate::element::collate;
use crate::element::supported_version_of_element;

/// An extension trait for formatting [`Node`]s.
pub trait AstNodeFormatExt {
    /// Consumes `self` and returns the [`Node`] as a [`FormatElement`].
    fn into_format_element(self, fallback_version: Option<SupportedVersion>) -> FormatElement;
}

impl AstNodeFormatExt for Node {
    fn into_format_element(self, fallback_version: Option<SupportedVersion>) -> FormatElement
    where
        Self: Sized,
    {
        let element = Element::Node(self);
        let version =
            supported_version_of_element(&element).unwrap_or(fallback_version.unwrap_or_default());
        let children = collate(element.as_node().unwrap(), version);
        FormatElement::new(element, children, version)
    }
}
