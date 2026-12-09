//! Conversion from layout output to paint commands.

use layout::{BoxKind, LayoutTree, PaintItem};

use crate::{Color, CornerRadii, DisplayItem, DisplayList, PaintBox};

/// The user agent's default canvas color: the `Canvas` system color in a light
/// color scheme. It is used when neither the root element nor `body` has a
/// background to propagate to the canvas.
pub const CANVAS_COLOR: Color = Color {
    r: 255,
    g: 255,
    b: 255,
    a: 255,
};

/// Paints a layout tree into a display list.
///
/// Items follow the order from [`LayoutTree::paint_order`], which implements
/// CSS 2.2 Appendix E: the canvas first, then block backgrounds in tree order,
/// then the inline content of each line box (inline box backgrounds and text).
/// The canvas covers the viewport with the propagated root background, or
/// [`CANVAS_COLOR`]. Text is drawn at its layout baseline and font size.
///
/// Backgrounds are clipped to the rounded border box when `border-radius` is
/// set, producing [`DisplayItem::FillRoundedRect`]. Each outer `box-shadow`
/// produces a [`DisplayItem::BoxShadow`] just before its box's background,
/// last shadow first so the first one ends up on top. Shadows are not
/// clipped out beneath the box, so they show through a translucent
/// background, and inset shadows are not painted yet. An inline box split across
/// lines rounds every fragment's corners, as if each fragment were a whole
/// box.
///
/// Each linear, radial, or conic gradient layer (repeating or not) produces
/// a [`DisplayItem::LinearGradient`] above the background color, bottom layer
/// first, placed by its size, position, and repeat. Loaded `url()` and
/// `image-set()` layers produce [`DisplayItem::BackgroundImage`]; see
/// [`layout::BackgroundLayer`] for what does not paint.
///
/// Borders are painted after the background as one strip per visible side.
/// `inset` and `groove` darken the top and left sides, `outset` and `ridge`
/// the bottom and right ones. With a non-zero `border-radius`, a solid,
/// opaque border of one color around an opaque background is painted as a
/// rounded ring (a rounded fill in the border color under the rounded
/// padding-box background); any other rounded border keeps square strips.
/// Outlines use square strips with outline-offset; border images are not supported.
///
/// Boxes with an opacity below 1 or a transform are wrapped in
/// [`DisplayItem::BeginLayer`] and [`DisplayItem::EndLayer`], and `overflow`
/// clipping produces [`DisplayItem::Clip`] items, both following
/// [`LayoutTree::paint_order`]. Text whose face lacks the wanted weight or
/// slant is marked for synthetic bold or italic.
///
/// Replaced boxes (`<img>`, `<video>` posters, inline `<svg>`) produce a [`DisplayItem::Image`]
/// covering their content box, after their background. Their pictures are
/// not clipped to `border-radius`. Checkbox and radio inputs instead draw
/// their control in the content box with [`DisplayItem::FillRoundedRect`]
/// and, for a check mark, [`DisplayItem::StrokeLine`]; see [`crate::ACCENT`].
pub fn paint_document(tree: &LayoutTree) -> DisplayList {
    paint(tree, 0.0, false, None, |_| Vec::new())
}

/// Paints the part of a layout tree visible when its viewport is scrolled
/// down by `scroll_y` CSS pixels.
///
/// Coordinates in the result are relative to the viewport: content moves up
/// by `scroll_y`, while the canvas still covers the whole viewport, because
/// the canvas is infinite. Items that lie entirely above or below the
/// viewport are left out, so long documents paint only what is on screen.
/// Clamp `scroll_y` to `0.0..=tree.scroll_height() - viewport height`;
/// other values paint blank canvas past the content.
///
/// Only vertical scrolling is supported. With `scroll_y` of `0.0` this
/// matches [`paint_document`] minus the culled off-screen items.
pub fn paint_document_scrolled(tree: &LayoutTree, scroll_y: f32) -> DisplayList {
    paint(tree, scroll_y, true, None, |_| Vec::new())
}

/// Paints a band of the document taller than the layout viewport.
///
/// Like [`paint_document_scrolled`], but the visible area is `height` CSS
/// pixels tall instead of the tree's viewport height, so callers can
/// rasterize a screenful of margin above and below once and reuse it while
/// scrolling. Coordinates are relative to `top`, the document y of the
/// band's first row. Culling and the canvas fill use `height`; `top` and
/// `height` should be non-negative and finite.
pub fn paint_document_band(
    tree: &LayoutTree,
    top: f32,
    height: f32,
    backgrounds: impl FnMut(&layout::TextFragment) -> Vec<PaintBox>,
) -> DisplayList {
    paint(tree, top, true, Some(height), backgrounds)
}

/// Paints a scrolled document with optional backgrounds immediately before each text run.
///
/// `backgrounds` receives visible layout text fragments in document
/// coordinates. It returns colored rectangles in document CSS pixels; callers own
/// range measurement and color policy. Rectangles follow the same scroll transform
/// and viewport clipping as ordinary paint commands. Return an empty vector for an
/// unchanged run. This does not alter layout, hit testing, or glyph rendering.
pub fn paint_document_scrolled_with_text_backgrounds(
    tree: &LayoutTree,
    scroll_y: f32,
    backgrounds: impl FnMut(&layout::TextFragment) -> Vec<PaintBox>,
) -> DisplayList {
    paint(tree, scroll_y, true, None, backgrounds)
}

