//! Element scroll metrics (`scrollTop`, `scrollLeft`, `scrollHeight`,
//! `scrollWidth`) and the `innerText` getter/setter.
//!
//! Script bindings have no access to real layout results, so both features are
//! approximations built from computed styles and the DOM tree. Each API
//! documents its limitation next to the method that implements it.

use css::ComputedStyles;
use html::{HTMLDocument, NodeID, NodeKind};
use js::{JsError, Object, Value};
use std::sync::{Arc, Mutex};

use crate::document::Document;
use crate::dom_exception::DomException;

/// Which axis a scroll metric refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScrollAxis {
    /// The horizontal axis (`scrollLeft`, `scrollWidth`).
    X,
    /// The vertical axis (`scrollTop`, `scrollHeight`).
    Y,
}

fn px(value: Option<&str>) -> Option<f64> {
    let value = value?.trim();
    if value == "0" {
        return Some(0.0);
    }
    value.strip_suffix("px")?.trim().parse().ok()
}

fn style_px(styles: &ComputedStyles, node: NodeID, property: &str) -> f64 {
    px(styles.value_for(node, property)).unwrap_or(0.0)
}

/// Returns the border-box extent `(width, height)` of `node` in CSS pixels:
/// the declared `px` size when present, otherwise the extent of its in-flow
/// element children stacked as blocks (height summed, width maximized) plus
/// padding and borders.
fn box_extent(source: &HTMLDocument, styles: &ComputedStyles, node: NodeID) -> (f64, f64) {
    if matches!(styles.value_for(node, "display"), Some("none")) {
        return (0.0, 0.0);
    }
    let (content_w, content_h) = children_extent(source, styles, node);
    let pad_w = style_px(styles, node, "padding-left") + style_px(styles, node, "padding-right");
    let pad_h = style_px(styles, node, "padding-top") + style_px(styles, node, "padding-bottom");
    let border_w =
        style_px(styles, node, "border-left-width") + style_px(styles, node, "border-right-width");
    let border_h =
        style_px(styles, node, "border-top-width") + style_px(styles, node, "border-bottom-width");
    let border_box = styles.value_for(node, "box-sizing") == Some("border-box");
    let axis = |declared: Option<f64>, content: f64, pad: f64, border: f64| match declared {
        Some(size) if border_box => size,
        Some(size) => size + pad + border,
        None => content + pad + border,
    };
    (
        axis(
            px(styles.value_for(node, "width")),
            content_w,
            pad_w,
            border_w,
        ),
        axis(
            px(styles.value_for(node, "height")),
            content_h,
            pad_h,
            border_h,
        ),
    )
}

fn children_extent(source: &HTMLDocument, styles: &ComputedStyles, node: NodeID) -> (f64, f64) {
    let (mut width, mut height) = (0.0_f64, 0.0_f64);
    let Some(entry) = source.get_node(node) else {
        return (0.0, 0.0);
    };
    for child in entry.get_children() {
        if !matches!(
            source.get_node(*child).map(|c| c.get_kind()),
            Some(NodeKind::Element(_))
        ) {
            continue;
        }
        let (w, h) = box_extent(source, styles, *child);
        if matches!(
            styles.value_for(*child, "position"),
            Some("absolute" | "fixed")
        ) {
            width = width.max(w + style_px(styles, *child, "left"));
            height = height.max(h + style_px(styles, *child, "top"));
        } else {
            width = width.max(w);
            height += h;
        }
    }
    (width, height)
}

fn overflow_scrollable(styles: &ComputedStyles, node: NodeID, axis: ScrollAxis) -> bool {
    let shorthand = styles.value_for(node, "overflow").unwrap_or("visible");
    let mut parts = shorthand.split_whitespace();
    let first = parts.next().unwrap_or("visible");
    let second = parts.next().unwrap_or(first);
    let (longhand, fallback) = match axis {
        ScrollAxis::X => ("overflow-x", first),
        ScrollAxis::Y => ("overflow-y", second),
    };
    let value = styles.value_for(node, longhand).unwrap_or(fallback);
    matches!(value, "auto" | "scroll" | "hidden")
}

