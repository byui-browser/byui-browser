//! Collects query containers from a laid-out tree for `@container` rules.

use crate::{LayoutBox, LayoutTree, LineFragment};
use css::container::{parse_container_names, parse_container_type};
use css::{ContainerBox, ContainerSizes};

/// The content-box sizes of every element whose computed `container-type`
/// is `inline-size` or `size`, for
/// [`css::PreparedStyles::style_with_containers`].
///
/// `styles` must be the styles `tree` was laid out with. Elements without a
/// box (`display: none`, `display: contents`) are not containers. When an
/// element generates several boxes, the first in tree order is used.
pub fn container_sizes(styles: &css::ComputedStyles, tree: &LayoutTree) -> ContainerSizes {
    let mut sizes = ContainerSizes::default();
    collect(styles, &tree.root, &mut sizes);
    sizes
}

fn collect(styles: &css::ComputedStyles, layout_box: &LayoutBox, sizes: &mut ContainerSizes) {
    if let Some(node) = layout_box.node
        && sizes.get(node).is_none()
        && let Some(kind) = styles
            .value_for(node, "container-type")
            .and_then(parse_container_type)
    {
        let border = &layout_box.style.border_width;
        let padding = &layout_box.padding;
        sizes.insert(
            node,
            ContainerBox {
                kind,
                names: styles
                    .value_for(node, "container-name")
                    .map(parse_container_names)
                    .unwrap_or_default(),
                width: (layout_box.rect.width - border.horizontal() - padding.horizontal())
                    .max(0.0),
                height: (layout_box.rect.height - border.vertical() - padding.vertical()).max(0.0),
            },
        );
    }
    for child in &layout_box.children {
        collect(styles, child, sizes);
    }
    for line in &layout_box.lines {
        for fragment in &line.fragments {
            if let LineFragment::Atomic(atomic) = fragment {
                collect(styles, atomic, sizes);
            }
        }
    }
}