fn paint(
    tree: &LayoutTree,
    scroll_y: f32,
    cull: bool,
    viewport_height: Option<f32>,
    mut backgrounds: impl FnMut(&layout::TextFragment) -> Vec<PaintBox>,
) -> DisplayList {
    log::trace!("building display list (scroll_y {scroll_y}, cull {cull})");
    let mut viewport = tree.root.rect;
    if let Some(height) = viewport_height {
        viewport.height = height;
    }
    // How many enclosing layers are transformed. Their content may be drawn
    // far from where it was laid out, so it is never culled.
    let mut transformed = 0_usize;
    let mut transformed_layers = Vec::new();
    let scrolled = |rect: layout::Rect| rect.translate(0.0, -scroll_y);
    let mut items = Vec::new();
    for item in tree.paint_order() {
        // Whether a content rect in document coordinates is (partly) on screen.
        let visible = |rect: &layout::Rect| {
            !cull
                || transformed > 0
                || (rect.bottom() - scroll_y > viewport.y && rect.y - scroll_y < viewport.bottom())
        };
        if match item {
            PaintItem::BoxDecorations(b) | PaintItem::Image(b) => {
                b.style.hidden && b.kind != BoxKind::Viewport
            }
            PaintItem::InlineBox(b) => b.style.hidden,
            PaintItem::Text(t) => t.hidden,
            PaintItem::Clip(_) | PaintItem::BeginLayer(_) | PaintItem::EndLayer(_) => false,
        } {
            continue;
        }
        match item {
            PaintItem::Clip(rect) => items.push(DisplayItem::Clip {
                rect: rect.map(scrolled),
            }),
            PaintItem::BeginLayer(layer) => {
                // Content is drawn scrolled, so the matrix is conjugated by
                // the scroll: move content back, transform, scroll again.
                let transform = layer.transform_matrix().map(|matrix| {
                    layout::Affine::translate(0.0, -scroll_y)
                        .then_after(matrix)
                        .then_after(layout::Affine::translate(0.0, scroll_y))
                });
                transformed += usize::from(transform.is_some());
                transformed_layers.push(transform.is_some());
                items.push(DisplayItem::BeginLayer {
                    opacity: layer.style.opacity,
                    filter: std::sync::Arc::clone(&layer.style.filter),
                    transform,
                });
                items.extend(crate::effects::layer_effects(layer, scroll_y));
            }
            PaintItem::EndLayer(_) => {
                if transformed_layers.pop() == Some(true) {
                    transformed -= 1;
                }
                items.push(DisplayItem::EndLayer);
            }
            PaintItem::BoxDecorations(layout_box) => match layout_box.kind {
                // The canvas is infinite, so it is never rounded.
                BoxKind::Viewport => {
                    items.push(DisplayItem::FillRect {
                        rect: viewport,
                        color: layout_box
                            .style
                            .background_color
                            .map_or(CANVAS_COLOR, Color::from),
                    });
                    // Layers are positioned against the root element's box
                    // (CSS Backgrounds 3 §2.11.2), so they scroll with it.
                    let area = layout_box
                        .children
                        .first()
                        .map_or(viewport, |root| root.style.background_area(root.rect));
                    items.extend(crate::background::layers(
                        &layout_box.style.background_layers,
                        viewport,
                        CornerRadii::default(),
                        &|_| scrolled(area),
                        false,
                    ));
                }
                _ => {
                    if layout_box.style.backdrop_blur > 0.0 && visible(&layout_box.rect) {
                        items.push(DisplayItem::BackdropBlur {
                            rect: scrolled(layout_box.rect),
                            blur: layout_box.style.backdrop_blur,
                        });
                    }
                    for shadow in shadows(layout_box.rect, &layout_box.style) {
                        if visible(&shadow.bounds()) {
                            items.push(shadow.item(scroll_y));
                        }
                    }
                    if visible(&layout_box.rect) {
                        items.extend(decorations(
                            scrolled(layout_box.rect),
                            &layout_box.style,
                            layout_box.padding,
                        ));
                    }
                    if layout_box.select_arrow && visible(&layout_box.rect) {
                        // The arrow sits inside the borders, against the
                        // padding box's right edge.
                        let border = layout_box.style.border_width;
                        let padding_box = layout::Rect {
                            x: layout_box.rect.x + border.left,
                            y: layout_box.rect.y + border.top,
                            width: (layout_box.rect.width - border.horizontal()).max(0.0),
                            height: (layout_box.rect.height - border.vertical()).max(0.0),
                        };
                        items.extend(select_arrow(
                            scrolled(padding_box),
                            layout_box.style.text_color.into(),
                        ));
                    }
                }
            },
            PaintItem::InlineBox(inline) => {
                for shadow in shadows(inline.rect, &inline.style) {
                    if visible(&shadow.bounds()) {
                        items.push(shadow.item(scroll_y));
                    }
                }
                if visible(&inline.rect) {
                    // Inline fragments do not record their padding, so a
                    // `content-box` background box is their padding box.
                    items.extend(decorations(
                        scrolled(inline.rect),
                        &inline.style,
                        layout::Edges::default(),
                    ));
                }
            }
            PaintItem::Text(text) => {
                if visible(&text.rect) {
                    for background in backgrounds(text) {
                        if let Some(color) = background.background {
                            items.push(DisplayItem::FillRect {
                                rect: scrolled(background.rect),
                                color,
                            });
                        }
                    }
                }
                if !text.text.trim().is_empty() && visible(&text.rect) {
                    items.push(DisplayItem::Text {
                        snap_glyphs: text.text_rendering == "optimizespeed",
                        x: if text.text_rendering == "optimizespeed" {
                            text.rect.x.round()
                        } else {
                            text.rect.x
                        },
                        baseline: text.baseline - scroll_y,
                        font_size: text.font_size,
                        letter_spacing: text.letter_spacing,
                        font: text.font,
                        text: text.text.clone(),
                        color: text.color.into(),
                        synthetic_bold: text.synthetic_bold,
                        synthetic_italic: text.synthetic_italic,
                        clip: text.clip.map(scrolled),
                    });
                    if text.clip.is_none() {
                        for decoration in &text.text_decoration {
                            let y = match decoration.as_str() {
                                "overline" => text.baseline - text.font_size * 0.8 - scroll_y,
                                "line-through" => text.baseline - text.font_size * 0.3 - scroll_y,
                                _ => text.baseline + text.font_size * 0.08 - scroll_y,
                            };
                            if decoration == "underline" && text.text_decoration_skip_ink {
                                let chars: Vec<char> = text.text.chars().collect();
                                let advance = text.rect.width / chars.len().max(1) as f32;
                                let mut run_start = 0;
                                for (index, ch) in chars.iter().enumerate() {
                                    if matches!(ch, 'g' | 'j' | 'p' | 'q' | 'y') {
                                        if run_start < index {
                                            items.push(decoration_line(
                                                text.rect.x + run_start as f32 * advance,
                                                text.rect.x + index as f32 * advance,
                                                y,
                                                text.color.into(),
                                            ));
                                        }
                                        run_start = index + 1;
                                    }
                                }
                                if run_start < chars.len() {
                                    items.push(decoration_line(
                                        text.rect.x + run_start as f32 * advance,
                                        text.rect.right(),
                                        y,
                                        text.color.into(),
                                    ));
                                }
                            } else {
                                items.push(decoration_line(
                                    text.rect.x,
                                    text.rect.right(),
                                    y,
                                    text.color.into(),
                                ));
                            }
                        }
                    }
                }
            }
            PaintItem::Image(layout_box) => {
                let rect = layout_box.content_rect();
                if let Some(embed) = layout_box.embed
                    && rect.width > 0.0
                    && rect.height > 0.0
                    && visible(&rect)
                {
                    // The backdrop goes under the poster, if any.
                    items.extend(crate::embed::backdrop_items(scrolled(rect), embed));
                }
                if let Some(image) = &layout_box.image
                    && rect.width > 0.0
                    && rect.height > 0.0
                    && visible(&rect)
                {
                    items.push(DisplayItem::Image {
                        rect: scrolled(rect),
                        image: image.clone(),
                        fit: layout_box.style.object_fit,
                        position: layout_box.style.object_position,
                    });
                }
                if let Some(control) = layout_box.control
                    && rect.width > 0.0
                    && rect.height > 0.0
                    && visible(&rect)
                {
                    items.extend(crate::control::control_items(scrolled(rect), control));
                }
                if let Some(embed) = layout_box.embed
                    && rect.width > 0.0
                    && rect.height > 0.0
                    && visible(&rect)
                {
                    items.extend(crate::embed::overlay_items(scrolled(rect), embed));
                }
            }
        }
    }
    log::debug!("display list built: {} items", items.len());
    if log::log_enabled!(log::Level::Trace) {
        for item in &items {
            log::trace!("display item: {item:?}");
        }
    }
    DisplayList { items }
}