fn is_block_level(styles: &ComputedStyles, node: NodeID, name: &str) -> bool {
    match styles.value_for(node, "display") {
        Some(display) => !(display.starts_with("inline") || display == "contents"),
        None => matches!(
            name,
            "address"
                | "article"
                | "aside"
                | "blockquote"
                | "body"
                | "dd"
                | "details"
                | "div"
                | "dl"
                | "dt"
                | "fieldset"
                | "figcaption"
                | "figure"
                | "footer"
                | "form"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "header"
                | "hr"
                | "html"
                | "li"
                | "main"
                | "nav"
                | "ol"
                | "p"
                | "pre"
                | "section"
                | "table"
                | "tr"
                | "ul"
        ),
    }
}

struct TextBuilder {
    out: String,
    pending_break: bool,
}

impl TextBuilder {
    fn at_line_start(&self) -> bool {
        self.out.is_empty() || self.out.ends_with('\n')
    }

    fn flush_break(&mut self) {
        if self.pending_break && !self.out.is_empty() {
            let trimmed = self.out.trim_end_matches(' ').len();
            self.out.truncate(trimmed);
            if !self.out.ends_with('\n') {
                self.out.push('\n');
            }
        }
        self.pending_break = false;
    }

    fn text(&mut self, data: &str, preserve: bool) {
        self.flush_break();
        if preserve {
            self.out.push_str(data);
            return;
        }
        for ch in data.chars() {
            if ch.is_ascii_whitespace() {
                if !self.at_line_start() && !self.out.ends_with(' ') {
                    self.out.push(' ');
                }
            } else {
                self.out.push(ch);
            }
        }
    }
}

fn collect_inner_text(
    source: &HTMLDocument,
    styles: &ComputedStyles,
    node: NodeID,
    builder: &mut TextBuilder,
    preserve: bool,
) {
    let Some(entry) = source.get_node(node) else {
        return;
    };
    match entry.get_kind() {
        NodeKind::Text(data) => builder.text(data, preserve),
        NodeKind::Element(element) => {
            let name = element.get_name().to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "script" | "style" | "head" | "title" | "template" | "noscript"
            ) || styles.value_for(node, "display") == Some("none")
                || matches!(
                    styles.value_for(node, "visibility"),
                    Some("hidden" | "collapse")
                )
            {
                return;
            }
            if name == "br" {
                builder.pending_break = false;
                builder.out.push('\n');
                return;
            }
            let block = is_block_level(styles, node, &name);
            let preserve = preserve
                || name == "pre"
                || styles
                    .value_for(node, "white-space")
                    .is_some_and(|v| v.starts_with("pre"));
            if block {
                builder.pending_break = true;
            }
            for child in entry.get_children().clone() {
                collect_inner_text(source, styles, child, builder, preserve);
            }
            if block {
                builder.pending_break = true;
            }
        }
        _ => {}
    }
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

impl Document {
    /// Returns the scrollable overflow size of `node` along `axis`, in CSS
    /// pixels, as `Element.scrollWidth` / `scrollHeight` report it.
    ///
    /// Limitation: there is no real layout in the script bindings, so the
    /// content extent is estimated from `px` sizes: in-flow element children
    /// are stacked as blocks (heights summed, widths maximized), absolutely
    /// positioned children contribute `left/top + size`, and text/inline
    /// content contributes nothing. The result is
    /// `max(client size, estimated extent)`. Detached and `display: none`
    /// elements report `0`.
    pub fn scroll_size(&self, node: NodeID, axis: ScrollAxis) -> f64 {
        let Some(source) = self.source_document.as_ref() else {
            return 0.0;
        };
        if !self.is_connected(node) {
            return 0.0;
        }
        let styles = self.computed_styles();
        if matches!(styles.value_for(node, "display"), Some("none")) {
            return 0.0;
        }
        let client = self.client_size(node);
        let client = match axis {
            ScrollAxis::X => client.width,
            ScrollAxis::Y => client.height,
        };
        let (cw, ch) = children_extent(source, &styles, node);
        let extent = match axis {
            ScrollAxis::X => {
                cw + style_px(&styles, node, "padding-left")
                    + style_px(&styles, node, "padding-right")
            }
            ScrollAxis::Y => {
                ch + style_px(&styles, node, "padding-top")
                    + style_px(&styles, node, "padding-bottom")
            }
        };
        client.max(extent.round())
    }

