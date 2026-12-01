//! Data shown for the selected element in the Elements panel.

use css::ComputedStyles;
use html::{HTMLDocument, NodeID, NodeKind};

/// One attribute displayed for the selected element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeValue {
    /// Attribute name as stored by the HTML document.
    pub name: String,
    /// Attribute value as stored by the HTML document.
    pub value: String,
}

/// One computed CSS declaration displayed in the selected element's Styles view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleProperty {
    /// CSS property name.
    pub name: String,
    /// Computed property value.
    pub value: String,
}

/// HTML markup and computed styles for a selected element.
///
/// The details are a snapshot of one [`HTMLDocument`] and its corresponding
/// [`ComputedStyles`]. Callers should rebuild the snapshot when the document
/// or style computation changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementDetails {
    /// Identity of the selected element in the source document.
    pub node: NodeID,
    /// Element tag name.
    pub tag_name: String,
    /// Element attributes in source order.
    pub attributes: Vec<AttributeValue>,
    /// Serialized markup for the element and its descendants.
    pub outer_html: String,
    /// Computed CSS properties in cascade output order.
    pub computed_styles: Vec<StyleProperty>,
}

impl ElementDetails {
    /// Builds details for an element in `document`.
    ///
    /// `computed_styles` must come from the same document snapshot. When it is
    /// absent, markup and attributes are still returned with an empty style
    /// list. Non-element nodes and unknown node IDs return `None`.
    pub fn from_document(
        document: &HTMLDocument,
        node: NodeID,
        computed_styles: Option<&ComputedStyles>,
    ) -> Option<Self> {
        let element = match document.get_node(node)?.get_kind() {
            NodeKind::Element(element) => element,
            _ => return None,
        };
        let attributes = element
            .get_attributes()
            .iter()
            .map(|attribute| AttributeValue {
                name: attribute.get_name().clone(),
                value: attribute.get_value().clone(),
            })
            .collect();
        let computed_styles = computed_styles
            .and_then(|styles| styles.declarations_for(node))
            .unwrap_or_default()
            .iter()
            .map(|declaration| StyleProperty {
                name: declaration.property.clone(),
                value: declaration.value.clone(),
            })
            .collect();

        Some(Self {
            node,
            tag_name: element.get_name().clone(),
            attributes,
            outer_html: document.outer_html(node)?,
            computed_styles,
        })
    }
}