fn decoration_line(x1: f32, x2: f32, y: f32, color: Color) -> DisplayItem {
    DisplayItem::StrokeLine {
        from: (x1, y),
        to: (x2, y),
        width: 1.0,
        color,
    }
}

/// One outer shadow's shape, before scrolling.
struct Shadow {
    rect: layout::Rect,
    radii: crate::CornerRadii,
    blur: f32,
    color: Color,
}

impl Shadow {
    /// The area the shadow can paint, blur included: the renderer fades the
    /// edge over three standard deviations (`1.5 * blur`) plus a pixel.
    fn bounds(&self) -> layout::Rect {
        let reach = 1.5 * self.blur + 1.0;
        layout::Rect {
            x: self.rect.x - reach,
            y: self.rect.y - reach,
            width: self.rect.width + 2.0 * reach,
            height: self.rect.height + 2.0 * reach,
        }
    }

    /// The display item, moved up by `scroll_y`.
    fn item(self, scroll_y: f32) -> DisplayItem {
        DisplayItem::BoxShadow {
            rect: self.rect.translate(0.0, -scroll_y),
            radii: self.radii,
            blur: self.blur,
            color: self.color,
        }
    }
}

/// The outer shadows of a box with border box `rect`, in paint order: the
/// last shadow in the list first. Inset shadows, fully transparent ones,
/// and ones a negative spread shrinks to nothing are skipped.
fn shadows(rect: layout::Rect, style: &layout::BoxStyle) -> Vec<Shadow> {
    let radii = style.border_radius.resolve(rect);
    style
        .box_shadow
        .iter()
        .rev()
        .filter(|shadow| !shadow.inset && shadow.color.a > 0)
        .filter_map(|shadow| {
            let spread = shadow.spread;
            let shape = layout::Rect {
                x: rect.x + shadow.offset_x - spread,
                y: rect.y + shadow.offset_y - spread,
                width: (rect.width + 2.0 * spread).max(0.0),
                height: (rect.height + 2.0 * spread).max(0.0),
            };
            if shape.width <= 0.0 || shape.height <= 0.0 {
                return None;
            }
            // Rounded corners grow or shrink with the spread; square ones
            // stay square (CSS Backgrounds 3 §7.1.1).
            let grow = |radius: f32| {
                if radius > 0.0 {
                    (radius + spread).max(0.0)
                } else {
                    0.0
                }
            };
            let radii = layout::Corners::from_array(radii.into_array().map(|corner| {
                layout::CornerRadius {
                    horizontal: grow(corner.horizontal),
                    vertical: grow(corner.vertical),
                }
            }));
            Some(Shadow {
                rect: shape,
                radii,
                blur: shadow.blur,
                color: shadow.color.into(),
            })
        })
        .collect()
}

/// The background and borders of a box with border box `rect`, in paint
/// order: a rounded ring when [`rounded_ring`] applies, otherwise the
/// background color and layers followed by square border strips. `padding`
/// is the box's used padding, which places `content-box` background layers.
fn decorations(
    rect: layout::Rect,
    style: &layout::BoxStyle,
    padding: layout::Edges,
) -> Vec<DisplayItem> {
    if style.native_control_frame {
        return decorations(rect, &native_frame(style), padding);
    }
    let boxes = |which: layout::BackgroundBox| which.of(rect, style.border_width, padding);
    let mut items = if let Some(ring) = rounded_ring(rect, style, &boxes) {
        ring
    } else {
        let mut items = Vec::new();
        if let Some(color) = style.background_color {
            if style.background_color_clip == layout::BackgroundBox::BorderBox {
                items.push(background(rect, style, color.into()));
            } else {
                items.push(DisplayItem::FillRect {
                    rect: boxes(style.background_color_clip),
                    color: color.into(),
                });
            }
        }
        items.extend(crate::background::layers(
            &style.background_layers,
            rect,
            style.border_radius.resolve(rect),
            &boxes,
            true,
        ));
        items.extend(borders(rect, style));
        items
    };
    if style.outline_width > 0.0 && style.outline_style != "none" {
        let spread = style.outline_width + style.outline_offset;
        let outline_rect = layout::Rect {
            x: rect.x - spread,
            y: rect.y - spread,
            width: (rect.width + 2.0 * spread).max(0.0),
            height: (rect.height + 2.0 * spread).max(0.0),
        };
        let outline = layout::BoxStyle {
            border_width: layout::Edges {
                top: style.outline_width,
                right: style.outline_width,
                bottom: style.outline_width,
                left: style.outline_width,
            },
            border_color: layout::Sides::from_array([style.outline_color; 4]),
            border_style: layout::Sides::from_array(std::array::from_fn(|_| {
                style.outline_style.clone()
            })),
            ..Default::default()
        };
        items.extend(borders(outline_rect, &outline));
    }
    items
}

/// The color of the native form-control frame: Chromium's light-theme
/// control border, the `#767676` the user-agent style sheet also uses.
const NATIVE_FRAME_COLOR: css::CssColor = css::CssColor {
    r: 0x76,
    g: 0x76,
    b: 0x76,
    a: 255,
};

/// `style` with its border replaced by the native form-control frame (see
/// [`layout::BoxStyle::native_control_frame`]): every border side at most
/// 1px of solid `#767676`, with 2px corners unless the author rounded them.
fn native_frame(style: &layout::BoxStyle) -> layout::BoxStyle {
    let frame = |width: f32| width.min(1.0);
    let mut framed = style.clone();
    framed.native_control_frame = false;
    framed.border_width = layout::Edges {
        top: frame(style.border_width.top),
        right: frame(style.border_width.right),
        bottom: frame(style.border_width.bottom),
        left: frame(style.border_width.left),
    };
    framed.border_color = layout::Sides::from_array([NATIVE_FRAME_COLOR; 4]);
    framed.border_style = layout::Sides::from_array(std::array::from_fn(|_| "solid".to_owned()));
    if framed.border_radius == layout::BorderRadius::default() {
        let corner = layout::CornerRadius {
            horizontal: layout::LengthPercentage::Px(2.0),
            vertical: layout::LengthPercentage::Px(2.0),
        };
        framed.border_radius = layout::Corners::from_array([corner; 4]);
    }
    framed
}