    /// Returns the current scroll offset of `node` along `axis` in CSS pixels
    /// (`Element.scrollLeft` / `scrollTop`).
    ///
    /// Elements whose `overflow` on that axis is `visible` (or unset), and
    /// detached elements, are not scroll containers and always report `0`.
    /// The stored offset is re-clamped to `[0, scrollSize - clientSize]` on
    /// every read so it follows content or style changes.
    pub fn scroll_offset(&self, node: NodeID, axis: ScrollAxis) -> f64 {
        let Some(stored) = self.scroll_offsets.get(&(node, axis)) else {
            return 0.0;
        };
        self.clamp_scroll(node, axis, *stored)
    }

    fn clamp_scroll(&self, node: NodeID, axis: ScrollAxis, value: f64) -> f64 {
        if !self.is_connected(node) || !overflow_scrollable(&self.computed_styles(), node, axis) {
            return 0.0;
        }
        let client = self.client_size(node);
        let client = match axis {
            ScrollAxis::X => client.width,
            ScrollAxis::Y => client.height,
        };
        let max = (self.scroll_size(node, axis) - client).max(0.0);
        if value.is_nan() {
            0.0
        } else {
            value.clamp(0.0, max)
        }
    }

    /// Implements the `Element.scrollTop` / `scrollLeft` setters: stores
    /// `value` clamped to the scrollable range (see [`Self::scroll_offset`]).
    /// Non-scroll-container elements ignore the assignment. No `scroll`
    /// event is dispatched.
    pub fn set_scroll_offset(&mut self, node: NodeID, axis: ScrollAxis, value: f64) {
        let clamped = self.clamp_scroll(node, axis, value);
        self.scroll_offsets.insert((node, axis), clamped);
    }

    /// Implements the `HTMLElement.innerText` getter for `node`.
    ///
    /// Approximation of the "rendered text" algorithm: text nodes are
    /// whitespace-collapsed (preserved under `<pre>`/`white-space: pre*`),
    /// `display: none`, `visibility: hidden`, `<script>`, `<style>` and
    /// similar subtrees are skipped, `<br>` yields `\n`, and block-level
    /// elements (by computed `display`, or by tag name when none is cascaded)
    /// are separated by a single `\n`. CSS `text-transform`, the two-newline
    /// paragraph margins, and table cell tabs are not modeled. Detached or
    /// non-rendered elements return their `textContent`, as the spec says.
    pub fn inner_text(&self, node: NodeID) -> String {
        let Some(source) = self.source_document.as_ref() else {
            return String::new();
        };
        let styles = self.computed_styles();
        let rendered = self.is_connected(node)
            && styles.value_for(node, "display") != Some("none")
            && !matches!(styles.value_for(node, "visibility"), Some("hidden"));
        if !rendered {
            return source.text_content(node).unwrap_or_default();
        }
        let mut builder = TextBuilder {
            out: String::new(),
            pending_break: false,
        };
        let Some(entry) = source.get_node(node) else {
            return String::new();
        };
        for child in entry.get_children().clone() {
            collect_inner_text(source, &styles, child, &mut builder, false);
        }
        builder.out.trim_end_matches(' ').to_string()
    }

    /// Implements the `HTMLElement.innerText` setter: replaces the children of
    /// `node` with the text in `value`, where each `\n` (or `\r\n`) becomes a
    /// `<br>` element and everything else is literal text (never parsed as
    /// markup).
    pub fn set_inner_text(&mut self, node: NodeID, value: &str) -> Result<(), DomException> {
        let normalized = value.replace("\r\n", "\n").replace('\r', "\n");
        let markup = normalized
            .split('\n')
            .map(escape_html)
            .collect::<Vec<_>>()
            .join("<br>");
        self.set_inner_html(node, &markup)
    }
}

