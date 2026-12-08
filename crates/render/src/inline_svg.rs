//! Inline `<svg>` elements: serialized from the parsed document, with the
//! page's computed SVG paint properties, into an [`ImageStore`].

use html::{HTMLDocument, NodeID};
use layout::ImageKey;

use crate::ImageStore;

/// Computed properties of SVG elements that the SVG renderer needs from the
/// page's style sheets, since it only sees the serialized markup.
const SVG_STYLE_PROPERTIES: &[&str] = &[
    "color",
    "fill",
    "fill-opacity",
    "fill-rule",
    "stroke",
    "stroke-width",
    "stroke-opacity",
    "stroke-linecap",
    "stroke-linejoin",
    "opacity",
    "display",
    "visibility",
];

impl ImageStore {
    /// Adds every outermost inline `<svg>` element of `document` under
    /// [`ImageKey::InlineSvg`], serialized from the parsed tree, and returns
    /// how many parsed.
    ///
    /// Page style sheets can style SVG content (`svg { color: gray }` with
    /// `path { fill: currentColor }`, say), but the SVG renderer only reads
    /// markup. So each SVG element's computed paint properties from
    /// `styles` (`fill`, `stroke`, their opacities and widths, `color`,
    /// `opacity`, `display`, and `visibility`) are appended to its `style`
    /// attribute before serializing. The cascade already accounted for the
    /// element's own inline style, so the computed values are the ones that
    /// must win. Call this after styling and before layout, so replaced
    /// boxes find their pictures; call it again after a restyle.
    ///
    /// Limitation: other CSS that applies to SVG content (transforms,
    /// `d` and geometry properties, `@keyframes`) is not carried over.
    pub fn insert_inline_svgs(
        &mut self,
        document: &HTMLDocument,
        styles: &css::ComputedStyles,
    ) -> usize {
        let is_svg_element = |id: NodeID| {
            matches!(
                document.get_node(id).map(|node| node.get_kind()),
                Some(html::NodeKind::Element(element))
                    if *element.get_namespace() == html::Namespace::Svg
            )
        };
        let roots: Vec<NodeID> = (0..document.get_nodes().len())
            .map(NodeID::new)
            .filter(|id| {
                matches!(
                    document.get_node(*id).map(|node| node.get_kind()),
                    Some(html::NodeKind::Element(element)) if element.get_name() == "svg"
                ) && is_svg_element(*id)
                    && !document
                        .get_node(*id)
                        .and_then(|node| node.get_parent())
                        .is_some_and(is_svg_element)
            })
            .collect();
        if roots.is_empty() {
            return 0;
        }
        let mut styled = document.clone();
        for index in 0..document.get_nodes().len() {
            let id = NodeID::new(index);
            if !is_svg_element(id) {
                continue;
            }
            let Some(html::NodeKind::Element(element)) =
                document.get_node(id).map(|node| node.get_kind())
            else {
                continue;
            };
            let computed: String = SVG_STYLE_PROPERTIES
                .iter()
                .filter_map(|property| {
                    styles
                        .value_for(id, property)
                        .map(|value| format!("{property}:{value};"))
                })
                .collect();
            if computed.is_empty() {
                continue;
            }
            let inline = element
                .get_attributes()
                .iter()
                .find(|attribute| attribute.get_name() == "style")
                .map(|attribute| {
                    attribute
                        .get_value()
                        .trim()
                        .trim_end_matches(';')
                        .to_owned()
                })
                .filter(|style| !style.is_empty())
                .map_or_else(String::new, |style| format!("{style};"));
            if let Err(error) = styled.set_attribute(id, "style", &format!("{inline}{computed}")) {
                log::debug!("could not style inline <svg> content (node {id:?}): {error:?}");
            }
        }
        // Parsing is spread over the worker threads (`insert_svg_batch`).
        let svgs: Vec<(ImageKey, String)> = roots
            .into_iter()
            .filter_map(|id| Some((ImageKey::InlineSvg(id), styled.outer_html(id)?)))
            .collect();
        let mut parsed = 0;
        for ((key, _), stored) in svgs.iter().zip(self.insert_svg_batch(&svgs)) {
            if stored {
                parsed += 1;
            } else {
                log::warn!("inline <svg> ({key:?}) could not be parsed; it paints nothing");
            }
        }
        parsed
    }
}

#[cfg(test)]
mod tests {
    use crate::{Compositor, FontCollection, ImageStore};

    /// Styles, lays out, paints, and composes `markup` with `css` at 1x,
    /// returning the RGBA of the pixel at `(x, y)`.
    fn pixel_at(markup: &str, css: &str, (x, y): (u32, u32)) -> [u8; 4] {
        let document = html::parse_raw_html(markup);
        let styles = css::style_document(&document, &[css::parse_stylesheet(css)]);
        let mut images = ImageStore::new();
        assert_eq!(images.insert_inline_svgs(&document, &styles), 1);
        let viewport = layout::Size {
            width: 40.0,
            height: 40.0,
        };
        let tree = layout::layout_document_with_images(
            &document,
            &styles,
            viewport,
            &FontCollection::default(),
            &images,
        );
        let list = paint::paint_document(&tree);
        let frame =
            Compositor::new(40, 40).compose_page(&list, &FontCollection::default(), &images, 1.0);
        let offset = ((y * frame.width + x) * 4) as usize;
        frame.pixels[offset..offset + 4].try_into().unwrap()
    }

    const ICON: &str = "<!DOCTYPE html><body style=\"margin:0\">\
        <svg width=\"20\" height=\"20\" viewBox=\"0 0 10 10\" style=\"display:block\">\
        <path d=\"M0 0h10v10H0z\"></path></svg>";

    #[test]
    fn css_fill_and_current_color_reach_inline_svg_shapes() {
        let red = pixel_at(ICON, "path{fill:#ff0000}", (10, 10));
        assert_eq!(red, [255, 0, 0, 255]);
        let current = pixel_at(ICON, "svg{color:#0000ff}path{fill:currentColor}", (10, 10));
        assert_eq!(current, [0, 0, 255, 255]);
        // The view box scales the 10-unit square to the 20px box.
        let corner = pixel_at(ICON, "path{fill:#ff0000}", (19, 19));
        assert_eq!(corner, [255, 0, 0, 255]);
    }

    #[test]
    fn inherited_fill_and_strokes_apply() {
        let inherited = pixel_at(ICON, "svg{fill:#00ff00}", (10, 10));
        assert_eq!(inherited, [0, 255, 0, 255]);
        let markup = "<!DOCTYPE html><body style=\"margin:0\">\
            <svg width=\"20\" height=\"20\" style=\"display:block\">\
            <circle cx=\"10\" cy=\"10\" r=\"6\"></circle></svg>";
        let stroked = pixel_at(
            markup,
            "circle{fill:none;stroke:#ff0000;stroke-width:4px}",
            (10, 4),
        );
        assert_eq!(stroked, [255, 0, 0, 255]);
        let hollow = pixel_at(
            markup,
            "circle{fill:none;stroke:#ff0000;stroke-width:4px}",
            (10, 10),
        );
        assert_ne!(hollow, [255, 0, 0, 255]);
    }
}