/// A rounded border drawn as a ring: the rounded border box filled with the
/// border color, then the rounded padding box filled with the background
/// color and layers.
///
/// Only applies when the box has a non-zero `border-radius`, an opaque
/// background color or gradient, and the same opaque `solid` border on every side; other
/// rounded borders return `None` and keep square strips.
fn rounded_ring(
    rect: layout::Rect,
    style: &layout::BoxStyle,
    boxes: &dyn Fn(layout::BackgroundBox) -> layout::Rect,
) -> Option<Vec<DisplayItem>> {
    let radii = style.border_radius.resolve(rect);
    let background = style.background_color.filter(|color| color.a > 0);
    if background.is_none_or(|color| color.a != 255)
        && !crate::background::is_opaque(&style.background_layers, boxes)
    {
        return None;
    }
    let border = style.border_width;
    let color = style.border_color.top;
    let uniform = [
        (border.top, &style.border_style.top, style.border_color.top),
        (
            border.right,
            &style.border_style.right,
            style.border_color.right,
        ),
        (
            border.bottom,
            &style.border_style.bottom,
            style.border_color.bottom,
        ),
        (
            border.left,
            &style.border_style.left,
            style.border_color.left,
        ),
    ]
    .iter()
    .all(|(width, line, side_color)| *width > 0.0 && *line == "solid" && *side_color == color);
    if radii.is_zero()
        || !uniform
        || color.a != 255
        || style.background_color_clip == layout::BackgroundBox::ContentBox
    {
        return None;
    }
    let inner = style.background_area(rect);
    let shrink =
        |radius: layout::CornerRadius<f32>, horizontal: f32, vertical: f32| layout::CornerRadius {
            horizontal: (radius.horizontal - horizontal).max(0.0),
            vertical: (radius.vertical - vertical).max(0.0),
        };
    let inner_radii = layout::Corners {
        top_left: shrink(radii.top_left, border.left, border.top),
        top_right: shrink(radii.top_right, border.right, border.top),
        bottom_right: shrink(radii.bottom_right, border.right, border.bottom),
        bottom_left: shrink(radii.bottom_left, border.left, border.bottom),
    };
    let mut items = vec![DisplayItem::FillRoundedRect {
        rect,
        radii,
        color: color.into(),
    }];
    if let Some(fill) = background.map(Color::from) {
        items.push(if inner_radii.is_zero() {
            DisplayItem::FillRect {
                rect: inner,
                color: fill,
            }
        } else {
            DisplayItem::FillRoundedRect {
                rect: inner,
                radii: inner_radii,
                color: fill,
            }
        });
    }
    // The ring's border hides whatever a layer would paint over the
    // border, so every layer is clipped to the padding box here.
    items.extend(crate::background::layers(
        &style.background_layers,
        inner,
        inner_radii,
        boxes,
        false,
    ));
    Some(items)
}

/// Whether a side in border style `line` is drawn in the darker shade:
/// the top and left (`top_left`) sides of `inset` and `groove` borders, and
/// the bottom and right sides of `outset` and `ridge` ones.
fn shaded(line: &str, top_left: bool) -> bool {
    match line {
        "inset" | "groove" => top_left,
        "outset" | "ridge" => !top_left,
        _ => false,
    }
}

/// The darker shade used for the shadowed sides of `inset`, `outset`,
/// `groove`, and `ridge` borders: each channel at two thirds.
fn darken(color: Color) -> Color {
    let channel = |value: u8| (u16::from(value) * 2 / 3) as u8;
    Color {
        r: channel(color.r),
        g: channel(color.g),
        b: channel(color.b),
        a: color.a,
    }
}