/// Defines `scrollTop`, `scrollLeft`, `scrollHeight`, `scrollWidth`, and
/// `innerText` on an element wrapper.
pub(crate) fn define_scroll_properties(
    object: &Object,
    node: NodeID,
    document: &Arc<Mutex<Document>>,
) {
    for (name, axis) in [("scrollTop", ScrollAxis::Y), ("scrollLeft", ScrollAxis::X)] {
        let getter = document.clone();
        let setter = document.clone();
        object.define_accessor(
            name,
            Arc::new(move || {
                Ok(Value::Number(
                    getter.lock().unwrap().scroll_offset(node, axis),
                ))
            }),
            Some(Arc::new(move |value| {
                let number = match value {
                    Value::Number(number) => number,
                    other => other.to_string().trim().parse().unwrap_or(f64::NAN),
                };
                setter.lock().unwrap().set_scroll_offset(node, axis, number);
                Ok(())
            })),
        );
    }
    for (name, axis) in [
        ("scrollHeight", ScrollAxis::Y),
        ("scrollWidth", ScrollAxis::X),
    ] {
        let getter = document.clone();
        object.define_accessor(
            name,
            Arc::new(move || {
                Ok(Value::Number(
                    getter.lock().unwrap().scroll_size(node, axis),
                ))
            }),
            None,
        );
    }
    let getter = document.clone();
    let setter = document.clone();
    object.define_accessor(
        "innerText",
        Arc::new(move || Ok(Value::String(getter.lock().unwrap().inner_text(node)))),
        Some(Arc::new(move |value| {
            let text = match value {
                Value::Null => String::new(),
                other => other.to_string(),
            };
            setter
                .lock()
                .unwrap()
                .set_inner_text(node, &text)
                .map_err(|error| JsError::new(error.to_string()))
        })),
    );
}

#[cfg(test)]
mod tests {
    use crate::document::{Document, register_document};
    use html::parse_raw_html;
    use js::{Realm, Value};

    fn realm_with(body: &str) -> Realm {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html(format!(
                "<!DOCTYPE html><html><head></head><body>{body}</body></html>"
            ))),
        )
        .unwrap();
        realm
    }

    fn eval(realm: &mut Realm, script: &str) -> Value {
        realm
            .evaluate_script(script)
            .unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    #[test]
    fn scroll_offsets_clamp_and_non_scrollable_is_zero() {
        let mut realm = realm_with(
            "<div id='s' style='overflow: auto; width: 100px; height: 50px'>\
             <div style='width: 300px; height: 200px'></div></div>\
             <div id='v' style='width: 100px; height: 50px'><div style='height: 200px'></div></div>",
        );
        let script = "var s = document.getElementById('s'); var v = document.getElementById('v');\
             s.scrollTop = 1000; s.scrollLeft = 20; v.scrollTop = 30; \
             [s.scrollHeight, s.scrollWidth, s.scrollTop, s.scrollLeft, v.scrollTop].join(',')";
        assert_eq!(
            eval(&mut realm, script),
            Value::String("200,300,150,20,0".into())
        );
        assert_eq!(
            eval(&mut realm, "s.scrollTop = -5; s.scrollTop"),
            Value::Number(0.0)
        );
    }

    #[test]
    fn inner_text_skips_hidden_and_breaks_blocks() {
        let mut realm = realm_with(
            "<div id='t'><p>Hello   <b>world</b></p><span style='display:none'>x</span>\
             <div>line<br>two</div><script>1</script></div>",
        );
        assert_eq!(
            eval(&mut realm, "document.getElementById('t').innerText"),
            Value::String("Hello world\nline\ntwo".into())
        );
    }

    #[test]
    fn inner_text_setter_uses_br_and_escapes() {
        let mut realm = realm_with("<div id='t'><i>old</i></div>");
        assert_eq!(
            eval(
                &mut realm,
                "var t = document.getElementById('t'); t.innerText = 'a<b>\\nc'; \
                 t.innerHTML + '|' + t.childNodes.length"
            ),
            Value::String("a&lt;b><br>c|3".into())
        );
    }
}