// Square border strips. Patterns are anchored to the outer edge of each side.
fn borders(rect: layout::Rect, style: &layout::BoxStyle) -> Vec<DisplayItem> {
    let w = style.border_width;
    let mut items = Vec::new();
    for (index, (r, color, line, horizontal)) in [
        (
            layout::Rect {
                height: w.top.min(rect.height),
                ..rect
            },
            style.border_color.top,
            &style.border_style.top,
            true,
        ),
        (
            layout::Rect {
                x: rect.right() - w.right.min(rect.width),
                width: w.right.min(rect.width),
                ..rect
            },
            style.border_color.right,
            &style.border_style.right,
            false,
        ),
        (
            layout::Rect {
                y: rect.bottom() - w.bottom.min(rect.height),
                height: w.bottom.min(rect.height),
                ..rect
            },
            style.border_color.bottom,
            &style.border_style.bottom,
            true,
        ),
        (
            layout::Rect {
                width: w.left.min(rect.width),
                ..rect
            },
            style.border_color.left,
            &style.border_style.left,
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let color = if shaded(line, index == 0 || index == 3) {
            darken(color.into())
        } else {
            color.into()
        };
        let thickness = if horizontal { r.height } else { r.width };
        let length = if horizontal { r.width } else { r.height };
        if thickness <= 0.0 || length <= 0.0 {
            continue;
        }
        let mut fill = |rect| items.push(DisplayItem::FillRect { rect, color });
        if line == "dashed" || line == "dotted" {
            let dash = thickness * if line == "dashed" { 3.0 } else { 1.0 };
            let mut offset = 0.0;
            while offset < length {
                let size = dash.min(length - offset);
                fill(if horizontal {
                    layout::Rect {
                        x: r.x + offset,
                        width: size,
                        ..r
                    }
                } else {
                    layout::Rect {
                        y: r.y + offset,
                        height: size,
                        ..r
                    }
                });
                offset += dash * 2.0;
            }
        } else if line == "double" && thickness >= 3.0 {
            let third = thickness / 3.0;
            for offset in [0.0, thickness - third] {
                fill(if horizontal {
                    layout::Rect {
                        y: r.y + offset,
                        height: third,
                        ..r
                    }
                } else {
                    layout::Rect {
                        x: r.x + offset,
                        width: third,
                        ..r
                    }
                });
            }
        } else {
            fill(r);
        }
    }
    items
}

/// Width of a drop-down arrow chevron, in CSS pixels.
const ARROW_WIDTH: f32 = 10.0;
/// Rows (one CSS pixel each) in a drop-down arrow chevron.
const ARROW_ROWS: usize = 5;
/// Gap between the chevron and the right of the padding box, in CSS pixels.
const ARROW_INSET: f32 = 6.0;

/// A down chevron for a `<select>` whose padding box is `rect`, vertically
/// centered, drawn as a pair of 2px strokes per row converging to the point.
fn select_arrow(rect: layout::Rect, color: Color) -> Vec<DisplayItem> {
    let left = rect.right() - ARROW_INSET - ARROW_WIDTH;
    let top = rect.y + (rect.height - ARROW_ROWS as f32) / 2.0;
    (0..ARROW_ROWS)
        .flat_map(|row| {
            let y = top + row as f32;
            let inset = row as f32;
            [left + inset, left + ARROW_WIDTH - 2.0 - inset].map(|x| layout::Rect {
                x,
                y,
                width: 2.0,
                height: 1.0,
            })
        })
        .map(|rect| DisplayItem::FillRect { rect, color })
        .collect()
}

/// The background fill for a box's border box `rect`, rounded by its
/// `border-radius` when that is non-zero.
fn background(rect: layout::Rect, style: &layout::BoxStyle, color: Color) -> DisplayItem {
    let radii = style.border_radius.resolve(rect);
    if radii.is_zero() {
        DisplayItem::FillRect { rect, color }
    } else {
        DisplayItem::FillRoundedRect { rect, radii, color }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use layout::{FontMetrics, Size, VerticalMetrics, layout_document};

    struct TestFont;

    impl FontMetrics for TestFont {
        fn advance(&self, _character: char, font_size: f32) -> f32 {
            font_size / 2.0
        }

        fn vertical_metrics(&self, font_size: f32) -> VerticalMetrics {
            VerticalMetrics {
                ascent: font_size * 0.8,
                descent: font_size * 0.2,
                line_gap: font_size * 0.2,
            }
        }
    }

    fn paint(html: &str, css: &str) -> DisplayList {
        let document = html::parse_raw_html(html);
        let styles = css::style_document(&document, &[css::parse_stylesheet(css)]);
        let tree = layout_document(
            &document,
            &styles,
            Size {
                width: 160.0,
                height: 120.0,
            },
            &TestFont,
        );
        paint_document(&tree)
    }

    #[test]
    fn background_clip_bounds_the_background_color() {
        let fills = |clip: &str| {
            let list = paint(
                "<body><div id=t></div></body>",
                &format!(
                    "body {{ margin: 0 }} #t {{ width: 20px; height: 10px; padding: 5px; \
                     border: 2px dashed blue; background: red; background-clip: {clip} }}"
                ),
            );
            let red = Color::from(css::parse_color("red").unwrap());
            list.items
                .iter()
                .find_map(|item| match item {
                    DisplayItem::FillRect { rect, color } if *color == red => Some(*rect),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{:#?}", list.items))
        };
        assert_eq!(
            (fills("border-box").x, fills("border-box").width),
            (0.0, 34.0)
        );
        assert_eq!(
            (fills("padding-box").x, fills("padding-box").width),
            (2.0, 30.0)
        );
        let content = fills("content-box");
        assert_eq!((content.x, content.y, content.width), (7.0, 7.0, 20.0));
    }

    #[test]
    fn patterned_and_partial_borders_paint_supported_geometry() {
        for (line, expected) in [
            ("solid", 4),
            // The top and left sides of an inset border are darker.
            ("inset", 2),
            ("double", 8),
            ("dashed", 8),
            ("dotted", 24),
        ] {
            let list = paint(
                "<div></div>",
                &format!(
                    "body {{ margin: 0 }} div {{ width: 30px; height: 30px; border: 3px {line} red; border-radius: 8px }}"
                ),
            );
            let strips = list.items.iter().filter(|item| matches!(item, DisplayItem::FillRect { color, .. } if *color == Color::from(css::parse_color("red").unwrap()))).count();
            assert_eq!(strips, expected, "{line}");
        }
        let list = paint(
            "<div></div>",
            "div { border: 4px solid red; border-style: none }",
        );
        assert!(!list.items.iter().any(|item| matches!(item, DisplayItem::FillRect { color, .. } if *color == Color::from(css::parse_color("red").unwrap()))));
    }

    #[test]
    fn relief_borders_darken_their_shadowed_sides() {
        let red = Color::from(css::parse_color("rgb(240, 0, 0)").unwrap());
        let dark = darken(red);
        for (line, top_left_dark) in [
            ("inset", true),
            ("groove", true),
            ("outset", false),
            ("ridge", false),
        ] {
            let list = paint(
                "<div></div>",
                &format!(
                    "body {{ margin: 0 }} div {{ width: 30px; height: 30px; border: 3px {line} rgb(240, 0, 0) }}"
                ),
            );
            let strips: Vec<_> = list
                .items
                .iter()
                .filter_map(|item| match item {
                    DisplayItem::FillRect { rect, color } if *color == red || *color == dark => {
                        Some((*rect, *color))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(strips.len(), 4, "{line}");
            // Top, right, bottom, left.
            let expected = if top_left_dark {
                [dark, red, red, dark]
            } else {
                [red, dark, dark, red]
            };
            assert_eq!(
                strips.iter().map(|(_, color)| *color).collect::<Vec<_>>(),
                expected,
                "{line}"
            );
        }
    }

    #[test]
    fn a_solid_rounded_border_around_an_opaque_background_is_a_ring() {
        let list = paint(
            "<body><div></div></body>",
            "body { margin: 0 } div { width: 30px; height: 20px; \
             border: 3px solid blue; border-radius: 8px; background-color: white }",
        );
        let blue = Color::from(css::parse_color("blue").unwrap());
        let white = Color::from(css::parse_color("white").unwrap());
        let rounded: Vec<_> = list
            .items
            .iter()
            .filter_map(|item| match item {
                DisplayItem::FillRoundedRect { rect, radii, color } => {
                    Some((*rect, *radii, *color))
                }
                _ => None,
            })
            .collect();
        assert_eq!(rounded.len(), 2);
        let (outer, outer_radii, outer_color) = rounded[0];
        assert_eq!(outer_color, blue);
        assert_eq!((outer.width, outer.height), (36.0, 26.0));
        assert_eq!(outer_radii.top_left.horizontal, 8.0);
        let (inner, inner_radii, inner_color) = rounded[1];
        assert_eq!(inner_color, white);
        assert_eq!(
            (inner.x, inner.y, inner.width, inner.height),
            (3.0, 3.0, 30.0, 20.0)
        );
        assert_eq!(inner_radii.top_left.horizontal, 5.0);
        // No square strips on top of the ring.
        assert!(
            !list
                .items
                .iter()
                .any(|item| matches!(item, DisplayItem::FillRect { color, .. } if *color == blue))
        );
        // A dashed or translucent-background border keeps square strips.
        let list = paint(
            "<body><div></div></body>",
            "body { margin: 0 } div { width: 30px; height: 20px; border: 3px solid blue; \
             border-radius: 8px }",
        );
        assert!(
            list.items
                .iter()
                .any(|item| matches!(item, DisplayItem::FillRect { color, .. } if *color == blue))
        );
    }

    #[test]
    fn iframes_draw_no_border_and_controls_use_a_grey_one() {
        let list = paint("<body><iframe></iframe></body>", "body { margin: 0 }");
        // Only the canvas.
        assert_eq!(list.items.len(), 1);
        let grey = Color::from(css::parse_color("#767676").unwrap());
        // An unstyled control draws the native frame: a 2px-rounded grey
        // ring at the outer edge of its border box.
        let list = paint("<body><input></body>", "body { margin: 0 }");
        assert!(list.items.iter().any(|item| matches!(
            item,
            DisplayItem::FillRoundedRect { color, rect, .. }
                if *color == grey && rect.x == 0.0 && rect.y == 0.0
        )));
        // A control whose author set its border paints that border instead.
        let red = Color::from(css::parse_color("red").unwrap());
        let list = paint(
            "<body><input></body>",
            "body { margin: 0 } input { border: 3px solid red }",
        );
        assert!(
            list.items
                .iter()
                .any(|item| matches!(item, DisplayItem::FillRect { color, rect }
                    if *color == red && rect.height == 3.0))
        );
        assert!(!list.items.iter().any(|item| matches!(
            item,
            DisplayItem::FillRoundedRect { color, .. } if *color == grey
        )));
    }

    #[test]
    fn video_paints_a_backdrop_play_button_and_controls_but_not_when_autoplaying() {
        let black = Color::from(css::parse_color("#0f0f0f").unwrap());
        let is_backdrop = |item: &DisplayItem| {
            matches!(item, DisplayItem::FillRect { color, rect }
                if *color == black && rect.width == 300.0 && rect.height == 150.0)
        };
        let rounded = |list: &DisplayList| {
            list.items
                .iter()
                .filter(|item| matches!(item, DisplayItem::FillRoundedRect { .. }))
                .count()
        };
        let plain = paint("<body><video></video></body>", "body { margin: 0 }");
        assert!(plain.items.iter().any(is_backdrop));
        assert_eq!(rounded(&plain), 1, "play button disc");
        let background = paint(
            "<body><video autoplay muted loop></video></body>",
            "body { margin: 0 }",
        );
        assert!(background.items.iter().any(is_backdrop));
        assert_eq!(rounded(&background), 0);
        let controls = paint(
            "<body><video controls></video></body>",
            "body { margin: 0 }",
        );
        assert!(controls.items.len() > plain.items.len(), "control bar");
    }

    #[test]
    fn youtube_iframes_paint_a_player_placeholder() {
        let list = paint(
            "<body><iframe width=200 height=100 src='https://www.youtube.com/embed/x'></iframe></body>",
            "body { margin: 0 }",
        );
        assert!(list.items.iter().any(|item| matches!(
            item,
            DisplayItem::FillRect { rect, .. } if rect.width == 200.0 && rect.height == 100.0
        )));
        assert!(
            list.items
                .iter()
                .any(|item| matches!(item, DisplayItem::FillRoundedRect { .. }))
        );
    }

    #[test]
    fn box_shadows_paint_under_the_background_last_shadow_first() {
        let list = paint(
            "<body><div>x</div></body>",
            "body { margin: 0 } div { width: 40px; height: 20px; margin: 10px; \
             background-color: white; border-radius: 4px; \
             box-shadow: 2px 3px 6px 1px #ff0000, inset 0 0 2px #00ff00, 0 0 0 0 rgba(0, 0, 255, 0), \
             -1px 0 #0000ff }",
        );
        let shadows: Vec<_> = list
            .items
            .iter()
            .filter_map(|item| match item {
                DisplayItem::BoxShadow {
                    rect,
                    radii,
                    blur,
                    color,
                } => Some((*rect, *radii, *blur, *color)),
                _ => None,
            })
            .collect();
        // The inset and the fully transparent shadows are skipped.
        assert_eq!(shadows.len(), 2);
        let (rect, radii, blur, color) = shadows[0];
        assert_eq!(color.b, 255);
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (9.0, 10.0, 40.0, 20.0)
        );
        assert_eq!((radii.top_left.horizontal, blur), (4.0, 0.0));
        let (rect, radii, blur, color) = shadows[1];
        assert_eq!(color.r, 255);
        // Offset by (2, 3) and grown by the 1px spread on every side.
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (11.0, 12.0, 42.0, 22.0)
        );
        assert_eq!((radii.top_left.horizontal, blur), (5.0, 6.0));
        // Both shadows come right before the background they belong to.
        let background = list
            .items
            .iter()
            .position(|item| matches!(item, DisplayItem::FillRoundedRect { .. }))
            .unwrap();
        assert!(matches!(
            list.items[background - 1],
            DisplayItem::BoxShadow { .. }
        ));
        assert!(matches!(
            list.items[background - 2],
            DisplayItem::BoxShadow { .. }
        ));
    }

    #[test]
    fn a_shrinking_spread_can_remove_a_shadow() {
        let list = paint(
            "<body><div>x</div></body>",
            "body { margin: 0 } div { width: 10px; height: 10px; box-shadow: 0 0 0 -6px red }",
        );
        assert!(
            !list
                .items
                .iter()
                .any(|item| matches!(item, DisplayItem::BoxShadow { .. }))
        );
    }

    #[test]
    fn a_drop_down_select_paints_its_arrow_before_its_text() {
        let list = paint(
            "<body><select><option>One</option></select></body>",
            "body { margin: 0 } select { padding: 0; margin: 0; font-size: 16px }",
        );
        let arrow: Vec<_> = list
            .items
            .iter()
            .filter_map(|item| match item {
                DisplayItem::FillRect { rect, .. } if rect.height == 1.0 => Some(*rect),
                _ => None,
            })
            .collect();
        assert_eq!(arrow.len(), 2 * ARROW_ROWS);
        // "One" (24px) plus 20px of arrow room; one 19.2px line. The arrow
        // sits inside the select's 2px user-agent border, so the padding box
        // runs from 2px to 46px.
        let border = 2.0;
        let right = arrow.iter().map(|rect| rect.right()).fold(0.0, f32::max);
        let left = arrow.iter().map(|rect| rect.x).fold(f32::MAX, f32::min);
        assert_eq!(right, border + 44.0 - ARROW_INSET);
        assert_eq!(left, border + 44.0 - ARROW_INSET - ARROW_WIDTH);
        assert!((arrow[0].y - (border + (19.2 - 5.0) / 2.0)).abs() < 1e-4);
        assert!(matches!(
            list.items.last(),
            Some(DisplayItem::Text { text, .. }) if text == "One"
        ));
    }

    /// Guards the merge with borders (#426): the arrow stays inside a thick
    /// author border instead of painting over it.
    #[test]
    fn a_drop_down_arrow_stays_inside_thick_borders() {
        let list = paint(
            "<body><select><option>One</option></select></body>",
            "body { margin: 0 } select { padding: 0; margin: 0; font-size: 16px; \
             border: 8px solid black }",
        );
        let right = list
            .items
            .iter()
            .filter_map(|item| match item {
                DisplayItem::FillRect { rect, .. } if rect.height == 1.0 => Some(rect.right()),
                _ => None,
            })
            .fold(0.0, f32::max);
        // Border box: 8 + 44 + 8; the padding box ends at 52.
        assert_eq!(right, 52.0 - ARROW_INSET);
    }

    #[test]
    fn filter_wraps_the_box_in_a_layer_carrying_its_functions() {
        let list = paint(
            "<body><div>Hi</div></body>",
            "div { background-color: red; filter: sepia(0.5) blur(2px) }",
        );
        let layer = list.items.iter().find_map(|item| match item {
            DisplayItem::BeginLayer {
                filter, opacity, ..
            } => Some((filter.clone(), *opacity)),
            _ => None,
        });
        let (filter, opacity) = layer.expect("a filtered box paints as a layer");
        assert_eq!(opacity, 1.0);
        assert_eq!(
            &*filter,
            &[
                crate::FilterFunction::Sepia(0.5),
                crate::FilterFunction::Blur(2.0)
            ]
        );
        let unfiltered = paint(
            "<body><div>Hi</div></body>",
            "div { background-color: red }",
        );
        assert!(
            !unfiltered
                .items
                .iter()
                .any(|item| matches!(item, DisplayItem::BeginLayer { .. }))
        );
    }

    #[test]
    fn the_canvas_is_painted_first_with_the_default_canvas_color() {
        let list = paint("<body>Hello</body>", "");
        assert_eq!(
            list.items[0],
            DisplayItem::FillRect {
                rect: layout::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 160.0,
                    height: 120.0
                },
                color: CANVAS_COLOR,
            }
        );
    }

    fn effects_of(list: &DisplayList) -> Vec<&crate::LayerEffect> {
        list.items
            .iter()
            .filter_map(|item| match item {
                DisplayItem::LayerEffect(effect) => Some(effect),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn clip_rect_clip_path_and_masks_become_layer_effects() {
        let html = "<body style='margin:0'><div id=t></div></body>";
        let base = "#t{position:absolute;left:10px;top:20px;width:40px;height:30px;background:red}";
        let none = paint(html, base);
        assert!(effects_of(&none).is_empty());
        // The visually-hidden idiom clips everything.
        let hidden = paint(html, &format!("{base}#t{{clip:rect(1px,1px,1px,1px)}}"));
        match effects_of(&hidden)[..] {
            [crate::LayerEffect::Shape(crate::ClipShape::Rect(rect))] => {
                assert_eq!((rect.width, rect.height), (0.0, 0.0));
            }
            ref other => panic!("{other:?}"),
        }
        let inset = paint(html, &format!("{base}#t{{clip-path:inset(5px 10px)}}"));
        match effects_of(&inset)[..] {
            [crate::LayerEffect::Shape(crate::ClipShape::Rect(rect))] => {
                assert_eq!(
                    *rect,
                    layout::Rect {
                        x: 20.0,
                        y: 25.0,
                        width: 20.0,
                        height: 20.0
                    }
                );
            }
            ref other => panic!("{other:?}"),
        }
        let circle = paint(html, &format!("{base}#t{{clip-path:circle(50% at 0 0)}}"));
        assert!(matches!(
            effects_of(&circle)[..],
            [crate::LayerEffect::Shape(crate::ClipShape::Ellipse(_))]
        ));
        let polygon = paint(
            html,
            &format!("{base}#t{{clip-path:polygon(0 0, 100% 0, 50% 100%)}}"),
        );
        assert!(matches!(
            effects_of(&polygon)[..],
            [crate::LayerEffect::Shape(crate::ClipShape::Polygon { .. })]
        ));
        let masked = paint(
            html,
            &format!(
                "{base}#t{{mask:linear-gradient(black,transparent) no-repeat,\
                 linear-gradient(black,black) subtract}}"
            ),
        );
        match effects_of(&masked)[..] {
            [crate::LayerEffect::Mask(layers)] => {
                assert_eq!(layers.len(), 2);
                assert_eq!(layers[1].composite, crate::MaskComposite::Subtract);
                assert!(matches!(
                    layers[0].items[..],
                    [DisplayItem::LinearGradient { .. }]
                ));
            }
            ref other => panic!("{other:?}"),
        }
        // Without positioning, `clip` has no effect.
        let static_clip = paint(
            html,
            "#t{width:40px;height:30px;background:red;clip:rect(0 0 0 0)}",
        );
        assert!(effects_of(&static_clip).is_empty());
    }

    #[test]
    fn text_is_painted_at_its_baseline_after_all_block_backgrounds() {
        let list = paint(
            "<body><div>Hello</div><p>World</p></body>",
            "body { margin: 0 } div { background-color: red } p { margin: 0; background-color: blue }",
        );
        let summary = list
            .items
            .iter()
            .map(|item| match item {
                DisplayItem::FillRect { color, .. } => format!("fill {}", color.b),
                DisplayItem::FillRoundedRect { color, .. } => format!("round {}", color.b),
                DisplayItem::Text { text, baseline, .. } => format!("text {text} {baseline:.1}"),
                DisplayItem::Image { .. } => "image".to_owned(),
                DisplayItem::BoxShadow { .. } => "shadow".to_owned(),
                DisplayItem::LinearGradient { .. } => "gradient".to_owned(),
                DisplayItem::BackgroundImage { .. } => "background image".to_owned(),
                DisplayItem::StrokeLine { .. } => "line".to_owned(),
                DisplayItem::Clip { .. } => "clip".to_owned(),
                DisplayItem::BackdropBlur { .. } => "backdrop blur".to_owned(),
                DisplayItem::BeginLayer { .. } => "layer".to_owned(),
                DisplayItem::EndLayer => "end layer".to_owned(),
                DisplayItem::LayerEffect(_) => "layer effect".to_owned(),
            })
            .collect::<Vec<_>>();
        // Canvas, then both block backgrounds, then the text of both blocks
        // (CSS 2.2 Appendix E). Baselines are 14.4px below each line top.
        assert_eq!(
            summary,
            [
                "fill 255",
                "fill 0",
                "fill 255",
                "text Hello 14.4",
                "text World 33.6"
            ]
        );
    }

    #[test]
    fn input_values_are_painted_clipped_to_the_control() {
        let list = paint(
            "<body><input style='width: 40px; padding: 0 2px; font-size: 16px' value='much too long'></body>",
            "body { margin: 0 }",
        );
        let (text, clip) = list
            .items
            .iter()
            .find_map(|item| match item {
                DisplayItem::Text { text, clip, .. } => Some((text.as_str(), *clip)),
                _ => None,
            })
            .expect("the value is painted");
        assert_eq!(text, "much too long");
        // The padding box: inside the input's 2px user-agent border.
        let clip = clip.expect("control text is clipped");
        assert_eq!((clip.x, clip.width), (2.0, 44.0));
    }

    #[test]
    fn border_radius_rounds_the_background_and_fits_the_box() {
        let list = paint(
            "<body><div>Hi</div><p>Square</p></body>",
            "body { margin: 0 } div { height: 30px; background-color: red; border-radius: 3px 40px } \
             p { margin: 0; background-color: blue; border-radius: 0 }",
        );
        let DisplayItem::FillRoundedRect { rect, radii, color } = list.items[1] else {
            panic!("expected a rounded background, got {:?}", list.items[1]);
        };
        assert_eq!((rect.width, rect.height, color.r), (160.0, 30.0, 255));
        // 40px + 40px exceeds the 30px height, so radii scale by 30 / 43.
        let scale = 30.0 / 43.0;
        assert!((radii.top_left.horizontal - 3.0 * scale).abs() < 1e-4);
        assert!((radii.top_right.vertical - 40.0 * scale).abs() < 1e-4);
        assert!(matches!(list.items[2], DisplayItem::FillRect { .. }));
    }

    #[test]
    fn scrolling_moves_content_up_and_keeps_the_canvas_on_screen() {
        let document =
            html::parse_raw_html("<body><div id=\"a\">Top</div><div id=\"b\">Bottom</div></body>");
        let styles = css::style_document(
            &document,
            &[css::parse_stylesheet(
                "body { margin: 0 } div { height: 100px; background-color: red }",
            )],
        );
        let tree = layout_document(
            &document,
            &styles,
            Size {
                width: 160.0,
                height: 120.0,
            },
            &TestFont,
        );

        let top = paint_document_scrolled(&tree, 0.0);
        assert_eq!(top.items, paint_document(&tree).items);

        let list = paint_document_scrolled(&tree, 100.0);
        // The canvas stays at the viewport; only the second div is visible.
        assert_eq!(
            list.items[0],
            DisplayItem::FillRect {
                rect: tree.root.rect,
                color: CANVAS_COLOR,
            }
        );
        let fills: Vec<_> = list.items[1..]
            .iter()
            .filter_map(|item| match item {
                DisplayItem::FillRect { rect, .. } => Some(rect.y),
                _ => None,
            })
            .collect();
        assert_eq!(fills, [0.0]);
        let texts: Vec<_> = list
            .items
            .iter()
            .filter_map(|item| match item {
                DisplayItem::Text { text, baseline, .. } => Some((text.as_str(), *baseline)),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].0, "Bottom");
        assert!((texts[0].1 - 14.4).abs() < 0.01);
    }
}

#[cfg(test)]
mod text_background_tests {
    use super::*;
    use layout::{FontMetrics, Size, layout_document};
    use render_test_metrics::Metrics;
    mod render_test_metrics {
        pub struct Metrics;
        impl layout::FontMetrics for Metrics {
            fn advance(&self, c: char, size: f32) -> f32 {
                if c == 'W' { size } else { size / 4.0 }
            }
            fn vertical_metrics(&self, size: f32) -> layout::VerticalMetrics {
                layout::VerticalMetrics {
                    ascent: size * 0.8,
                    descent: size * 0.2,
                    line_gap: 0.0,
                }
            }
        }
    }
    fn tree() -> LayoutTree {
        let doc = html::parse_raw_html("<body><p>WiWi</p><p>lower</p></body>");
        let styles = css::style_document(&doc, &[]);
        layout_document(
            &doc,
            &styles,
            Size {
                width: 200.0,
                height: 100.0,
            },
            &Metrics,
        )
    }
    #[test]
    fn empty_text_background_hook_preserves_normal_output_exactly() {
        let tree = tree();
        for scroll in [0.0, 12.5] {
            assert_eq!(
                paint_document_scrolled(&tree, scroll),
                paint_document_scrolled_with_text_backgrounds(&tree, scroll, |_| Vec::new())
            );
        }
    }
    #[test]
    fn backgrounds_are_before_their_text_and_follow_scroll_coordinates() {
        let tree = tree();
        let color = Color {
            r: 255,
            g: 220,
            b: 0,
            a: 140,
        };
        let scroll = 3.0;
        let list = paint_document_scrolled_with_text_backgrounds(&tree, scroll, |text| {
            vec![PaintBox {
                rect: layout::Rect {
                    x: text.rect.x + Metrics.text_width("W", text.font_size),
                    y: text.rect.y,
                    width: Metrics.text_width("i", text.font_size),
                    height: text.rect.height,
                },
                background: Some(color),
            }]
        });
        let original = tree
            .paint_order()
            .into_iter()
            .filter_map(|item| {
                if let PaintItem::Text(text) = item {
                    Some(text)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        for (index, item) in list.items.iter().enumerate() {
            if let DisplayItem::Text { text, baseline, .. } = item {
                let source = original.iter().find(|t| t.text == *text).unwrap();
                assert_eq!(*baseline, source.baseline - scroll);
                let DisplayItem::FillRect {
                    rect,
                    color: actual,
                } = list.items[index - 1]
                else {
                    panic!("missing text background")
                };
                assert_eq!(actual, color);
                assert_eq!(rect.y, source.rect.y - scroll);
                assert_eq!(rect.width, Metrics.text_width("i", source.font_size));
                assert!(rect.width < source.rect.width);
            }
        }
    }
    #[test]
    fn offscreen_fragments_do_not_request_backgrounds() {
        let tree = tree();
        let mut count = 0;
        paint_document_scrolled_with_text_backgrounds(&tree, 10000.0, |_| {
            count += 1;
            vec![]
        });
        assert_eq!(count, 0);
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use layout::{ImageKey, ImageMetrics, Size, layout_document_with_images};

    struct Metrics;

    impl layout::FontMetrics for Metrics {
        fn advance(&self, _: char, size: f32) -> f32 {
            size / 2.0
        }
        fn vertical_metrics(&self, size: f32) -> layout::VerticalMetrics {
            layout::VerticalMetrics {
                ascent: size * 0.8,
                descent: size * 0.2,
                line_gap: 0.0,
            }
        }
    }

    struct Images;

    impl ImageMetrics for Images {
        fn natural_size(&self, _: &ImageKey) -> Option<Size> {
            Some(Size {
                width: 30.0,
                height: 10.0,
            })
        }
    }

    #[test]
    fn replaced_boxes_paint_their_picture_in_the_content_box_after_the_background() {
        let document = html::parse_raw_html(
            "<body><img src=a.png><div style=height:300px></div><img src=b.png></body>",
        );
        let styles = css::style_document(
            &document,
            &[css::parse_stylesheet(
                "body { margin: 0 } img { display: block; padding: 2px; background-color: red }",
            )],
        );
        let tree = layout_document_with_images(
            &document,
            &styles,
            Size {
                width: 200.0,
                height: 100.0,
            },
            &Metrics,
            &Images,
        );
        let list = paint_document_scrolled(&tree, 0.0);
        let background = list
            .items
            .iter()
            .position(|item| matches!(item, DisplayItem::FillRect { color, .. } if color.g == 0))
            .expect("image background");
        let image = list
            .items
            .iter()
            .position(|item| matches!(item, DisplayItem::Image { .. }))
            .expect("image item");
        assert!(image > background);
        assert_eq!(
            list.items[image],
            DisplayItem::Image {
                rect: layout::Rect {
                    x: 2.0,
                    y: 2.0,
                    width: 30.0,
                    height: 10.0
                },
                image: ImageKey::Src("a.png".into()),
                fit: layout::ObjectFit::Fill,
                position: (
                    layout::LengthPercentage::Percent(50.0),
                    layout::LengthPercentage::Percent(50.0),
                ),
            }
        );
        // The second image is far below the viewport and culled.
        let images = list
            .items
            .iter()
            .filter(|item| matches!(item, DisplayItem::Image { .. }))
            .count();
        assert_eq!(images, 1);
    }
}
