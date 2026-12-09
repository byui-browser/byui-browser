//! In-process rendering demo using the layout team's HTML -> paint -> frame API.
//! The demo evaluates its page script once per document load before painting.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::Duration;

use browser::{BrowserRuntime, Page};
use devtools::performance::{EventCategory, PerformanceLog, TimelineEvent};
use html::{NodeID, NodeKind};
use layout::{FontMetrics, ImageKey, LayoutTree, Size, layout_document_with_images};
use render::{Compositor, FontCollection, Frame, ImageStore, OutlineFont};
use tiny_skia::Pixmap;
use unicode_segmentation::UnicodeSegmentation;
use webapis::{AlertSink, ConsoleSink, LocationNavigate, ViewportSize};

type ElementBoxModel = ([f32; 2], [f32; 4], [f32; 4], [f32; 4]);

pub(crate) struct DevtoolsConsole(pub(crate) Arc<Mutex<devtools::Console>>);

impl ConsoleSink for DevtoolsConsole {
    fn log(&self, message: &str) {
        if let Ok(mut console) = self.0.lock() {
            console.log(devtools::Level::Log, message);
        }
    }

    fn warn(&self, message: &str) {
        if let Ok(mut console) = self.0.lock() {
            console.log(devtools::Level::Warn, message);
        }
    }

    fn error(&self, message: &str) {
        if let Ok(mut console) = self.0.lock() {
            console.log(devtools::Level::Error, message);
        }
    }
}

struct NoopConsole;

impl ConsoleSink for NoopConsole {
    fn log(&self, _message: &str) {}
}

/// The system font all page text uses, set once by [`load_page_font`].
static PAGE_FONT: OnceLock<Option<OutlineFont>> = OnceLock::new();

/// Loads the first of `files` that parses as a font as the page font.
///
/// Each platform shell lists its default serif font first, since browsers
/// show pages without author fonts in a serif face. Only the first call has
/// an effect. If no file loads, or this is never called (as in unit tests),
/// pages use the built-in bitmap font.
pub(crate) fn load_page_font(files: Vec<PathBuf>) {
    PAGE_FONT.get_or_init(|| {
        let candidates = files.len();
        let font = OutlineFont::load_first(files);
        if font.is_some() {
            log::debug!("page font loaded (first loadable of {candidates} candidate files)");
        } else {
            log::warn!(
                "no page font could be loaded from {candidates} candidate files; using the built-in bitmap font"
            );
        }
        font
    });
}

/// The loaded page font, or `None` to use the built-in bitmap font.
///
/// `font-family` is not supported yet, so every element shares this font.
fn page_font() -> Option<&'static OutlineFont> {
    PAGE_FONT.get().and_then(Option::as_ref)
}

/// The decoded `<img>` files of the page decoded last, kept so relayouts
/// (window resizes, zoom) reuse them instead of decoding again. Pages are
/// recognized by their shared image list (`Arc::ptr_eq`), so a clone of the
/// same loaded page hits and a newly loaded page replaces the entry.
type DecodedImages = (Arc<[browser::ImageResource]>, Arc<ImageStore>);
static DECODED_IMAGES: Mutex<Option<DecodedImages>> = Mutex::new(None);

/// Decodes `page`'s downloaded images into a store keyed by their `src`,
/// reusing the previous result for the same page.
fn decoded_images(page: &Page) -> Arc<ImageStore> {
    let resources = &page.resources.images;
    if resources.is_empty() {
        return Arc::new(ImageStore::new());
    }
    let mut cached = DECODED_IMAGES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some((list, store)) = cached.as_ref()
        && Arc::ptr_eq(list, resources)
    {
        return Arc::clone(store);
    }
    let mut store = ImageStore::new();
    let encoded: Vec<(ImageKey, &[u8])> = resources
        .iter()
        .map(|image| (ImageKey::Src(image.src.clone()), image.bytes.as_ref()))
        .collect();
    for (image, decoded) in resources.iter().zip(store.insert_encoded_batch(&encoded)) {
        if !decoded {
            log::warn!(
                "image {} could not be decoded; it shows as broken",
                image.url
            );
        }
    }
    log::debug!(
        "decoded {} of {} images for {}",
        store.len(),
        resources.len(),
        page.url
    );
    let store = Arc::new(store);
    *cached = Some((Arc::clone(resources), Arc::clone(&store)));
    store
}

/// The `@font-face` fonts of the page decoded last, kept like
/// [`DECODED_IMAGES`] so relayouts reuse them.
type DecodedFonts = (Arc<[browser::FontResource]>, Arc<FontCollection>);
static DECODED_FONTS: Mutex<Option<DecodedFonts>> = Mutex::new(None);

/// The fonts layout measures and the compositor draws `page` with: the
/// system page font (or the bitmap fallback) as the default, plus the page's
/// downloaded web fonts, parsed once per page.
fn page_fonts(page: &Page) -> FontCollection {
    let mut fonts = FontCollection::new(page_font().cloned());
    let resources = &page.resources.fonts;
    if resources.is_empty() {
        crate::page_fonts::add_system_faces(&mut fonts);
        return fonts;
    }
    let mut cached = DECODED_FONTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let faces = match cached.as_ref() {
        Some((list, faces)) if Arc::ptr_eq(list, resources) => Arc::clone(faces),
        _ => {
            let mut faces = FontCollection::new(None);
            for font in resources.iter() {
                if !faces.add_face(&font.family, font.weight, font.italic, &font.bytes) {
                    log::warn!(
                        "web font {} for {:?} could not be parsed; text falls back",
                        font.url,
                        font.family
                    );
                }
            }
            log::debug!(
                "parsed {} of {} web fonts for {}",
                faces.face_count(),
                resources.len(),
                page.url
            );
            let faces = Arc::new(faces);
            *cached = Some((Arc::clone(resources), Arc::clone(&faces)));
            faces
        }
    };
    fonts.extend_faces(&faces);
    crate::page_fonts::add_system_faces(&mut fonts);
    fonts
}

/// Renders `page` into a `width` × `height` device-pixel frame, first
/// evaluating its script if that has not happened yet. `scale_factor` is
/// device pixels per CSS pixel.
#[cfg(test)]
fn render_demo(
    page: &browser::Page,
    width: u32,
    height: u32,
    scale_factor: f64,
    alert_sink: Arc<dyn AlertSink>,
    runtime: &BrowserRuntime,
    scripts_evaluated: &mut bool,
) -> Frame {
    if !*scripts_evaluated {
        // The completion value is not part of painting. `alert` returns
        // `undefined`, so requiring the welcome string aborts the first draw
        // and the window never opens.
        evaluate_page_script(page, Arc::clone(&alert_sink), runtime.clone());
        *scripts_evaluated = true;
    }
    render_document(
        page,
        width,
        height,
        scale_factor,
        alert_sink,
        runtime,
        scripts_evaluated,
    )
}

/// Lays out and paints `page`, unscrolled, into a `width` × `height`
/// device-pixel frame, first evaluating its script if that has not happened
/// yet.
#[cfg(test)]
fn render_document(
    page: &Page,
    width: u32,
    height: u32,
    scale_factor: f64,
    alert_sink: Arc<dyn AlertSink>,
    runtime: &BrowserRuntime,
    scripts_evaluated: &mut bool,
) -> Frame {
    if !*scripts_evaluated {
        evaluate_page_script(page, alert_sink, runtime.clone());
        *scripts_evaluated = true;
    }
    let layout = PageLayout::for_device(page, width, height, scale_factor);
    compose_frame(&layout, width, height, scale_factor, 0.0)
}

/// Paints `layout` scrolled down by `scroll_y` CSS pixels into a
/// `width` × `height` device-pixel frame.
///
/// With a system page font, text is rasterized at device resolution. The
/// bitmap fallback renders at one device pixel per CSS pixel, so its frame is
/// the CSS-pixel viewport size and [`render_page`] scales it up. The scroll
/// offset is snapped to whole frame pixels so text does not shimmer while
/// scrolling.
#[cfg(test)]
fn compose_frame(layout: &PageLayout, width: u32, height: u32, scale: f64, scroll: f32) -> Frame {
    compose_frame_with_find(layout, width, height, scale, scroll, None, false)
}

fn compose_frame_with_find(
    layout: &PageLayout,
    width: u32,
    height: u32,
    scale_factor: f64,
    scroll_y: f32,
    find: Option<&crate::find_in_page::FindInPage>,
    dark: bool,
) -> Frame {
    let (css_width, css_height) = layout.css_size;
    let mut backgrounds = layout.text_backgrounds(find, dark);
    let mut display_list = |scroll| {
        if backgrounds.is_empty() {
            paint::paint_document_scrolled(&layout.tree, scroll)
        } else {
            paint::paint_document_scrolled_with_text_backgrounds(&layout.tree, scroll, |text| {
                backgrounds
                    .remove(&(text as *const layout::TextFragment))
                    .unwrap_or_default()
            })
        }
    };
    // With an outline default font, text is rasterized at device
    // resolution; the bitmap fallback renders one device pixel per CSS
    // pixel and [`render_page`] scales the frame up.
    if layout.fonts.default_font().is_some() {
        let scale = scale_factor as f32;
        let scroll_y = (scroll_y * scale).round() / scale;
        let display_list = display_list(scroll_y);
        Compositor::new(width, height).compose_page(
            &display_list,
            &layout.fonts,
            &layout.images,
            scale,
        )
    } else {
        let display_list = display_list(scroll_y.round());
        Compositor::new(css_width, css_height).compose_page(
            &display_list,
            &layout.fonts,
            &layout.images,
            1.0,
        )
    }
}

/// Returns the CSS-pixel viewport for a `width` × `height` device-pixel page
/// area at `scale_factor` device pixels per CSS pixel.
pub(crate) fn css_viewport(width: u32, height: u32, scale_factor: f64) -> (u32, u32) {
    (
        (width as f64 / scale_factor).ceil() as u32,
        (height as f64 / scale_factor).ceil() as u32,
    )
}

/// What a page's media queries can observe besides its viewport size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PageMedia {
    /// Whether the browser's appearance is dark, which pages see as
    /// `prefers-color-scheme: dark`.
    pub(crate) prefers_dark: bool,
    /// Device pixels per CSS pixel.
    pub(crate) device_pixel_ratio: f32,
}

impl Default for PageMedia {
    fn default() -> Self {
        Self {
            prefers_dark: false,
            device_pixel_ratio: 1.0,
        }
    }
}

impl PageMedia {
    /// The style context for a `width` × `height` CSS-pixel viewport.
    fn style_context(self, (width, height): (u32, u32)) -> css::StyleContext {
        css::StyleContext {
            viewport_width: width as f32,
            viewport_height: height as f32,
            screen: true,
            prefers_dark: self.prefers_dark,
            device_pixel_ratio: self.device_pixel_ratio,
        }
    }
}

/// Anchor and focus points in document CSS pixels.
pub(crate) type Selection = ((f32, f32), (f32, f32));

/// A page parsed, styled, and laid out for one CSS-pixel viewport.
///
/// The window keeps this between frames so scrolling only repaints; it is
/// rebuilt when the page or the viewport size changes. Painting and hit
/// testing share it so they agree on geometry.
///
/// While CSS animations run, [`Self::animate`] restyles and lays out the
/// retained document again for a later moment of the document timeline.
pub(crate) struct PageLayout {
    /// The viewport width and height in CSS pixels.
    css_size: (u32, u32),
    /// The color scheme and pixel ratio the page was styled for.
    media: PageMedia,
    tree: LayoutTree,
    computed_styles: css::ComputedStyles,
    selection: std::cell::Cell<Option<Selection>>,
    /// Elements that can take focus from a click, in document order.
    focusable: Vec<NodeID>,
    /// Decoded `<img>` files and inline `<svg>` documents the tree's
    /// replaced boxes paint.
    images: ImageStore,
    /// The default and web fonts the tree was measured with.
    fonts: FontCollection,
    /// The parsed document and stylesheets, kept so animation frames only
    /// redo style and layout.
    document: html::HTMLDocument,
    stylesheets: Vec<css::Stylesheet>,
    /// Compiled CSS shared by animation frames. A new PageLayout prepares
    /// fresh CSS for navigation, viewport, and media changes.
    prepared_styles: Option<css::PreparedStyles>,
    /// The pointer and focus state the tree was styled with; animation frames
    /// reuse it.
    state: css::SelectorState,
    /// CSS animations that were delayed or playing when this layout was
    /// last styled; see [`css::ComputedStyles::running_animations`].
    running_animations: usize,
    /// Per-element animation start times and paused holds, so animations
    /// begin when they first apply and paused ones resume where they stopped.
    animations: css::AnimationRegistry,
    /// Animation events the last styles produced, until
    /// [`Self::take_animation_events`] hands them to the page.
    animation_events: Vec<css::AnimationEvent>,
    /// How long each stage of building this layout took, until the app moves
    /// them to the Performance panel with [`Self::take_timeline`].
    timeline: Vec<TimelineEvent>,
    /// Pixels rasterized for a band taller than the viewport, so scrolling
    /// within it only copies rows; see [`render_cached`].
    band: std::cell::RefCell<Option<RasterBand>>,
}

/// A rasterized stretch of the document, opaque over white, in device pixels.
struct RasterBand {
    /// Device-pixel width the band was drawn at.
    width: u32,
    /// `f32` bits of the device scale it was drawn at.
    scale: u32,
    /// Document y, in device pixels, of the band's first row.
    top: u32,
    /// Band height in device pixels.
    height: u32,
    /// `width * height * 4` bytes of opaque RGBA.
    pixels: Vec<u8>,
}

impl PageLayout {
    /// Lays out `page` for a `width` × `height` CSS-pixel viewport at the
    /// start of its animation timeline.
    ///
    /// Times HTML parsing, each stylesheet's parse, image decoding (when the
    /// page has pictures), style computation, and layout as Performance
    /// events; see [`Self::take_timeline`]. Downloaded images are decoded once
    /// per page and shared by later layouts of it; inline `<svg>` elements are
    /// parsed for each layout, since their node ids come from this parse.
    #[cfg(test)]
    pub(crate) fn new(page: &Page, width: u32, height: u32) -> Self {
        Self::new_at(page, width, height, Duration::ZERO)
    }

    /// Lays out `page` like [`Self::new`], with CSS animations sampled
    /// `elapsed` after the page was first shown.
    #[cfg(test)]
    pub(crate) fn new_at(page: &Page, width: u32, height: u32, elapsed: Duration) -> Self {
        Self::new_with_state_at(page, width, height, css::SelectorState::default(), elapsed)
    }

    /// Lays out `page` like [`Self::new`], styled with the pointer and focus
    /// `state` and with CSS animations sampled `elapsed` after the page was
    /// first shown.
    #[cfg(test)]
    pub(crate) fn new_with_state_at(
        page: &Page,
        width: u32,
        height: u32,
        state: css::SelectorState,
        elapsed: Duration,
    ) -> Self {
        Self::new_with_document_state_at(page, None, width, height, state, elapsed)
    }

    /// Lays out `page` styled with the pointer and focus `state`, with CSS
    /// animations sampled `elapsed` after the page was first shown, from
    /// `live` instead of `page.html` when given.
    ///
    /// `live` is the page session's DOM after scripts changed it (see
    /// [`PageEvents::watch_dom`]). Its node IDs are the session's own, so hit
    /// tests on the result can be sent back to [`PageEvents::click`]. The
    /// page's stylesheets, downloaded images and fonts still come from `page`:
    /// a script that adds a stylesheet or changes an `<img src>` is not
    /// reflected, while inline `<svg>` changes are.
    #[cfg(test)]
    pub(crate) fn new_with_document_state_at(
        page: &Page,
        live: Option<&html::HTMLDocument>,
        width: u32,
        height: u32,
        state: css::SelectorState,
        elapsed: Duration,
    ) -> Self {
        Self::new_with_media(
            page,
            live,
            None,
            (width, height),
            PageMedia::default(),
            state,
            elapsed,
        )
    }

    /// Lays out `page` like [`Self::new_with_document_state_at`] for a
    /// `width` × `height` CSS-pixel viewport, with media queries seeing
    /// `media`'s color scheme and pixel ratio.
    ///
    /// `live_stylesheets`, when given, replaces [`Page::stylesheets`]: the
    /// page session's current author style sheets (see [`DomChanged`]),
    /// which follow sheets scripts add, remove, or re-`media`.
    pub(crate) fn new_with_media(
        page: &Page,
        live: Option<&html::HTMLDocument>,
        live_stylesheets: Option<&[String]>,
        (width, height): (u32, u32),
        media: PageMedia,
        state: css::SelectorState,
        elapsed: Duration,
    ) -> Self {
        let mut timeline = Vec::new();
        let document = match live {
            Some(live) => live.clone(),
            None => {
                let (document, event) =
                    TimelineEvent::measure(EventCategory::Parse, "Parse HTML", || {
                        html::parse_raw_html(&page.html)
                    });
                timeline.push(event);
                document
            }
        };
        let focusable = document
            .get_nodes()
            .iter()
            .enumerate()
            .filter_map(|(index, node)| {
                let NodeKind::Element(element) = node.get_kind() else {
                    return None;
                };
                let name = element.get_name();
                let has_tabindex = element.get_attributes().iter().any(|attribute| {
                    attribute.get_name().eq_ignore_ascii_case("tabindex")
                        && attribute
                            .get_value()
                            .parse::<i32>()
                            .is_ok_and(|value| value >= 0)
                });
                let naturally_focusable =
                    matches!(name.as_str(), "button" | "input" | "select" | "textarea")
                        || matches!(name.as_str(), "a" | "area")
                            && element
                                .get_attributes()
                                .iter()
                                .any(|attribute| attribute.get_name().eq_ignore_ascii_case("href"));
                (has_tabindex || naturally_focusable).then(|| NodeID::new(index))
            })
            .collect();
        // Style sheets are independent of each other, so they are parsed on
        // the worker threads; the events keep the sheets' order.
        let sources: Vec<(usize, &String)> = live_stylesheets
            .unwrap_or(&page.stylesheets)
            .iter()
            .enumerate()
            .collect();
        let parsed = common::parallel::map(&sources, |(index, source)| {
            let label = format!("Parse stylesheet {}", index + 1);
            TimelineEvent::measure(EventCategory::Parse, label, || {
                css::parse_stylesheet(source)
            })
        });
        let mut stylesheets = Vec::with_capacity(parsed.len());
        for (sheet, event) in parsed {
            timeline.push(event);
            stylesheets.push(sheet);
        }
        let (mut images, event) =
            TimelineEvent::measure(EventCategory::Parse, "Decode images", || {
                (*decoded_images(page)).clone()
            });
        // Pages without pictures leave the stage out of the panel.
        if !images.is_empty() {
            timeline.push(event);
        }
        let fonts = page_fonts(page);
        let mut prepared_styles = None;
        let mut animations = css::AnimationRegistry::new();
        let (tree, running_animations, computed_styles, events) = style_and_layout(
            &document,
            (&stylesheets, &mut prepared_styles),
            (&fonts, &mut images),
            media.style_context((width, height)),
            state,
            (&animations, elapsed),
            "Recalculate style",
        );
        let animation_events = animations.update(&computed_styles, elapsed);
        timeline.extend(events);
        Self {
            css_size: (width, height),
            media,
            tree,
            computed_styles,
            focusable,
            images,
            fonts,
            document,
            stylesheets,
            prepared_styles,
            state,
            selection: std::cell::Cell::new(None),
            running_animations,
            animations,
            animation_events,
            timeline,
            band: std::cell::RefCell::new(None),
        }
    }

    /// Whether CSS animations can still change this layout, so the window
    /// should keep calling [`Self::animate`].
    pub(crate) fn is_animating(&self) -> bool {
        self.running_animations > 0
    }

    /// Restyles and lays out the page with CSS animations sampled `elapsed`
    /// after the page was first shown. The viewport size is unchanged.
    pub(crate) fn animate(&mut self, elapsed: Duration) {
        let (tree, running_animations, computed_styles, events) = style_and_layout(
            &self.document,
            (&self.stylesheets, &mut self.prepared_styles),
            (&self.fonts, &mut self.images),
            self.media.style_context(self.css_size),
            self.state,
            (&self.animations, elapsed),
            "Animation frame: recalculate style",
        );
        self.animation_events
            .extend(self.animations.update(&computed_styles, elapsed));
        self.tree = tree;
        self.computed_styles = computed_styles;
        *self.band.get_mut() = None;
        self.running_animations = running_animations;
        self.timeline.extend(events);
    }

    /// Removes and returns the CSS animation events styling produced since
    /// the last call, in the order they occurred.
    pub(crate) fn take_animation_events(&mut self) -> Vec<css::AnimationEvent> {
        std::mem::take(&mut self.animation_events)
    }

    /// Removes and returns the timings recorded while building this layout.
    /// Later calls return an empty list.
    pub(crate) fn take_timeline(&mut self) -> Vec<TimelineEvent> {
        std::mem::take(&mut self.timeline)
    }

    /// Lays out `page` for a `width` × `height` device-pixel page area at
    /// `scale_factor` device pixels per CSS pixel.
    #[cfg(test)]
    pub(crate) fn for_device(page: &Page, width: u32, height: u32, scale_factor: f64) -> Self {
        let (css_width, css_height) = css_viewport(width, height, scale_factor);
        Self::new(page, css_width, css_height)
    }

    /// The color scheme and pixel ratio this layout was styled for.
    pub(crate) fn media(&self) -> PageMedia {
        self.media
    }

    /// The viewport width and height, in CSS pixels, this layout is for.
    pub(crate) fn css_size(&self) -> (u32, u32) {
        self.css_size
    }

    /// Text actually present in layout, including offscreen fragments, with CSS bounds.
    /// Block contexts stay separate. Soft-wrapped lines supply a word-space boundary.
    pub(crate) fn find_text(&self) -> Vec<crate::find_in_page::TextRun> {
        self.find_fragments()
            .into_iter()
            .map(|(t, boundary, new_line)| crate::find_in_page::TextRun {
                text: t.text.clone(),
                rect: t.rect,
                boundary,
                new_line,
            })
            .collect()
    }

    /// References stay tied to this layout; frame-local identity links search ranges
    /// to Paint's borrowed fragments without guessing from text or coordinates.
    fn find_fragments(&self) -> Vec<(&layout::TextFragment, bool, bool)> {
        fn collect<'a>(
            b: &'a layout::LayoutBox,
            out: &mut Vec<(&'a layout::TextFragment, bool, bool)>,
        ) {
            let mut boundary = true;
            for (line_index, line) in b.lines.iter().enumerate() {
                let mut first = true;
                for fragment in &line.fragments {
                    match fragment {
                        layout::LineFragment::Text(t) if !t.text.is_empty() => {
                            out.push((t, boundary, first && line_index > 0));
                            boundary = false;
                            first = false;
                        }
                        layout::LineFragment::Atomic(child) => {
                            collect(child, out);
                            boundary = true;
                        }
                        _ => {}
                    }
                }
            }
            for child in &b.children {
                collect(child, out);
            }
        }
        let mut out = Vec::new();
        collect(&self.tree.root, &mut out);
        out
    }

    fn text_backgrounds(
        &self,
        find: Option<&crate::find_in_page::FindInPage>,
        dark: bool,
    ) -> std::collections::HashMap<*const layout::TextFragment, Vec<paint::PaintBox>> {
        let mut result: std::collections::HashMap<_, Vec<_>> = std::collections::HashMap::new();
        for (fragment, range) in self.selection_ranges() {
            if let Some(rect) = text_range_rect(fragment, range, &self.fonts) {
                result
                    .entry(fragment as *const layout::TextFragment)
                    .or_default()
                    .push(paint::PaintBox {
                        rect,
                        background: Some(paint::Color {
                            r: 120,
                            g: 175,
                            b: 255,
                            a: 180,
                        }),
                    });
            }
        }
        let Some(find) = find else {
            return result;
        };
        let fragments = self.find_fragments();
        for (range, color) in find.highlight_ranges(dark) {
            let Some((fragment, _, _)) = fragments.get(range.run) else {
                continue;
            };
            if let Some(rect) = text_range_rect(fragment, range.bytes, &self.fonts) {
                result
                    .entry(*fragment as *const layout::TextFragment)
                    .or_default()
                    .push(paint::PaintBox {
                        rect,
                        background: Some(color),
                    });
            }
        }
        result
    }

    /// How far the viewport can scroll down, in CSS pixels; zero when the
    /// whole document fits.
    pub(crate) fn max_scroll(&self) -> f32 {
        (self.tree.scroll_height() - self.css_size.1 as f32).max(0.0)
    }

    /// Returns the node under a viewport point in CSS pixels while the page
    /// is scrolled down by `scroll_y`, or `None` when the point hits no
    /// element box.
    ///
    /// Node IDs match the document a [`PageEvents`] session loads from the
    /// same page, because both parse `page.html` the same way.
    pub(crate) fn hit_test(&self, x: f32, y: f32, scroll_y: f32) -> Option<NodeID> {
        self.tree.hit_test(x, y + scroll_y)
    }

    pub(crate) fn element_details(
        &self,
        node: NodeID,
    ) -> Option<devtools::elements::details::ElementDetails> {
        devtools::elements::details::ElementDetails::from_document(
            &self.document,
            node,
            Some(&self.computed_styles),
        )
    }

    pub(crate) fn element_box_model(&self, node: NodeID) -> Option<ElementBoxModel> {
        fn find(box_: &layout::LayoutBox, node: NodeID) -> Option<ElementBoxModel> {
            if box_.node == Some(node) {
                return Some((
                    [box_.rect.width, box_.rect.height],
                    [
                        box_.margin.top,
                        box_.margin.right,
                        box_.margin.bottom,
                        box_.margin.left,
                    ],
                    [
                        box_.padding.top,
                        box_.padding.right,
                        box_.padding.bottom,
                        box_.padding.left,
                    ],
                    [
                        box_.style.border_width.top,
                        box_.style.border_width.right,
                        box_.style.border_width.bottom,
                        box_.style.border_width.left,
                    ],
                ));
            }
            for line in &box_.lines {
                for fragment in &line.fragments {
                    match fragment {
                        layout::LineFragment::InlineBox(inline) if inline.node == node => {
                            return Some((
                                [inline.rect.width, inline.rect.height],
                                [0.0; 4],
                                [0.0; 4],
                                [0.0; 4],
                            ));
                        }
                        layout::LineFragment::Atomic(child) => {
                            if let Some(result) = find(child, node) {
                                return Some(result);
                            }
                        }
                        _ => {}
                    }
                }
            }
            box_.children.iter().find_map(|child| find(child, node))
        }
        find(&self.tree.root, node)
    }

    pub(crate) fn node_rect(&self, node: NodeID) -> Option<layout::Rect> {
        fn find(box_: &layout::LayoutBox, node: NodeID) -> Option<layout::Rect> {
            if box_.node == Some(node) {
                return Some(box_.rect);
            }
            for line in &box_.lines {
                for fragment in &line.fragments {
                    match fragment {
                        layout::LineFragment::InlineBox(inline) if inline.node == node => {
                            return Some(inline.rect);
                        }
                        layout::LineFragment::Atomic(child) => {
                            if let Some(rect) = find(child, node) {
                                return Some(rect);
                            }
                        }
                        _ => {}
                    }
                }
            }
            box_.children.iter().find_map(|child| find(child, node))
        }
        find(&self.tree.root, node)
    }

    /// Returns the CSS cursor at a document point.
    pub(crate) fn cursor_at(&self, x: f32, y: f32) -> &str {
        self.tree.cursor_at(x, y)
    }

    /// Sets a drag range in document CSS pixels; reflow currently keeps geometric endpoints.
    pub(crate) fn set_selection(&self, range: Option<Selection>) {
        self.selection.set(range);
    }

    /// Text ranges selected by the current drag. Hidden and user-select:none runs
    /// are excluded. user-select:all expands to runs of the hit element.
    fn selection_ranges(&self) -> Vec<(&layout::TextFragment, std::ops::Range<usize>)> {
        let Some((anchor, focus)) = self.selection.get() else {
            return Vec::new();
        };
        let fragments: Vec<_> = self
            .find_fragments()
            .into_iter()
            .map(|(t, _, _)| t)
            .filter(|t| !t.hidden && t.user_select != "none")
            .collect();
        let endpoint = |(x, y): (f32, f32)| {
            if let Some(last) = fragments.last()
                && y >= last.rect.bottom()
            {
                return Some((fragments.len() - 1, last.text.len()));
            }
            fragments
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let distance = |t: &layout::TextFragment| {
                        let dy = (t.rect.y - y).max(0.0).max(y - t.rect.bottom());
                        let dx = (t.rect.x - x).max(0.0).max(x - t.rect.right());
                        dy * 10000.0 + dx
                    };
                    distance(a).total_cmp(&distance(b))
                })
                .map(|(index, t)| {
                    if y >= t.rect.bottom() {
                        return (index, t.text.len());
                    }
                    if y < t.rect.y {
                        return (index, 0);
                    }
                    let mut byte = t.text.len();
                    for (offset, grapheme) in t.text.grapheme_indices(true) {
                        let width =
                            self.fonts
                                .font_text_width(t.font, &t.text[..offset], t.font_size);
                        if x < t.rect.x
                            + width
                            + self.fonts.font_text_width(t.font, grapheme, t.font_size) / 2.0
                        {
                            byte = offset;
                            break;
                        }
                    }
                    (index, byte)
                })
        };
        let (Some(mut a), Some(mut b)) = (endpoint(anchor), endpoint(focus)) else {
            return Vec::new();
        };
        // A click in a none region must not select adjacent selectable text.
        if !fragments
            .iter()
            .any(|t| t.rect.contains(anchor.0, anchor.1))
        {
            return Vec::new();
        }
        if a > b {
            std::mem::swap(&mut a, &mut b);
        }
        let group = |t: &layout::TextFragment| {
            let mut node = t.element;
            let mut root = node;
            while let Some(id) = node {
                let mode = self
                    .tree
                    .paint_order()
                    .into_iter()
                    .find_map(|item| match item {
                        layout::PaintItem::BoxDecorations(b) if b.node == Some(id) => {
                            Some(b.style.user_select.as_str())
                        }
                        layout::PaintItem::InlineBox(b) if b.node == id => {
                            Some(b.style.user_select.as_str())
                        }
                        _ => None,
                    });
                if mode != Some("all") {
                    break;
                }
                root = Some(id);
                node = self.document.get_node(id).and_then(|n| n.get_parent());
            }
            root
        };
        let all_elements: Vec<_> = [a.0, b.0]
            .into_iter()
            .filter_map(|index| {
                let t = fragments[index];
                (t.user_select == "all").then(|| group(t))
            })
            .collect();
        fragments
            .into_iter()
            .enumerate()
            .filter_map(|(index, t)| {
                let all = t.user_select == "all" && all_elements.contains(&group(t));
                if !all && (index < a.0 || index > b.0) {
                    return None;
                }
                let start = if all || index != a.0 { 0 } else { a.1 };
                let end = if all || index != b.0 {
                    t.text.len()
                } else {
                    b.1
                };
                (end > start).then_some((t, start..end))
            })
            .collect()
    }

    /// Copies selected ranges in layout order, joining inline fragments on the same line.
    pub(crate) fn selected_text(&self) -> String {
        let mut result = String::new();
        let mut previous_y = None;
        for (t, range) in self.selection_ranges() {
            if previous_y.is_some_and(|y: f32| (y - t.rect.y).abs() > 1.0) && !result.is_empty() {
                result.push('\n');
            }
            result.push_str(&t.text[range]);
            previous_y = Some(t.rect.y);
        }
        result
    }

    /// Endpoints for Select All, excluding hidden and unselectable text.
    pub(crate) fn select_all_range(&self) -> Option<Selection> {
        let runs: Vec<_> = self
            .find_fragments()
            .into_iter()
            .map(|(t, _, _)| t)
            .filter(|t| !t.hidden && t.user_select != "none")
            .collect();
        let first = runs.first()?;
        let last = runs.last()?;
        Some((
            (first.rect.x, first.rect.y + first.rect.height / 2.0),
            (last.rect.right(), last.rect.y + last.rect.height / 2.0),
        ))
    }

    pub(crate) fn is_focusable(&self, node: NodeID) -> bool {
        self.focusable.contains(&node)
    }

    /// The caret rectangle and selection rectangles of a focused text
    /// control, in document CSS pixels, plus the control's border box for
    /// clipping. `None` when the control is not laid out.
    ///
    /// Offsets in `state` index its value; the laid-out text is the value
    /// (or one bullet per character for passwords) minus line breaks, which
    /// end lines in a `<textarea>`.
    pub(crate) fn text_control_overlay(
        &self,
        state: &browser::TextControlState,
    ) -> Option<TextControlOverlay> {
        let bounds = self.node_rect(state.node)?;
        let style = self.element_box_model(state.node)?;
        let (_, _, padding, border) = style;
        let content_x = bounds.x + border[3] + padding[3];
        let content_y = bounds.y + border[0] + padding[0];
        let content_height =
            (bounds.height - border[0] - border[2] - padding[0] - padding[2]).max(1.0);
        // The laid-out runs of this control's own text, in order.
        let fragments: Vec<&layout::TextFragment> = if state.value.is_empty() {
            Vec::new()
        } else {
            self.find_fragments()
                .into_iter()
                .map(|(fragment, _, _)| fragment)
                .filter(|fragment| {
                    fragment.node == state.node && fragment.element == Some(state.node)
                })
                .collect()
        };
        // Display text and where each fragment starts in it.
        let display = |offset: usize| -> usize {
            if state.password {
                state.value[..offset.min(state.value.len())].chars().count() * '\u{2022}'.len_utf8()
            } else {
                offset
            }
        };
        let shown: String = if state.password {
            "\u{2022}".repeat(state.value.chars().count())
        } else {
            state.value.clone()
        };
        let mut runs = Vec::new();
        let mut cursor = 0;
        for fragment in fragments {
            let Some(found) = shown
                .get(cursor..)
                .and_then(|rest| rest.find(&fragment.text))
            else {
                continue;
            };
            let start = cursor + found;
            cursor = start + fragment.text.len();
            runs.push((start, fragment));
        }
        let point = |offset: usize| -> (f32, f32, f32) {
            let offset = display(offset);
            let mut best = None;
            for (start, fragment) in &runs {
                let end = start + fragment.text.len();
                if offset >= *start && offset <= end {
                    let prefix = &fragment.text[..(offset - start).min(fragment.text.len())];
                    let x = fragment.rect.x
                        + self
                            .fonts
                            .font_text_width(fragment.font, prefix, fragment.font_size);
                    best = Some((x, fragment.rect.y, fragment.rect.height));
                    if offset < end {
                        break;
                    }
                }
            }
            if let Some(best) = best {
                // A caret just after a line break starts the next line.
                let newline_before = offset > 0 && shown.as_bytes().get(offset - 1) == Some(&b'\n');
                if !newline_before {
                    return best;
                }
            }
            // Before any text, or on an empty line of a textarea.
            let line_height = runs
                .first()
                .map_or(content_height.min(20.0), |(_, fragment)| {
                    fragment.rect.height
                });
            if let Some((start, fragment)) = runs.iter().rev().find(|(start, _)| *start < offset) {
                let lines = shown[*start..offset].matches('\n').count() as f32;
                return (
                    content_x,
                    fragment.rect.y + lines * line_height,
                    line_height,
                );
            }
            if !state.multiline {
                let y = content_y + (content_height - line_height).max(0.0) / 2.0;
                let x = runs
                    .first()
                    .map_or(content_x, |(_, fragment)| fragment.rect.x);
                return (x, y, line_height);
            }
            let lines = shown[..offset].matches('\n').count() as f32;
            (content_x, content_y + lines * line_height, line_height)
        };
        let (x, y, height) = point(state.caret());
        let caret = layout::Rect {
            x,
            y,
            width: 1.0,
            height,
        };
        let mut selection = Vec::new();
        if !state.selection.is_empty() {
            let (start_x, start_y, start_height) = point(state.selection.start);
            let (end_x, end_y, _) = point(state.selection.end);
            if (start_y - end_y).abs() < 1.0 {
                selection.push(layout::Rect {
                    x: start_x,
                    y: start_y,
                    width: (end_x - start_x).max(1.0),
                    height: start_height,
                });
            } else {
                // Multi-line: highlight to the right edge, then from the left.
                let right = bounds.x + bounds.width - border[1] - padding[1];
                selection.push(layout::Rect {
                    x: start_x,
                    y: start_y,
                    width: (right - start_x).max(1.0),
                    height: start_height,
                });
                if end_y - start_y > start_height + 0.5 {
                    selection.push(layout::Rect {
                        x: content_x,
                        y: start_y + start_height,
                        width: right - content_x,
                        height: end_y - start_y - start_height,
                    });
                }
                selection.push(layout::Rect {
                    x: content_x,
                    y: end_y,
                    width: (end_x - content_x).max(1.0),
                    height: start_height,
                });
            }
        }
        Some(TextControlOverlay {
            caret,
            selection,
            clip: bounds,
        })
    }
}

impl PageLayout {
    /// Measures `text` in the font of single-line control `node`'s laid-out
    /// text and returns `(text width, content box width)` in CSS pixels.
    /// `None` when the control shows no text run to take the font from.
    pub(crate) fn control_text_extent(&self, node: NodeID, text: &str) -> Option<(f32, f32)> {
        let fragment = self
            .find_fragments()
            .into_iter()
            .map(|(fragment, _, _)| fragment)
            .find(|fragment| fragment.node == node && fragment.element == Some(node))?;
        let (_, _, padding, border) = self.element_box_model(node)?;
        let rect = self.node_rect(node)?;
        let content = rect.width - border[1] - border[3] - padding[1] - padding[3];
        Some((
            self.fonts
                .font_text_width(fragment.font, text, fragment.font_size),
            content,
        ))
    }
}

/// Returns the byte offset of the first character a single-line text
/// control should show so its caret stays visible, given the offset it
/// showed before (`scroll`). `measure` returns `(text width, content
/// width)` for a piece of the displayed text, as
/// [`PageLayout::control_text_extent`] does.
pub(crate) fn control_scroll_offset(
    state: &browser::TextControlState,
    scroll: usize,
    measure: impl Fn(&str) -> Option<(f32, f32)>,
) -> usize {
    if state.multiline || state.value.is_empty() {
        return 0;
    }
    let caret = state.caret();
    let mut scroll = scroll.min(caret);
    while !state.value.is_char_boundary(scroll) {
        scroll -= 1;
    }
    let shown = |range: std::ops::Range<usize>| {
        if state.password {
            "\u{2022}".repeat(state.value[range].chars().count())
        } else {
            state.value[range].to_owned()
        }
    };
    // Scroll left when the whole value fits from an earlier offset.
    while scroll > 0 {
        let previous = state.value[..scroll]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
        match measure(&shown(previous..state.value.len())) {
            Some((width, content)) if width <= content - 2.0 => scroll = previous,
            _ => break,
        }
    }
    // Scroll right until the caret fits.
    while let Some((width, content)) = measure(&shown(scroll..caret)) {
        if width <= content - 2.0 || scroll >= caret {
            break;
        }
        scroll += state.value[scroll..]
            .chars()
            .next()
            .map_or(1, char::len_utf8);
    }
    scroll
}

/// `state` as seen when its control shows its value from byte `scroll`.
pub(crate) fn scrolled_control_state(
    state: &browser::TextControlState,
    scroll: usize,
) -> browser::TextControlState {
    let scroll = scroll.min(state.selection.start);
    browser::TextControlState {
        value: state.value[scroll..].to_owned(),
        selection: state.selection.start - scroll..state.selection.end - scroll,
        ..state.clone()
    }
}

/// Where to paint a focused text control's caret and selection, in
/// document CSS pixels; see [`PageLayout::text_control_overlay`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TextControlOverlay {
    /// The caret: one CSS pixel wide and as tall as the text line.
    pub(crate) caret: layout::Rect,
    /// Highlight rectangles for the selected text.
    pub(crate) selection: Vec<layout::Rect>,
    /// The control's border box; nothing is painted outside it.
    pub(crate) clip: layout::Rect,
}

/// Paints the focused text control's selection highlight and caret over a
/// rendered page `pixmap`, which shows the document scrolled by `scroll_y`
/// CSS pixels at `scale` device pixels per CSS pixel.
pub(crate) fn draw_text_control_overlay(
    pixmap: &mut Pixmap,
    layout: &PageLayout,
    state: &browser::TextControlState,
    scale: f64,
    scroll_y: f32,
) {
    let Some(overlay) = layout.text_control_overlay(state) else {
        return;
    };
    let scale = scale as f32;
    let clip = overlay.clip;
    let mut fill = |rect: layout::Rect, color: tiny_skia::Color| {
        let left = rect.x.max(clip.x);
        let right = (rect.x + rect.width).min(clip.x + clip.width);
        let top = rect.y.max(clip.y);
        let bottom = (rect.y + rect.height).min(clip.y + clip.height);
        if right <= left || bottom <= top {
            return;
        }
        let Some(device) = tiny_skia::Rect::from_ltrb(
            (left * scale).floor(),
            ((top - scroll_y) * scale).floor(),
            (right * scale).ceil().max((left * scale).floor() + 1.0),
            ((bottom - scroll_y) * scale).ceil(),
        ) else {
            return;
        };
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(color);
        pixmap.fill_rect(device, &paint, tiny_skia::Transform::identity(), None);
    };
    for rect in overlay.selection {
        fill(rect, tiny_skia::Color::from_rgba8(120, 175, 255, 110));
    }
    if state.selection.is_empty() {
        fill(overlay.caret, tiny_skia::Color::from_rgba8(0, 0, 0, 255));
    }
}

/// Styles `document` with the pointer and focus `state`, CSS animations
/// sampled at `elapsed`, and media queries evaluated against `context`, and
/// lays it out for `context`'s CSS-pixel viewport, measuring text with
/// `fonts` and sizing replaced elements with `images`.
///
/// Returns the layout, the number of running animations, and Performance
/// events for the style (named `style_label`) and layout stages.
fn style_and_layout(
    document: &html::HTMLDocument,
    (stylesheets, prepared): (&[css::Stylesheet], &mut Option<css::PreparedStyles>),
    (fonts, images): (&FontCollection, &mut ImageStore),
    context: css::StyleContext,
    state: css::SelectorState,
    (animations, elapsed): (&css::AnimationRegistry, Duration),
    style_label: &str,
) -> (LayoutTree, usize, css::ComputedStyles, [TimelineEvent; 2]) {
    let (width, height) = (context.viewport_width, context.viewport_height);
    let (styles, style_event) = TimelineEvent::measure(EventCategory::Style, style_label, || {
        let prepared =
            prepared.get_or_insert_with(|| css::PreparedStyles::new(stylesheets, context));
        let styles = prepared.style_with_animations(document, state, elapsed, animations);
        // Inline SVG is drawn with the colors this styling gave it.
        images.insert_inline_svgs(document, &styles);
        styles
    });
    let (mut tree, layout_event) = TimelineEvent::measure(
        EventCategory::Layout,
        format!("Layout {width}×{height}"),
        || layout_document_with_images(document, &styles, Size { width, height }, fonts, &*images),
    );
    // `@container` rules need laid-out container sizes: restyle with them and
    // lay out once more (one pass; see `css::container`).
    let mut styles = styles;
    if let Some(prepared) = prepared.as_ref().filter(|p| p.has_container_queries()) {
        let sizes = layout::container_sizes(&styles, &tree);
        if !sizes.is_empty() {
            styles = prepared
                .style_with_animations_and_containers(document, state, elapsed, animations, &sizes);
            images.insert_inline_svgs(document, &styles);
            tree = layout_document_with_images(
                document,
                &styles,
                Size { width, height },
                fonts,
                &*images,
            );
        }
    }
    (
        tree,
        styles.running_animations,
        styles,
        [style_event, layout_event],
    )
}

/// Advance-cell bounds measured with the exact font used by layout and rendering.
/// These are text selection cells, not glyph ink outlines. No character-count estimate.
fn text_range_rect(
    fragment: &layout::TextFragment,
    range: std::ops::Range<usize>,
    metrics: &dyn FontMetrics,
) -> Option<layout::Rect> {
    let prefix = fragment.text.get(..range.start)?;
    let matched = fragment.text.get(range)?;
    let x = fragment.rect.x + metrics.font_text_width(fragment.font, prefix, fragment.font_size);
    let width = metrics.font_text_width(fragment.font, matched, fragment.font_size);
    (width > 0.0).then_some(layout::Rect {
        x,
        y: fragment.rect.y,
        width,
        height: fragment.rect.height,
    })
}

/// Evaluates the page's script for its side effects, including `alert`.
///
/// The window runs scripts through [`PageEvents`] instead, so listeners
/// outlive the script; tests use this to render a page after its script ran.
#[cfg(test)]
fn evaluate_page_script(page: &Page, alert_sink: Arc<dyn AlertSink>, runtime: BrowserRuntime) {
    log::debug!("evaluating page script for {}", page.url);
    let controller = runtime.request_controller(None);
    runtime
        .open_page(
            page,
            Arc::new(NoopConsole),
            alert_sink,
            controller,
            runtime.security_context_for_url(&page.url),
        )
        .expect("the page script should execute");
}

/// Receives the page session's DOM and style sheets each time a script task
/// changes either.
///
/// Called on the session thread with a copy of the live tree and, for pages
/// whose style sheets follow the live document, the author style sheet
/// sources to lay it out with (see [`browser::PageSession::rendering_stylesheets`];
/// `None` keeps [`Page::stylesheets`]). Called after the page's scripts
/// first run and after each task that changed something. See
/// [`PageEvents::watch_dom`].
pub(crate) type DomChanged = Arc<dyn Fn(html::HTMLDocument, Option<Arc<[String]>>) + Send + Sync>;

/// The page's focused element and, when it is a text control, its value and
/// selection, as the page session last reported them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PageFocus {
    /// The focused element (`document.activeElement`), if any.
    pub(crate) node: Option<NodeID>,
    /// Editing state of the focused text control, for its caret.
    pub(crate) text: Option<browser::TextControlState>,
}

/// Receives the page's [`PageFocus`] on the session thread each time focus,
/// a text control value, or its selection changes. See
/// [`PageEvents::watch_focus`].
pub(crate) type FocusChanged = Arc<dyn Fn(PageFocus) + Send + Sync>;

enum PageCommand {
    Unload,
    Load {
        page: Box<Page>,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        runtime: BrowserRuntime,
        device_pixel_ratio: f64,
        viewport: Option<ViewportSize>,
        navigate: LocationNavigate,
        performance: Option<Arc<Mutex<PerformanceLog>>>,
        fetch_observer: Option<webapis::FetchObserver>,
    },
    Resize(ViewportSize),
    ScrollY(f64),
    DevicePixelRatio(f64),
    Click(Option<NodeID>, browser::KeyModifiers),
    /// A pointer press on the page moves focus to the hit element.
    PointerDown(Option<NodeID>),
    /// A key press with its default action; answers with the outcome.
    Key {
        input: browser::KeyInput,
        response: mpsc::Sender<browser::KeyOutcome>,
    },
    /// Pastes text into the focused text control.
    InsertText(String),
    /// Cuts the focused text control's selection; answers with the text.
    Cut(mpsc::Sender<Option<String>>),
    WatchFocus(FocusChanged),
    /// Focuses `node` (when given) and types `text` for an automation client.
    TypeText {
        node: Option<NodeID>,
        text: String,
        reply: mpsc::Sender<Result<(), String>>,
    },
    /// Presses one key for an automation client.
    PressKey {
        input: browser::KeyInput,
        reply: mpsc::Sender<Result<browser::KeyOutcome, String>>,
    },
    EvaluateConsole {
        source: String,
        response: mpsc::Sender<Result<String, String>>,
    },
    Keyup {
        key: String,
        code: String,
        location: u32,
        ctrl_key: bool,
        shift_key: bool,
        alt_key: bool,
        meta_key: bool,
        repeat: bool,
        response: mpsc::Sender<bool>,
    },
    WatchDom(DomChanged),
    Snapshot(mpsc::Sender<String>),
    /// Applies `actions` in order to the loaded page's storage, then answers
    /// with a snapshot of every storage area (`None` when no page is loaded).
    /// When `origin` is set and differs from the loaded page's origin (the
    /// tab navigated after the panel was drawn), no action is applied.
    Storage {
        origin: Option<String>,
        actions: Vec<(browser::StorageKind, browser::StorageAction)>,
        response: mpsc::Sender<Option<Vec<browser::StorageSnapshot>>>,
    },
    /// Answers once every earlier command has been handled.
    Flush(mpsc::Sender<()>),
    /// Runs a script for an automation client and answers with its
    /// completion value or error message. DOM changes are relayed for layout.
    Evaluate {
        source: String,
        reply: mpsc::Sender<Result<String, String>>,
    },
    /// Answers with a copy of the live DOM, or `None` without a session.
    Document(mpsc::Sender<Option<html::HTMLDocument>>),
    /// Clicks `node` for an automation client and answers whether listeners
    /// left the default action allowed. DOM changes are relayed for layout.
    ClickNode {
        node: NodeID,
        reply: mpsc::Sender<bool>,
    },
    /// CSS animation events from a frame to fire at their elements.
    AnimationEvents(Vec<css::AnimationEvent>),
}

/// How long the UI thread waits for the page session to answer a Storage
/// panel request before giving up.
const STORAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// Owns the page's JavaScript session on a thread that is not the UI thread.
///
/// `alert` waits until the UI thread shows the dialog. Running the script or
/// a click listener on the UI thread would deadlock that wait. Commands are
/// applied in order, so a click is delivered only after the load that
/// registered its listener has finished.
pub(crate) struct PageEvents {
    commands: mpsc::Sender<PageCommand>,
    /// The first startup script error in the most recently loaded page, if
    /// any. Written by the session thread, read by the Compatibility audit.
    script_error: Arc<Mutex<Option<String>>>,
    /// The page's focus as of the last command the session finished.
    focus: Arc<Mutex<PageFocus>>,
}

impl PageEvents {
    /// Dispatches `window.unload`, then drops the old document session after
    /// navigation or tab teardown; switching tabs never unloads it.
    pub(crate) fn unload(&self) {
        if self.commands.send(PageCommand::Unload).is_err() {
            log::debug!("page session already stopped");
        }
    }

    /// Starts the session thread. It exits when the last sender is dropped.
    pub(crate) fn new() -> Self {
        let (commands, incoming) = mpsc::channel();
        let script_error = Arc::new(Mutex::new(None));
        let errors = Arc::clone(&script_error);
        let focus = Arc::new(Mutex::new(PageFocus::default()));
        let focus_slot = Arc::clone(&focus);
        thread::spawn(move || run_page_events(incoming, &errors, &focus_slot));
        Self {
            commands,
            script_error,
            focus,
        }
    }

    /// Returns a function that waits, up to `timeout`, until the session has
    /// handled every command sent before this call (such as a page load and
    /// its scripts), then returns the first startup error for the current page,
    /// or `None` if none has been observed.
    ///
    /// Call the function off the UI thread: a script waiting on `alert`
    /// holds up the session until the UI thread shows the dialog.
    pub(crate) fn settled_script_error(
        &self,
        timeout: std::time::Duration,
    ) -> impl FnOnce() -> Option<String> + Send + 'static {
        let (sender, receiver) = mpsc::channel();
        let queued = self.commands.send(PageCommand::Flush(sender)).is_ok();
        let slot = Arc::clone(&self.script_error);
        move || {
            if queued && receiver.recv_timeout(timeout).is_err() {
                log::debug!("page session still busy; reading its script error early");
            }
            slot.lock().map_or(None, |error| error.clone())
        }
    }

    /// Replaces the live document with `page` and runs its script.
    #[allow(dead_code)]
    pub(crate) fn load(
        &self,
        page: &Page,
        alert_sink: Arc<dyn AlertSink>,
        runtime: BrowserRuntime,
        device_pixel_ratio: f64,
    ) {
        self.load_with_viewport(
            page,
            Arc::new(NoopConsole),
            alert_sink,
            runtime,
            device_pixel_ratio,
            None,
            Arc::new(|_, _| {}),
            None,
        );
    }

    /// Replaces the live document and exposes `device_pixel_ratio` and
    /// `viewport` (CSS pixels) to page scripts. `Location` navigation
    /// requests from the page are passed to `navigate` on the session thread.
    /// When `performance` is given, script evaluation and click listeners
    /// for this page are recorded there as [`EventCategory::Script`] events.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_with_viewport(
        &self,
        page: &Page,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        runtime: BrowserRuntime,
        device_pixel_ratio: f64,
        viewport: Option<ViewportSize>,
        navigate: LocationNavigate,
        performance: Option<Arc<Mutex<PerformanceLog>>>,
    ) {
        self.load_with_viewport_and_fetch_observer(
            page,
            console,
            alert_sink,
            runtime,
            device_pixel_ratio,
            viewport,
            navigate,
            performance,
            None,
        );
    }

    /// Loads a page and forwards completed Fetch API requests to DevTools.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_with_viewport_and_fetch_observer(
        &self,
        page: &Page,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        runtime: BrowserRuntime,
        device_pixel_ratio: f64,
        viewport: Option<ViewportSize>,
        navigate: LocationNavigate,
        performance: Option<Arc<Mutex<PerformanceLog>>>,
        fetch_observer: Option<webapis::FetchObserver>,
    ) {
        if self
            .commands
            .send(PageCommand::Load {
                page: Box::new(page.clone()),
                console,
                alert_sink,
                runtime,
                device_pixel_ratio,
                viewport,
                navigate,
                performance,
                fetch_observer,
            })
            .is_err()
        {
            log::warn!("page session is not running; dropped load of {}", page.url);
        }
    }

    /// Updates the current page's output device scale after a display change.
    pub(crate) fn set_device_pixel_ratio(&self, device_pixel_ratio: f64) {
        if self
            .commands
            .send(PageCommand::DevicePixelRatio(device_pixel_ratio))
            .is_err()
        {
            log::warn!("page session is not running; dropped device scale update");
        }
    }

    /// Dispatches a `click` at `target`, or at the document when the click
    /// hit no element. `target` comes from [`PageLayout::hit_test`].
    ///
    /// A click sent before the first load finishes is applied after that
    /// load, because the session thread handles one command at a time.
    #[cfg(test)]
    pub(crate) fn click(&self, target: Option<NodeID>) {
        self.click_with_modifiers(target, browser::KeyModifiers::default());
    }

    /// Dispatches a `click` at `target` (or the document) with keyboard `modifiers`
    /// held, which choose whether a followed link opens in a new tab.
    pub(crate) fn click_with_modifiers(
        &self,
        target: Option<NodeID>,
        modifiers: browser::KeyModifiers,
    ) {
        if self
            .commands
            .send(PageCommand::Click(target, modifiers))
            .is_err()
        {
            log::warn!("page session is not running; dropped click");
        }
    }

    /// Fires CSS animation `events` (`animationstart`, `animationiteration`,
    /// `animationend`, `animationcancel`) at their elements on the page
    /// session. Does not wait for listeners to run.
    pub(crate) fn animation_events(&self, events: Vec<css::AnimationEvent>) {
        if events.is_empty() {
            return;
        }
        if self
            .commands
            .send(PageCommand::AnimationEvents(events))
            .is_err()
        {
            log::warn!("page session is not running; dropped animation events");
        }
    }

    /// Moves page focus for a pointer press on `target` (a hit test, or
    /// `None` for the page background).
    pub(crate) fn pointer_down(&self, target: Option<NodeID>) {
        if self
            .commands
            .send(PageCommand::PointerDown(target))
            .is_err()
        {
            log::warn!("page session is not running; dropped pointer press");
        }
    }

    /// Delivers a key press (`keydown`, then its default action, such as
    /// typing into the focused text control) and waits up to a second for
    /// the outcome. A page that does not answer is treated as allowing the
    /// key without handling it.
    pub(crate) fn key(&self, input: browser::KeyInput) -> browser::KeyOutcome {
        let unhandled = browser::KeyOutcome {
            allowed: true,
            handled: false,
        };
        let (response, receiver) = mpsc::channel();
        if self
            .commands
            .send(PageCommand::Key { input, response })
            .is_err()
        {
            log::warn!("page session is not running; dropped key press");
            return unhandled;
        }
        receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap_or(unhandled)
    }

    /// Pastes `text` into the focused text control.
    pub(crate) fn insert_text(&self, text: String) {
        if self.commands.send(PageCommand::InsertText(text)).is_err() {
            log::warn!("page session is not running; dropped paste");
        }
    }

    /// Cuts the focused text control's selection and returns it.
    pub(crate) fn cut(&self) -> Option<String> {
        let (response, receiver) = mpsc::channel();
        self.commands.send(PageCommand::Cut(response)).ok()?;
        receiver
            .recv_timeout(Duration::from_millis(250))
            .ok()
            .flatten()
    }

    /// Reports focus and text-control changes of the next loaded page to
    /// `changed`, like [`Self::watch_dom`] does for the DOM.
    pub(crate) fn watch_focus(&self, changed: FocusChanged) {
        if self
            .commands
            .send(PageCommand::WatchFocus(changed))
            .is_err()
        {
            log::warn!("page session is not running; dropped focus watcher");
        }
    }

    /// The page's focus as of the last command the session finished.
    pub(crate) fn focus(&self) -> PageFocus {
        self.focus
            .lock()
            .map_or_else(|_| PageFocus::default(), |focus| focus.clone())
    }

    /// Evaluates a DevTools command in the live page realm and returns its value.
    pub(crate) fn evaluate_console(
        &self,
        source: String,
    ) -> Result<mpsc::Receiver<Result<String, String>>, String> {
        let (response, receiver) = mpsc::channel();
        self.commands
            .send(PageCommand::EvaluateConsole { source, response })
            .map_err(|_| "page session is not running".to_owned())?;
        Ok(receiver)
    }

    /// Reads every Storage-tab area of the live page and returns the panel
    /// snapshot. `None` when no page session is loaded, or when the session
    /// does not answer within [`STORAGE_TIMEOUT`] (a busy page never
    /// freezes the UI thread).
    pub(crate) fn storage_snapshot(&self) -> Option<crate::storage_panel::StorageSnapshot> {
        self.storage_request(None, Vec::new())
    }

    /// Performs a Storage-tab intent against the live page (with the key and
    /// value collected by the shell for Add/Edit) and returns the refreshed
    /// panel snapshot of every category. `None` when no page session is
    /// loaded or it does not answer within [`STORAGE_TIMEOUT`].
    ///
    /// An intent for an origin other than the loaded page's is not applied;
    /// the current page's snapshot is returned instead. When an action
    /// fails, the affected category shows the error and later actions of the
    /// same intent are skipped.
    pub(crate) fn apply_storage_intent(
        &self,
        intent: crate::storage_panel::StorageActionIntent,
        edit: Option<crate::storage_source::StorageEdit>,
    ) -> Option<crate::storage_panel::StorageSnapshot> {
        let origin = crate::storage_source::intent_origin(&intent).map(str::to_owned);
        let actions = crate::storage_source::bridge_actions(&intent, edit);
        self.storage_request(origin, actions)
    }

    fn storage_request(
        &self,
        origin: Option<String>,
        actions: Vec<(browser::StorageKind, browser::StorageAction)>,
    ) -> Option<crate::storage_panel::StorageSnapshot> {
        let (response, receiver) = mpsc::channel();
        self.commands
            .send(PageCommand::Storage {
                origin,
                actions,
                response,
            })
            .ok()?;
        match receiver.recv_timeout(STORAGE_TIMEOUT) {
            Ok(snapshots) => snapshots.map(crate::storage_source::panel_snapshot),
            Err(error) => {
                log::debug!("page session did not answer the storage request: {error}");
                None
            }
        }
    }

    /// Dispatches a trusted native `keyup` event to the current page.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn keyup(
        &self,
        key: String,
        code: String,
        location: u32,
        ctrl_key: bool,
        shift_key: bool,
        alt_key: bool,
        meta_key: bool,
        repeat: bool,
    ) -> bool {
        let (response, receiver) = mpsc::channel();
        if self
            .commands
            .send(PageCommand::Keyup {
                key,
                code,
                location,
                ctrl_key,
                shift_key,
                alt_key,
                meta_key,
                repeat,
                response,
            })
            .is_err()
        {
            log::warn!("page session is not running; dropped keyup");
            return true;
        }
        receiver
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap_or(true)
    }

    /// Reports DOM changes of the next loaded page to `changed`.
    ///
    /// Call this before [`Self::load_with_viewport`]; it applies to that load
    /// and lasts until [`Self::unload`]. Script changes are checked after the
    /// page's scripts run and after every click, so the shell can lay out
    /// the live tree. The session thread also runs the page's event loop
    /// (timers, animation frames, inserted scripts) and reports the changes
    /// those tasks make the same way.
    pub(crate) fn watch_dom(&self, changed: DomChanged) {
        if self.commands.send(PageCommand::WatchDom(changed)).is_err() {
            log::warn!("page session is not running; dropped DOM watcher");
        }
    }

    /// Updates the viewport dimensions exposed to the live page session.
    pub(crate) fn resize(&self, viewport: ViewportSize) {
        if self.commands.send(PageCommand::Resize(viewport)).is_err() {
            log::warn!("page session is not running; dropped resize");
        }
    }

    /// Updates the vertical scroll offset exposed to the live page session.
    pub(crate) fn set_scroll_y(&self, scroll_y: f32) {
        if self
            .commands
            .send(PageCommand::ScrollY(scroll_y as f64))
            .is_err()
        {
            log::warn!("page session is not running; dropped scroll position update");
        }
    }

    /// Returns a serialization of the current live DOM after scripts mutate it.
    pub(crate) fn snapshot_html(&self) -> Option<String> {
        let (sender, receiver) = mpsc::channel();
        self.commands.send(PageCommand::Snapshot(sender)).ok()?;
        receiver
            .recv_timeout(std::time::Duration::from_millis(250))
            .ok()
    }

    /// A handle that another thread, such as the MCP server, uses to reach
    /// this tab's page session. It stays valid across navigations: it always
    /// talks to whichever document the session holds when a command arrives.
    pub(crate) fn handle(&self) -> PageHandle {
        PageHandle {
            commands: self.commands.clone(),
            script_error: Arc::clone(&self.script_error),
        }
    }
}

/// Blocking access to a tab's page session from a thread other than the UI
/// thread, for automation clients such as the MCP server.
///
/// Every method waits up to `timeout` for the session thread. Never call
/// these from the UI thread: a script waiting on an `alert` dialog holds the
/// session until the UI thread shows that dialog, so waiting there would
/// deadlock.
#[derive(Clone)]
pub(crate) struct PageHandle {
    commands: mpsc::Sender<PageCommand>,
    script_error: Arc<Mutex<Option<String>>>,
}

impl PageHandle {
    fn request<T>(
        &self,
        command: impl FnOnce(mpsc::Sender<T>) -> PageCommand,
        timeout: Duration,
    ) -> Result<T, String> {
        let (sender, receiver) = mpsc::channel();
        self.commands
            .send(command(sender))
            .map_err(|_| "the page session has stopped".to_owned())?;
        receiver.recv_timeout(timeout).map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => format!(
                "the page did not answer within {} seconds; it may be waiting for a dialog \
                 in the browser window",
                timeout.as_secs_f64()
            ),
            mpsc::RecvTimeoutError::Disconnected => "the page session has stopped".to_owned(),
        })
    }

    /// Waits until the session has handled every earlier command, such as a
    /// queued page load, then returns that page's first startup script error.
    pub(crate) fn settle(&self, timeout: Duration) -> Result<Option<String>, String> {
        self.request(PageCommand::Flush, timeout)?;
        Ok(self.script_error.lock().map_or(None, |error| error.clone()))
    }

    /// Evaluates `source` in the current document and returns its completion
    /// value as a string, or the script's error message.
    pub(crate) fn evaluate(&self, source: &str, timeout: Duration) -> Result<String, String> {
        let source = source.to_owned();
        self.request(|reply| PageCommand::Evaluate { source, reply }, timeout)?
    }

    /// A copy of the live DOM, or `None` when no document has loaded.
    pub(crate) fn document(&self, timeout: Duration) -> Result<Option<html::HTMLDocument>, String> {
        self.request(PageCommand::Document, timeout)
    }

    /// Clicks `node`; returns `false` when a listener called
    /// `preventDefault()`.
    pub(crate) fn click(&self, node: NodeID, timeout: Duration) -> Result<bool, String> {
        self.request(|reply| PageCommand::ClickNode { node, reply }, timeout)
    }

    /// Focuses `node` when given, then types `text` key by key.
    pub(crate) fn type_text(
        &self,
        node: Option<NodeID>,
        text: &str,
        timeout: Duration,
    ) -> Result<(), String> {
        let text = text.to_owned();
        self.request(|reply| PageCommand::TypeText { node, text, reply }, timeout)?
    }

    /// Presses one key and returns what the page did with it.
    pub(crate) fn press_key(
        &self,
        input: browser::KeyInput,
        timeout: Duration,
    ) -> Result<browser::KeyOutcome, String> {
        self.request(|reply| PageCommand::PressKey { input, reply }, timeout)?
    }
}

/// The tree and style sheets the shell last laid out a page with.
type ShownDom = (html::HTMLDocument, Option<Vec<String>>);

/// Sends the session's DOM and style sheets to `watcher` when they differ
/// from `shown`, what the shell last laid out, and remembers them as shown.
fn report_dom_change(
    session: &browser::PageSession,
    shown: &mut Option<ShownDom>,
    watcher: Option<&DomChanged>,
) {
    let Some(watcher) = watcher else {
        return;
    };
    // Typed and script-set control values are laid out as their markup.
    let live = (
        session.rendering_document(),
        session.rendering_stylesheets(),
    );
    if shown.as_ref() == Some(&live) {
        return;
    }
    log::debug!("page script changed the DOM or its styles; relaying them for layout");
    *shown = Some(live.clone());
    watcher(live.0, live.1.map(Arc::from));
}

/// Publishes the session's focus to `slot` and, when it differs from
/// `shown`, to `watcher`.
fn report_focus_change(
    session: &browser::PageSession,
    shown: &mut Option<PageFocus>,
    watcher: Option<&FocusChanged>,
    slot: &Mutex<PageFocus>,
) {
    let focus = PageFocus {
        node: session.focused_element(),
        text: session.focused_text_control(),
    };
    if let Ok(mut slot) = slot.lock() {
        slot.clone_from(&focus);
    }
    if shown.as_ref() == Some(&focus) {
        return;
    }
    *shown = Some(focus.clone());
    if let Some(watcher) = watcher {
        watcher(focus);
    }
}

fn run_page_events(
    commands: mpsc::Receiver<PageCommand>,
    script_error: &Mutex<Option<String>>,
    focus_slot: &Mutex<PageFocus>,
) {
    let mut session: Option<browser::PageSession> = None;
    // The tree the shell lays out and who to tell when scripts change it.
    let mut shown: Option<ShownDom> = None;
    let mut watcher: Option<DomChanged> = None;
    let mut shown_focus: Option<PageFocus> = None;
    let mut focus_watcher: Option<FocusChanged> = None;
    let mut performance: Option<Arc<Mutex<PerformanceLog>>> = None;
    let record = |log: &Option<Arc<Mutex<PerformanceLog>>>, event: TimelineEvent| {
        if let Some(log) = log
            && let Ok(mut log) = log.lock()
        {
            log.record(event);
        }
    };
    loop {
        // Sleep until the next command or the page's next task (timer,
        // animation frame, or script download), whichever comes first.
        let deadline = session
            .as_ref()
            .and_then(browser::PageSession::next_task_deadline);
        let command = match deadline {
            Some(deadline) => match commands
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            {
                Ok(command) => Some(command),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None => match commands.recv() {
                Ok(command) => Some(command),
                Err(_) => break,
            },
        };
        let Some(command) = command else {
            if let Some(session) = &session {
                let (result, event) =
                    TimelineEvent::measure(EventCategory::Script, "Event loop tasks", || {
                        session.run_pending_tasks()
                    });
                match result {
                    Ok(0) => {}
                    Ok(_) => {
                        record(&performance, event);
                        report_dom_change(session, &mut shown, watcher.as_ref());
                    }
                    Err(error) => log::warn!("page event loop failed: {error}"),
                }
            }
            continue;
        };
        match command {
            PageCommand::Unload => {
                if let Some(session) = &session
                    && let Err(error) = session.dispatch_unload()
                {
                    log::warn!("page unload failed; discarding the document anyway: {error}");
                }
                session = None;
                shown = None;
                watcher = None;
                shown_focus = None;
                focus_watcher = None;
                if let Ok(mut slot) = focus_slot.lock() {
                    *slot = PageFocus::default();
                }
                performance = None;
                set_script_error(script_error, None);
            }
            PageCommand::Load {
                page,
                console,
                alert_sink,
                runtime,
                device_pixel_ratio,
                viewport,
                navigate,
                performance: log,
                fetch_observer,
            } => {
                log::debug!("page session loading {}", page.url);
                performance = log;
                // A previous page's failure must not be blamed on this one.
                set_script_error(script_error, None);
                let controller = runtime.request_controller(None);
                let (result, event) =
                    TimelineEvent::measure(EventCategory::Script, "Evaluate scripts", || {
                        runtime.open_page_with_fetch_observer(
                            &page,
                            console,
                            alert_sink,
                            controller,
                            runtime.security_context_for_url(&page.url),
                            device_pixel_ratio,
                            viewport,
                            navigate,
                            fetch_observer,
                        )
                    });
                record(&performance, event);
                match result {
                    Ok(loaded) => {
                        let error = loaded
                            .initial_script_errors()
                            .first()
                            .map(js::JsError::describe);
                        // The first layout used the loaded markup and sheets.
                        shown = Some((
                            html::parse_raw_html(&page.html),
                            loaded
                                .rendering_stylesheets()
                                .map(|_| page.stylesheets.clone()),
                        ));
                        report_dom_change(&loaded, &mut shown, watcher.as_ref());
                        report_focus_change(
                            &loaded,
                            &mut shown_focus,
                            focus_watcher.as_ref(),
                            focus_slot,
                        );
                        session = Some(loaded);
                        set_script_error(script_error, error);
                    }
                    Err(error) => {
                        log::debug!("page script failed: {error}");
                        set_script_error(script_error, Some(error.to_string()));
                    }
                }
            }
            PageCommand::Resize(viewport) => {
                if let Some(session) = &mut session {
                    session.set_viewport(viewport);
                }
            }
            PageCommand::ScrollY(scroll_y) => {
                if let Some(session) = &mut session {
                    session.set_scroll_y(scroll_y);
                }
            }
            PageCommand::DevicePixelRatio(device_pixel_ratio) => {
                if let Some(session) = &session
                    && let Err(error) = session.set_device_pixel_ratio(device_pixel_ratio)
                {
                    log::warn!("could not update window.devicePixelRatio: {error}");
                }
            }
            PageCommand::Click(target, modifiers) => {
                log::trace!("page click dispatched: {target:?}");
                let Some(session) = &session else {
                    continue;
                };
                let (result, event) = TimelineEvent::measure(
                    EventCategory::Script,
                    "Click listeners",
                    || match target {
                        Some(node) => session.dispatch_click_at_with_modifiers(node, modifiers),
                        None => session.dispatch_click(),
                    },
                );
                record(&performance, event);
                if let Err(error) = result {
                    log::warn!("page click failed: {error}");
                }
                report_dom_change(session, &mut shown, watcher.as_ref());
                report_focus_change(
                    session,
                    &mut shown_focus,
                    focus_watcher.as_ref(),
                    focus_slot,
                );
            }
            PageCommand::EvaluateConsole { source, response } => {
                let result = if let Some(session) = &mut session {
                    let result = session
                        .evaluate_script(&source)
                        .map(|value| value.to_string())
                        .map_err(|error| error.to_string());
                    report_dom_change(session, &mut shown, watcher.as_ref());
                    report_focus_change(
                        session,
                        &mut shown_focus,
                        focus_watcher.as_ref(),
                        focus_slot,
                    );
                    result
                } else {
                    Err("no page is loaded".to_owned())
                };
                let _ = response.send(result);
            }
            PageCommand::Keyup {
                key,
                code,
                location,
                ctrl_key,
                shift_key,
                alt_key,
                meta_key,
                repeat,
                response,
            } => {
                let Some(session) = &session else {
                    let _ = response.send(true);
                    continue;
                };
                let (result, event) =
                    TimelineEvent::measure(EventCategory::Script, "Keyup listeners", || {
                        session.dispatch_keyup(
                            &key, &code, location, ctrl_key, shift_key, alt_key, meta_key, repeat,
                        )
                    });
                record(&performance, event);
                let allowed = match result {
                    Ok(allowed) => allowed,
                    Err(error) => {
                        log::warn!("page keyup failed: {error}");
                        true
                    }
                };
                let _ = response.send(allowed);
                report_dom_change(session, &mut shown, watcher.as_ref());
                report_focus_change(
                    session,
                    &mut shown_focus,
                    focus_watcher.as_ref(),
                    focus_slot,
                );
            }
            PageCommand::WatchDom(changed) => watcher = Some(changed),
            PageCommand::WatchFocus(changed) => focus_watcher = Some(changed),
            PageCommand::PointerDown(target) => {
                let Some(session) = &session else {
                    continue;
                };
                if let Err(error) = session.focus_at(target) {
                    log::warn!("page focus change failed: {error}");
                }
                report_dom_change(session, &mut shown, watcher.as_ref());
                report_focus_change(
                    session,
                    &mut shown_focus,
                    focus_watcher.as_ref(),
                    focus_slot,
                );
            }
            PageCommand::Key { input, response } => {
                let Some(session) = &session else {
                    let _ = response.send(browser::KeyOutcome {
                        allowed: true,
                        handled: false,
                    });
                    continue;
                };
                let (result, event) =
                    TimelineEvent::measure(EventCategory::Script, "Keydown listeners", || {
                        session.press_key(&input)
                    });
                record(&performance, event);
                let outcome = result.unwrap_or_else(|error| {
                    log::warn!("page key press failed: {error}");
                    browser::KeyOutcome {
                        allowed: true,
                        handled: false,
                    }
                });
                // Publish the caret before answering, so the shell paints it.
                report_focus_change(
                    session,
                    &mut shown_focus,
                    focus_watcher.as_ref(),
                    focus_slot,
                );
                let _ = response.send(outcome);
                report_dom_change(session, &mut shown, watcher.as_ref());
            }
            PageCommand::InsertText(text) => {
                let Some(session) = &session else {
                    continue;
                };
                if let Err(error) = session.insert_text(&text) {
                    log::warn!("page paste failed: {error}");
                }
                report_dom_change(session, &mut shown, watcher.as_ref());
                report_focus_change(
                    session,
                    &mut shown_focus,
                    focus_watcher.as_ref(),
                    focus_slot,
                );
            }
            PageCommand::Cut(response) => {
                let Some(session) = &session else {
                    let _ = response.send(None);
                    continue;
                };
                let text = session.cut_selection().unwrap_or_else(|error| {
                    log::warn!("page cut failed: {error}");
                    None
                });
                let _ = response.send(text);
                report_dom_change(session, &mut shown, watcher.as_ref());
                report_focus_change(
                    session,
                    &mut shown_focus,
                    focus_watcher.as_ref(),
                    focus_slot,
                );
            }
            PageCommand::TypeText { node, text, reply } => {
                let Some(session) = &session else {
                    let _ = reply.send(Err("no document is loaded in this tab".to_owned()));
                    continue;
                };
                let result = (|| {
                    if let Some(node) = node
                        && !session.focus_element(node)?
                    {
                        return Ok(Err("the element cannot take focus".to_owned()));
                    }
                    session.type_text(&text).map(Ok)
                })()
                .unwrap_or_else(|error| Err(error.to_string()));
                let _ = reply.send(result);
                report_dom_change(session, &mut shown, watcher.as_ref());
                report_focus_change(
                    session,
                    &mut shown_focus,
                    focus_watcher.as_ref(),
                    focus_slot,
                );
            }
            PageCommand::PressKey { input, reply } => {
                let Some(session) = &session else {
                    let _ = reply.send(Err("no document is loaded in this tab".to_owned()));
                    continue;
                };
                let result = session
                    .press_key(&input)
                    .and_then(|outcome| session.release_key(&input).map(|_| outcome))
                    .map_err(|error| error.to_string());
                let _ = reply.send(result);
                report_dom_change(session, &mut shown, watcher.as_ref());
                report_focus_change(
                    session,
                    &mut shown_focus,
                    focus_watcher.as_ref(),
                    focus_slot,
                );
            }
            PageCommand::Flush(sender) => {
                let _ = sender.send(());
            }
            PageCommand::Snapshot(sender) => {
                let html = session
                    .as_ref()
                    .map_or_else(String::new, browser::PageSession::document_html);
                let _ = sender.send(html);
            }
            PageCommand::Storage {
                origin,
                actions,
                response,
            } => {
                let snapshots = session
                    .as_ref()
                    .map(|session| apply_storage_actions(session, origin.as_deref(), actions));
                let _ = response.send(snapshots);
            }
            PageCommand::Evaluate { source, reply } => {
                let Some(session) = &session else {
                    let _ = reply.send(Err("no document is loaded in this tab".to_owned()));
                    continue;
                };
                let (result, event) =
                    TimelineEvent::measure(EventCategory::Script, "Automation script", || {
                        session.evaluate_script(&source)
                    });
                record(&performance, event);
                let _ = reply.send(
                    result
                        .map(|value| value.to_string())
                        .map_err(|error| error.to_string()),
                );
                report_dom_change(session, &mut shown, watcher.as_ref());
                report_focus_change(
                    session,
                    &mut shown_focus,
                    focus_watcher.as_ref(),
                    focus_slot,
                );
            }
            PageCommand::Document(reply) => {
                let _ = reply.send(session.as_ref().map(browser::PageSession::live_document));
            }
            PageCommand::AnimationEvents(events) => {
                let Some(session) = &session else {
                    continue;
                };
                let (result, event) = TimelineEvent::measure(
                    EventCategory::Script,
                    "Animation event listeners",
                    || session.dispatch_animation_events(&events),
                );
                record(&performance, event);
                if let Err(error) = result {
                    log::warn!("animation events failed: {error}");
                }
                report_dom_change(session, &mut shown, watcher.as_ref());
            }
            PageCommand::ClickNode { node, reply } => {
                let Some(session) = &session else {
                    let _ = reply.send(true);
                    continue;
                };
                let (result, event) =
                    TimelineEvent::measure(EventCategory::Script, "Click listeners", || {
                        session.dispatch_click_at(node)
                    });
                record(&performance, event);
                let allowed = match result {
                    Ok(js::Value::Boolean(allowed)) => allowed,
                    Ok(_) => true,
                    Err(error) => {
                        log::warn!("page click failed: {error}");
                        true
                    }
                };
                let _ = reply.send(allowed);
                report_dom_change(session, &mut shown, watcher.as_ref());
                report_focus_change(
                    session,
                    &mut shown_focus,
                    focus_watcher.as_ref(),
                    focus_slot,
                );
            }
        }
    }
}

/// Applies storage `actions` to `session`, stopping at the first failure,
/// then reads every storage area. A failed area reports the action's error
/// instead of its re-read contents so the panel shows why the change failed.
/// When `origin` names a different origin than the session's, nothing is
/// applied.
fn apply_storage_actions(
    session: &browser::PageSession,
    origin: Option<&str>,
    actions: Vec<(browser::StorageKind, browser::StorageAction)>,
) -> Vec<browser::StorageSnapshot> {
    // Every snapshot carries the session's origin; IndexedDB reads are free
    // because the runtime does not implement it.
    let session_origin = session
        .storage_snapshot(browser::StorageKind::IndexedDb)
        .origin;
    let mut failure = None;
    if origin.is_none_or(|origin| origin == session_origin) {
        for (kind, action) in actions {
            if matches!(action, browser::StorageAction::Refresh) {
                continue;
            }
            let result = session.apply_storage_action(kind, action);
            if matches!(result.availability, browser::StorageAvailability::Error(_)) {
                failure = Some(result);
                break;
            }
        }
    } else if !actions.is_empty() {
        log::debug!("storage intent for {origin:?} ignored; page origin is {session_origin}");
    }
    crate::storage_source::ALL_KINDS
        .into_iter()
        .map(|kind| match failure.take_if(|failed| failed.kind == kind) {
            Some(failed) => failed,
            None => session.storage_snapshot(kind),
        })
        .collect()
}

fn set_script_error(slot: &Mutex<Option<String>>, error: Option<String>) {
    if let Ok(mut slot) = slot.lock() {
        *slot = error;
    }
}

/// Renders `layout`, scrolled down by `scroll_y` CSS pixels, into a
/// `width` × `height` device-pixel pixmap sized for the page card.
///
/// Text drawn with the system page font is rasterized at device resolution;
/// the bitmap fallback renders at 1x and is scaled up with nearest-neighbor
/// sampling so it keeps a consistent logical size on Retina. When the
/// document is taller than the viewport, an overlay scrollbar thumb shows
/// the scroll position. Returns `None` for an empty area.
#[cfg(test)]
pub(crate) fn render_page(
    layout: &PageLayout,
    width: u32,
    height: u32,
    scale: f64,
    scroll: f32,
) -> Option<Pixmap> {
    render_page_with_find(layout, width, height, scale, scroll, None, false)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_page_with_find(
    layout: &PageLayout,
    width: u32,
    height: u32,
    scale_factor: f64,
    scroll_y: f32,
    find: Option<&crate::find_in_page::FindInPage>,
    dark: bool,
) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(width, height)?;
    if find.is_none() && layout.selection.get().is_none() && layout.fonts.default_font().is_some() {
        render_cached(&mut pixmap, layout, scale_factor, scroll_y);
        draw_scrollbar(&mut pixmap, layout, scale_factor, scroll_y);
        return Some(pixmap);
    }
    log::trace!("rendering page {width}x{height} at scale {scale_factor}, scroll {scroll_y}");
    let frame = compose_frame_with_find(layout, width, height, scale_factor, scroll_y, find, dark);
    // Device pixels per frame pixel: 1 when the frame is already at device
    // resolution, otherwise the window's scale for the 1x bitmap fallback.
    let frame_scale = if frame.width == width {
        1.0
    } else {
        scale_factor
    };
    for (y, row) in pixmap
        .data_mut()
        .chunks_exact_mut(width as usize * 4)
        .enumerate()
    {
        let source_y = ((y as f64 / frame_scale) as u32).min(frame.height - 1);
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let source_x = ((x as f64 / frame_scale) as u32).min(frame.width - 1);
            let offset = (source_y * frame.width + source_x) as usize * 4;
            let rgba = &frame.pixels[offset..offset + 4];
            // Composite RGBA onto the white page so the card stays opaque.
            let alpha = u32::from(rgba[3]);
            let channel =
                |value: u8| ((u32::from(value) * alpha + 255 * (255 - alpha)) / 255) as u8;
            pixel.copy_from_slice(&[channel(rgba[0]), channel(rgba[1]), channel(rgba[2]), 255]);
        }
    }
    draw_scrollbar(&mut pixmap, layout, scale_factor, scroll_y);
    Some(pixmap)
}

/// Fills `pixmap` with the viewport at `scroll_y` from the layout's cached
/// raster band, rasterizing a new band (the viewport plus half a viewport
/// of margin above and below) only when the viewport leaves the old one.
///
/// The result matches a direct render: the band is painted at a whole
/// device-pixel offset, as [`compose_frame_with_find`] snaps the scroll.
/// Only used without find highlights or a selection, which paint extra
/// content on top of the page.
fn render_cached(pixmap: &mut Pixmap, layout: &PageLayout, scale_factor: f64, scroll_y: f32) {
    let (width, height) = (pixmap.width(), pixmap.height());
    let scale = scale_factor as f32;
    let offset = (scroll_y.max(0.0) * scale).round() as u32;
    let mut slot = layout.band.borrow_mut();
    let fits = |band: &RasterBand| {
        band.width == width
            && band.scale == scale.to_bits()
            && band.top <= offset
            && offset + height <= band.top + band.height
    };
    if !slot.as_ref().is_some_and(fits) {
        let top = offset.saturating_sub(height / 2);
        let band_height = height * 2;
        log::trace!("rasterizing band at {top}, {band_height} tall");
        let list = paint::paint_document_band(
            &layout.tree,
            top as f32 / scale,
            band_height as f32 / scale,
            |_| Vec::new(),
        );
        let mut frame = Compositor::new(width, band_height).compose_page(
            &list,
            &layout.fonts,
            &layout.images,
            scale,
        );
        // Composite onto the white page once so every scroll step is a copy.
        for rgba in frame.pixels.as_chunks_mut::<4>().0 {
            let alpha = u32::from(rgba[3]);
            for value in &mut rgba[..3] {
                *value = ((u32::from(*value) * alpha + 255 * (255 - alpha)) / 255) as u8;
            }
            rgba[3] = 255;
        }
        *slot = Some(RasterBand {
            width,
            scale: scale.to_bits(),
            top,
            height: band_height,
            pixels: frame.pixels,
        });
    }
    let band = slot.as_ref().expect("the band was just rasterized");
    let row_bytes = width as usize * 4;
    let first = (offset - band.top) as usize * row_bytes;
    let rows = &band.pixels[first..first + height as usize * row_bytes];
    pixmap.data_mut().copy_from_slice(rows);
}

/// Draws an overlay scrollbar thumb along the right edge of the page when
/// the document can scroll. Sizes are CSS pixels scaled to the device.
fn draw_scrollbar(pixmap: &mut Pixmap, layout: &PageLayout, scale_factor: f64, scroll_y: f32) {
    const THUMB_WIDTH: f32 = 6.0;
    const MARGIN: f32 = 3.0;
    const MIN_THUMB: f32 = 24.0;
    let max_scroll = layout.max_scroll();
    if max_scroll <= 0.0 {
        return;
    }
    let scale = scale_factor as f32;
    let track = pixmap.height() as f32 - 2.0 * MARGIN * scale;
    let viewport = layout.css_size.1 as f32;
    let thumb_height = (track * viewport / (viewport + max_scroll))
        .max(MIN_THUMB * scale)
        .min(track);
    let fraction = (scroll_y / max_scroll).clamp(0.0, 1.0);
    let Some(thumb) = crate::toolbar::rounded_rect(
        pixmap.width() as f32 - (THUMB_WIDTH + MARGIN) * scale,
        MARGIN * scale + fraction * (track - thumb_height),
        THUMB_WIDTH * scale,
        thumb_height,
        THUMB_WIDTH * scale / 2.0,
    ) else {
        return;
    };
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(0, 0, 0, 90);
    paint.anti_alias = true;
    pixmap.fill_path(
        &thumb,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
}

#[cfg(test)]
#[path = "content_coverage_tests.rs"]
mod coverage_tests;

#[cfg(test)]
mod tests {
    use super::*;

    struct SilentAlert;

    impl AlertSink for SilentAlert {
        fn alert(&self, _message: &str) {}
    }

    fn test_alert_sink() -> Arc<dyn AlertSink> {
        Arc::new(SilentAlert)
    }

    fn test_runtime() -> BrowserRuntime {
        BrowserRuntime::in_memory()
    }

    #[test]
    fn console_commands_share_the_live_page_realm() {
        let events = PageEvents::new();
        let page = Page {
            url: "https://example.test/".into(),
            html: "<script>var pageValue = 40;</script>".into(),
            stylesheets: Vec::new(),
            scripts: vec!["var pageValue = 40;".into()],
            resources: Default::default(),
        };
        events.load_with_viewport(
            &page,
            Arc::new(NoopConsole),
            test_alert_sink(),
            test_runtime(),
            1.0,
            None,
            Arc::new(|_, _| {}),
            None,
        );
        let first = events.evaluate_console("pageValue + 2".into()).unwrap();
        assert_eq!(
            first
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            Ok("42".into())
        );
        let mutation = events.evaluate_console("pageValue = 100".into()).unwrap();
        assert_eq!(
            mutation
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            Ok("100".into())
        );
        let read_back = events.evaluate_console("pageValue".into()).unwrap();
        assert_eq!(
            read_back
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            Ok("100".into())
        );
    }

    #[test]
    fn unloading_a_page_dispatches_window_unload_before_discarding_session() {
        let events = PageEvents::new();
        let page = Page {
            url: "https://example.test/".into(),
            html: "<main></main>".into(),
            stylesheets: Vec::new(),
            scripts: vec![
                "window.onunload = function () { alert('unloaded'); throw 'unload failure'; };"
                    .into(),
            ],
            resources: Default::default(),
        };
        let (alerts, received) = std::sync::mpsc::channel();
        struct RecordingAlert(std::sync::mpsc::Sender<String>);
        impl AlertSink for RecordingAlert {
            fn alert(&self, message: &str) {
                let _ = self.0.send(message.to_owned());
            }
        }
        events.load(&page, Arc::new(RecordingAlert(alerts)), test_runtime(), 1.0);
        let settled = events.evaluate_console("1".into()).unwrap();
        assert_eq!(
            settled
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            Ok("1".into())
        );

        events.unload();
        assert_eq!(
            received
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            "unloaded"
        );
        let after = events.evaluate_console("1".into()).unwrap();
        assert_eq!(
            after
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            Err("no page is loaded".into())
        );
    }

    /// Loads `script` into a fresh session for `https://storage.example/`
    /// and waits until the session has run it.
    fn storage_page(script: &str) -> PageEvents {
        let events = PageEvents::new();
        let page = Page {
            url: "https://storage.example/".into(),
            html: "<html><body></body></html>".into(),
            stylesheets: Vec::new(),
            scripts: vec![script.into()],
            resources: Default::default(),
        };
        events.load(&page, test_alert_sink(), test_runtime(), 1.0);
        let settled = events.evaluate_console("1".into()).unwrap();
        assert_eq!(
            settled
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            Ok("1".into())
        );
        events
    }

    fn local_rows(
        snapshot: &crate::storage_panel::StorageSnapshot,
    ) -> Vec<crate::storage_panel::StorageRow> {
        let local = snapshot
            .categories
            .iter()
            .find(|c| c.category == crate::storage_panel::StorageCategory::LocalStorage)
            .expect("local storage category");
        assert_eq!(local.origins.len(), 1);
        assert_eq!(local.origins[0].origin, "https://storage.example");
        local.origins[0].rows.clone()
    }

    #[test]
    fn storage_snapshot_is_none_without_a_loaded_page() {
        assert_eq!(PageEvents::new().storage_snapshot(), None);
    }

    #[test]
    fn storage_snapshot_reads_and_intents_change_the_live_page() {
        use crate::storage_panel::{StorageActionIntent, StorageCategory, StorageRow};
        use crate::storage_source::StorageEdit;

        let events = storage_page("localStorage.setItem('theme', 'dark');");
        let snapshot = events.storage_snapshot().expect("page is loaded");
        assert_eq!(snapshot.categories.len(), StorageCategory::ALL.len());
        assert_eq!(
            local_rows(&snapshot),
            vec![StorageRow::new("theme", "dark")]
        );

        let renamed = events
            .apply_storage_intent(
                StorageActionIntent::Edit {
                    category: StorageCategory::LocalStorage,
                    origin: "https://storage.example".into(),
                    row: StorageRow::new("theme", "dark"),
                },
                Some(StorageEdit {
                    key: "mode".into(),
                    value: "light".into(),
                }),
            )
            .expect("page is loaded");
        assert_eq!(local_rows(&renamed), vec![StorageRow::new("mode", "light")]);
        let script_view = events
            .evaluate_console("localStorage.getItem('mode')".into())
            .unwrap();
        assert_eq!(
            script_view
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            Ok("light".into())
        );

        let deleted = events
            .apply_storage_intent(
                StorageActionIntent::Delete {
                    category: StorageCategory::LocalStorage,
                    origin: "https://storage.example".into(),
                    key: "mode".into(),
                },
                None,
            )
            .expect("page is loaded");
        assert!(local_rows(&deleted).is_empty());
    }

    #[test]
    fn a_failed_storage_action_shows_its_error_on_the_category() {
        use crate::storage_panel::{StorageActionIntent, StorageCategory, StorageState};
        use crate::storage_source::StorageEdit;

        // Cookie access is denied until the user grants the permission.
        let events = storage_page("");
        let snapshot = events
            .apply_storage_intent(
                StorageActionIntent::Add {
                    category: StorageCategory::Cookies,
                    origin: "https://storage.example".into(),
                },
                Some(StorageEdit {
                    key: "sid".into(),
                    value: "abc".into(),
                }),
            )
            .expect("page is loaded");
        let cookies = snapshot
            .categories
            .iter()
            .find(|c| c.category == StorageCategory::Cookies)
            .expect("cookie category");
        assert_eq!(
            cookies.origins[0].state,
            StorageState::Error("Storage access is blocked for this site".into())
        );
        assert!(cookies.origins[0].rows.is_empty());
    }

    #[test]
    fn storage_intents_for_another_origin_are_not_applied() {
        use crate::storage_panel::{StorageActionIntent, StorageCategory, StorageRow};

        let events = storage_page("localStorage.setItem('keep', 'me');");
        let snapshot = events
            .apply_storage_intent(
                StorageActionIntent::Delete {
                    category: StorageCategory::LocalStorage,
                    origin: "https://other.example".into(),
                    key: "keep".into(),
                },
                None,
            )
            .expect("page is loaded");
        assert_eq!(local_rows(&snapshot), vec![StorageRow::new("keep", "me")]);
    }

    /// The color the welcome stylesheet gives `property` in its rule for
    /// `selector`, as RGBA bytes.
    fn welcome_color(page: &Page, selector: &str, property: &str) -> [u8; 4] {
        let sheet = css::parse_stylesheet(&page.stylesheets[0]);
        let value = sheet
            .rules
            .iter()
            .filter(|rule| rule.selector.0.trim() == selector)
            .find_map(|rule| {
                rule.declarations
                    .iter()
                    .find(|item| item.property == property)
            })
            .expect("welcome color declaration");
        let color = css::parse_color(&value.value).expect("supported welcome color");
        [color.r, color.g, color.b, color.a]
    }

    fn rect_for_class(page: &PageLayout, class: &str) -> Option<layout::Rect> {
        let node = page
            .document
            .get_nodes()
            .iter()
            .enumerate()
            .find_map(|(index, node)| {
                let NodeKind::Element(element) = node.get_kind() else {
                    return None;
                };
                element
                    .get_attributes()
                    .iter()
                    .any(|attribute| {
                        attribute.get_name() == "class"
                            && attribute
                                .get_value()
                                .split_ascii_whitespace()
                                .any(|c| c == class)
                    })
                    .then(|| NodeID::new(index))
            })?;
        fn find(layout_box: &layout::LayoutBox, node: NodeID) -> Option<layout::Rect> {
            if layout_box.node == Some(node) {
                return Some(layout_box.rect);
            }
            layout_box
                .children
                .iter()
                .find_map(|child| find(child, node))
        }
        find(&page.tree.root, node)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unloading_a_replaced_document_removes_old_click_listeners() {
        struct Recording(std::sync::mpsc::Sender<String>);
        impl AlertSink for Recording {
            fn alert(&self, message: &str) {
                let _ = self.0.send(message.into());
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let alerts = Arc::new(Recording(tx));
        let events = PageEvents::new();
        let old = Page {
            url: "https://old.test/".into(),
            html: "<script></script>".into(),
            stylesheets: vec![],
            scripts: vec![
                "function click() { alert('old') } document.addEventListener('click', click)"
                    .into(),
            ],
            resources: Default::default(),
        };
        events.load(&old, alerts.clone(), test_runtime(), 1.0);
        events.click(None);
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            "old"
        );
        events.unload();
        events.click(None);
        let new = Page {
            url: "https://new.test/".into(),
            html: "<script></script>".into(),
            stylesheets: vec![],
            scripts: vec!["alert('new')".into()],
            resources: Default::default(),
        };
        events.load(&new, alerts, test_runtime(), 1.0);
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            "new"
        );
        assert!(rx.try_recv().is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn actual_outline_font_highlights_use_the_same_advances_as_rendering() {
        let font = OutlineFont::load_first([
            "/System/Library/Fonts/Supplemental/Times New Roman.ttf",
            "/System/Library/Fonts/Times.ttc",
            "/System/Library/Fonts/Helvetica.ttc",
        ])
        .expect("macOS page font");
        let doc = html::parse_raw_html("<body><p>WiWi</p></body>");
        let styles = css::style_document(&doc, &[]);
        let tree = layout::layout_document(
            &doc,
            &styles,
            Size {
                width: 300.0,
                height: 100.0,
            },
            &font,
        );
        let fragment = tree
            .paint_order()
            .into_iter()
            .find_map(|p| {
                if let layout::PaintItem::Text(t) = p {
                    Some(t)
                } else {
                    None
                }
            })
            .unwrap();
        let rect = text_range_rect(fragment, 1..2, &font).unwrap();
        assert_eq!(
            rect.x,
            fragment.rect.x + font.advance('W', fragment.font_size)
        );
        assert_eq!(rect.width, font.advance('i', fragment.font_size));
        assert!(rect.width < font.advance('W', fragment.font_size));
        for scale in [1.0, 1.5, 2.0] {
            let plain = paint::paint_document_scrolled(&tree, 0.0);
            let highlighted =
                paint::paint_document_scrolled_with_text_backgrounds(&tree, 0.0, |t| {
                    if std::ptr::eq(t, fragment) {
                        vec![paint::PaintBox {
                            rect,
                            background: Some(paint::Color {
                                r: 255,
                                g: 220,
                                b: 0,
                                a: 140,
                            }),
                        }]
                    } else {
                        vec![]
                    }
                });
            let compositor = Compositor::new((300.0 * scale) as u32, (100.0 * scale) as u32);
            let before = compositor.compose_paint_with_font(&plain, &font, scale);
            let after = compositor.compose_paint_with_font(&highlighted, &font, scale);
            assert_ne!(before.pixels, after.pixels);
            for (i, (a, b)) in before
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(after.pixels.as_chunks::<4>().0.iter())
                .enumerate()
            {
                if a != b {
                    let x = (i % after.width as usize) as f32;
                    assert!(x >= (rect.x * scale).round() && x < (rect.right() * scale).round());
                }
            }
        }
    }

    #[test]
    fn highlight_geometry_uses_real_proportional_advances() {
        struct Proportional;
        impl FontMetrics for Proportional {
            fn advance(&self, c: char, size: f32) -> f32 {
                match c {
                    'W' => size,
                    'i' => size / 5.0,
                    _ => size / 2.0,
                }
            }
            fn vertical_metrics(&self, size: f32) -> layout::VerticalMetrics {
                layout::VerticalMetrics {
                    ascent: size * 0.8,
                    descent: size * 0.2,
                    line_gap: 0.0,
                }
            }
        }
        let doc = html::parse_raw_html("<body>WiWi</body>");
        let styles = css::style_document(&doc, &[]);
        let tree = layout::layout_document(
            &doc,
            &styles,
            Size {
                width: 300.0,
                height: 100.0,
            },
            &Proportional,
        );
        let fragment = tree
            .paint_order()
            .into_iter()
            .find_map(|p| {
                if let layout::PaintItem::Text(t) = p {
                    Some(t)
                } else {
                    None
                }
            })
            .unwrap();
        let rect = text_range_rect(fragment, 1..2, &Proportional).unwrap();
        assert_eq!(rect.x, fragment.rect.x + fragment.font_size);
        assert_eq!(rect.width, fragment.font_size / 5.0);
        assert!(rect.width < fragment.rect.width / 4.0);
        assert_eq!(rect.y, fragment.rect.y);
        assert!(text_range_rect(fragment, 0..0, &Proportional).is_none());
    }

    #[test]
    fn backgrounds_follow_each_wrapped_fragment_and_no_find_preserves_pixels() {
        use crate::find_in_page::FindInPage;
        let page = browser::Page {
            url: "byui://test".into(),
            html: "<body><p>Hello <span>world</span> again hello world</p><p>WiWi</p></body>"
                .into(),
            stylesheets: vec![],
            scripts: vec![],
            resources: Default::default(),
        };
        for width in [95, 300] {
            let layout = PageLayout::new(&page, width, 100);
            let mut find = FindInPage::default();
            find.replace_runs(layout.find_text());
            find.insert("hello world");
            assert_eq!(find.count(), "1/2");
            let boxes = layout.text_backgrounds(Some(&find), false);
            assert!(boxes.len() >= 2);
            for (fragment, _, _) in layout.find_fragments() {
                if let Some(backgrounds) = boxes.get(&(fragment as *const layout::TextFragment)) {
                    for background in backgrounds {
                        assert!(background.rect.x >= fragment.rect.x);
                        assert!(background.rect.right() <= fragment.rect.right() + 0.001);
                        assert_eq!(background.rect.y, fragment.rect.y);
                    }
                }
            }
            let empty = FindInPage::default();
            assert_eq!(
                compose_frame(&layout, width, 100, 1.0, 0.0).pixels,
                compose_frame_with_find(&layout, width, 100, 1.0, 0.0, Some(&empty), false).pixels
            );
            let plain = compose_frame(&layout, width, 100, 1.0, 0.0);
            let highlighted =
                compose_frame_with_find(&layout, width, 100, 1.0, 0.0, Some(&find), false);
            assert_ne!(plain.pixels, highlighted.pixels);
            // Opaque dark glyph pixels remain dark; backgrounds are never painted over glyphs.
            for (a, b) in plain
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(highlighted.pixels.as_chunks::<4>().0.iter())
            {
                if a[..3] == [0, 0, 0] {
                    assert_eq!(a, b);
                }
            }
            for scroll in [0.0, layout.max_scroll()] {
                let mut boxes = layout.text_backgrounds(Some(&find), false);
                let list = paint::paint_document_scrolled_with_text_backgrounds(
                    &layout.tree,
                    scroll,
                    |t| {
                        boxes
                            .remove(&(t as *const layout::TextFragment))
                            .unwrap_or_default()
                    },
                );
                assert!(
                    list.items
                        .iter()
                        .any(|p| matches!(p, paint::DisplayItem::Text { .. }))
                );
            }
            for scale in [1.0, 1.5, 2.0] {
                let viewport = PageLayout::for_device(&page, 300, 200, scale);
                find.replace_runs(viewport.find_text());
                assert_eq!(find.count(), "1/2");
                assert!(
                    render_page_with_find(&viewport, 300, 200, scale, 0.0, Some(&find), true)
                        .is_some()
                );
            }
        }
    }

    #[test]
    fn find_uses_layout_text_excludes_hidden_content_and_tracks_reflow() {
        use crate::find_in_page::FindInPage;
        let page = browser::Page { url: "https://example.com/".into(),
            html: "<html><head><title>secret</title><script>secret</script><style>.gone {display:none}</style></head><body><p>Hello <span>world</span> again</p><p class='gone'>secret</p><p>world</p></body></html>".into(),
            stylesheets: vec![".gone {display:none}".into()], scripts: vec![], resources: Default::default() };
        let mut find = FindInPage::default();
        let wide = PageLayout::new(&page, 600, 100);
        find.replace_runs(wide.find_text());
        find.insert("world");
        assert_eq!(find.count(), "1/2");
        find.select_all();
        find.insert("secret");
        assert_eq!(find.count(), "0/0");
        find.select_all();
        find.insert("hello world again");
        assert_eq!(find.count(), "1/1");
        let narrow = PageLayout::new(&page, 90, 100);
        find.replace_runs(narrow.find_text());
        assert_eq!(find.count(), "1/1");
        assert!(narrow.find_text().len() >= wide.find_text().len());
        find.select_all();
        find.insert("again");
        let narrow_y = find.target().unwrap().y;
        find.replace_runs(wide.find_text());
        assert!(narrow_y > find.target().unwrap().y);
        assert_eq!(
            find.scroll_target(wide.max_scroll()),
            Some(find.target().unwrap().y.min(wide.max_scroll()))
        );
        find.replace_runs(Vec::new());
        assert_eq!(find.count(), "0/0");
    }

    #[test]
    fn demo_produces_layout_background_and_renderer_text() {
        let page = browser::welcome_page();
        let runtime = test_runtime();
        let mut scripts_evaluated = false;
        let frame = render_demo(
            &page,
            160,
            120,
            1.0,
            test_alert_sink(),
            &runtime,
            &mut scripts_evaluated,
        );
        assert_eq!((frame.width, frame.height), (160, 120));
        // The top bar spans the page from its corner, with the brand text
        // painted in it, and the white hero follows below.
        let bar = welcome_color(&page, ".topbar", "background-color");
        assert_eq!(&frame.pixels[..4], &bar);
        let inside_bar = (10 * 160 + 10) * 4;
        assert_eq!(&frame.pixels[inside_bar..inside_bar + 4], &bar);
        assert!(
            frame.pixels[..160 * 30 * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .any(|p| p == welcome_color(&page, ".topbar .brand", "color"))
        );
        let layout = PageLayout::new(&page, 160, 120);
        let hero_y = rect_for_class(&layout, "topbar")
            .expect("welcome page top bar has a layout box")
            .bottom()
            .ceil() as usize;
        let in_hero = 160 * hero_y * 4;
        assert_eq!(
            &frame.pixels[in_hero..in_hero + 4],
            &welcome_color(&page, ".hero", "background-color")
        );
    }

    #[test]
    fn page_is_scaled_to_device_pixels() {
        let page_source = browser::welcome_page();
        let runtime = test_runtime();
        evaluate_page_script(&page_source, test_alert_sink(), runtime.clone());
        for scale in [1.0, 1.5, 2.0] {
            let (width, height) = ((160.0 * scale) as u32, (120.0 * scale) as u32);
            let layout = PageLayout::for_device(&page_source, width, height, scale);
            let page = render_page(&layout, width, height, scale, 0.0).unwrap();
            assert_eq!((page.width(), page.height()), (width, height));
            let data = page.data();
            let bar = welcome_color(&page_source, ".topbar", "background-color");
            assert_eq!(&data[..4], &bar);
            let inside_bar =
                ((10.0 * scale) as usize * width as usize + (10.0 * scale) as usize) * 4;
            assert_eq!(&data[inside_bar..inside_bar + 4], &bar);
            assert!(
                data[..(30.0 * scale) as usize * width as usize * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .any(|p| p == welcome_color(&page_source, ".topbar .brand", "color"))
            );
            let hero_y = (rect_for_class(&layout, "topbar")
                .expect("welcome page top bar has a layout box")
                .bottom()
                * scale as f32)
                .ceil() as u32;
            let in_hero = (hero_y * width) as usize * 4;
            assert_eq!(
                &data[in_hero..in_hero + 4],
                &welcome_color(&page_source, ".hero", "background-color")
            );
        }
    }

    #[test]
    fn location_navigation_requests_reach_the_browser_loader_boundary() {
        let (navigate_tx, navigate_rx) = std::sync::mpsc::channel();
        let events = PageEvents::new();
        let page = Page {
            url: "https://example.test/start".into(),
            html: "<script>location.assign('/next')</script>".into(),
            stylesheets: Vec::new(),
            scripts: vec!["location.assign('/next')".into()],
            resources: Default::default(),
        };
        events.load_with_viewport(
            &page,
            Arc::new(NoopConsole),
            test_alert_sink(),
            test_runtime(),
            1.0,
            None,
            Arc::new(move |url, behavior| {
                let _ = navigate_tx.send((url, behavior));
            }),
            None,
        );

        let (url, behavior) = navigate_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("Location.assign should reach the navigation callback");
        assert_eq!(url.as_str(), "https://example.test/next");
        assert_eq!(behavior, webapis::NavigationBehavior::Auto);
    }

    #[test]
    fn script_evaluation_is_recorded_on_the_performance_timeline() {
        let events = PageEvents::new();
        let performance = Arc::new(Mutex::new(PerformanceLog::new()));
        let page = Page {
            url: "https://example.test/".into(),
            html: "<script>1 + 1</script>".into(),
            stylesheets: Vec::new(),
            scripts: vec!["1 + 1".into()],
            resources: Default::default(),
        };
        events.load_with_viewport(
            &page,
            Arc::new(NoopConsole),
            test_alert_sink(),
            test_runtime(),
            1.0,
            None,
            Arc::new(|_, _| {}),
            Some(Arc::clone(&performance)),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let labels = loop {
            let labels: Vec<_> = performance
                .lock()
                .unwrap()
                .entries()
                .iter()
                .map(|event| (event.category, event.label.clone()))
                .collect();
            if !labels.is_empty() || std::time::Instant::now() > deadline {
                break labels;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(
            labels,
            [(EventCategory::Script, "Evaluate scripts".to_owned())]
        );
    }

    #[test]
    fn page_layout_times_each_stage_once() {
        let page = Page {
            url: "https://example.test/".into(),
            html: "<p>Hello</p>".into(),
            stylesheets: vec!["p { color: red }".into(), "p { margin: 0 }".into()],
            scripts: Vec::new(),
            resources: Default::default(),
        };
        let mut layout = PageLayout::new(&page, 320, 200);
        let labels: Vec<_> = layout
            .take_timeline()
            .into_iter()
            .map(|event| (event.category, event.label))
            .collect();
        assert_eq!(
            labels,
            [
                (EventCategory::Parse, "Parse HTML".to_owned()),
                (EventCategory::Parse, "Parse stylesheet 1".to_owned()),
                (EventCategory::Parse, "Parse stylesheet 2".to_owned()),
                (EventCategory::Style, "Recalculate style".to_owned()),
                (EventCategory::Layout, "Layout 320×200".to_owned()),
            ]
        );
        assert!(layout.take_timeline().is_empty());
    }

    #[test]
    fn css_animations_relayout_the_page_until_they_finish() {
        let page = Page {
            url: "https://example.test/".into(),
            html: "<div id='tall'></div>".into(),
            stylesheets: vec![
                "body { margin: 0 } \
                 @keyframes grow { from { height: 0 } to { height: 1000px } } \
                 #tall { animation: grow 1s linear forwards }"
                    .into(),
            ],
            scripts: Vec::new(),
            resources: Default::default(),
        };
        let mut layout = PageLayout::new(&page, 100, 200);
        assert!(layout.is_animating());
        assert_eq!(layout.max_scroll(), 0.0);

        layout.take_timeline();
        layout.animate(Duration::from_millis(500));
        assert_eq!(layout.max_scroll(), 300.0);
        assert!(layout.is_animating());
        let labels: Vec<_> = layout
            .take_timeline()
            .into_iter()
            .map(|event| event.label)
            .collect();
        assert_eq!(
            labels,
            ["Animation frame: recalculate style", "Layout 100×200"]
        );

        // A layout rebuilt mid-animation (after a resize) keeps the timeline.
        let resized = PageLayout::new_at(&page, 100, 100, Duration::from_millis(500));
        assert_eq!(resized.max_scroll(), 400.0);

        layout.animate(Duration::from_secs(2));
        assert_eq!(layout.max_scroll(), 800.0);
        assert!(!layout.is_animating());
    }

    #[test]
    fn css_animation_frames_collect_start_iteration_and_end_events() {
        let page = Page {
            url: "https://example.test/".into(),
            html: "<div id='box'></div>".into(),
            stylesheets: vec![
                "@keyframes grow { from { height: 0 } to { height: 10px } } \
                 #box { animation: grow 1s linear 2 }"
                    .into(),
            ],
            scripts: Vec::new(),
            resources: Default::default(),
        };
        let mut layout = PageLayout::new(&page, 100, 100);
        let kinds = |layout: &mut PageLayout| {
            layout
                .take_animation_events()
                .into_iter()
                .map(|event| (event.kind.event_type(), event.elapsed_time))
                .collect::<Vec<_>>()
        };
        assert_eq!(kinds(&mut layout), [("animationstart", 0.0)]);
        layout.animate(Duration::from_millis(500));
        assert!(kinds(&mut layout).is_empty());
        layout.animate(Duration::from_millis(1500));
        assert_eq!(kinds(&mut layout), [("animationiteration", 1.0)]);
        layout.animate(Duration::from_millis(2500));
        assert_eq!(kinds(&mut layout), [("animationend", 2.0)]);
        assert!(!layout.is_animating());
    }

    #[test]
    fn a_click_after_load_runs_the_document_listener() {
        struct Recording {
            messages: std::sync::Mutex<Vec<String>>,
            arrived: std::sync::mpsc::Sender<()>,
        }

        impl AlertSink for Recording {
            fn alert(&self, message: &str) {
                self.messages.lock().unwrap().push(message.to_owned());
                let _ = self.arrived.send(());
            }
        }

        let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
        let alert = Arc::new(Recording {
            messages: std::sync::Mutex::new(Vec::new()),
            arrived: arrived_tx,
        });
        let events = PageEvents::new();
        events.load(
            &Page {
                url: String::new(),
                html: "<main><script src=\"script.js\"></script></main>".into(),
                stylesheets: Vec::new(),
                scripts: vec![
                    "function callback() { alert('Clicked') }\n\
                     document.addEventListener('click', callback)"
                        .into(),
                ],
                resources: Default::default(),
            },
            alert.clone(),
            test_runtime(),
            1.0,
        );
        events.click(None);

        arrived_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("document click should alert");
        assert_eq!(alert.messages.lock().unwrap().as_slice(), ["Clicked"]);
    }

    #[test]
    fn page_handle_reads_runs_scripts_and_clicks_from_another_thread() {
        let events = PageEvents::new();
        let (dom_sender, relayed) = mpsc::channel();
        events.watch_dom(Arc::new(move |dom, _| {
            let _ = dom_sender.send(dom);
        }));
        events.load(
            &Page {
                url: String::new(),
                html: "<main><p id='out'>Ready</p><button id='go'>Go</button>\
                       <a id='stop' href='/x'>x</a></main>"
                    .into(),
                stylesheets: Vec::new(),
                scripts: vec![
                    "document.getElementById('go').addEventListener('click', function () {\n\
                       document.getElementById('out').textContent = 'Clicked';\n\
                     });\n\
                     document.getElementById('stop').addEventListener('click', function (e) {\n\
                       e.preventDefault();\n\
                     });\n\
                     throw new Error('late');"
                        .into(),
                ],
                resources: Default::default(),
            },
            test_alert_sink(),
            test_runtime(),
            1.0,
        );
        let handle = events.handle();
        let timeout = Duration::from_secs(5);
        // The MCP server calls these from its own thread.
        let (startup_error, allowed, blocked, text, failure) = thread::spawn(move || {
            let startup_error = handle.settle(timeout).unwrap();
            let document = handle
                .document(timeout)
                .unwrap()
                .expect("a document loaded");
            let go = document.get_element_by_id("go").unwrap();
            let stop = document.get_element_by_id("stop").unwrap();
            let allowed = handle.click(go, timeout).unwrap();
            let blocked = handle.click(stop, timeout).unwrap();
            let text = handle.evaluate("document.getElementById('out').textContent", timeout);
            let failure = handle.evaluate("throw new Error('nope')", timeout);
            (startup_error, allowed, blocked, text, failure)
        })
        .join()
        .unwrap();

        assert!(startup_error.is_some_and(|error| error.contains("late")));
        assert!(allowed, "no listener prevented the button's default action");
        assert!(!blocked, "the link's listener called preventDefault()");
        assert_eq!(text, Ok("Clicked".to_owned()));
        assert!(failure.is_err_and(|error| error.contains("nope")));
        // The click's DOM change reached the shell for layout.
        assert!(
            relayed
                .try_iter()
                .any(|dom: html::HTMLDocument| dom.inner_html().contains("Clicked"))
        );
    }

    #[test]
    fn page_handle_without_a_document_reports_it() {
        let handle = PageEvents::new().handle();
        let timeout = Duration::from_secs(5);
        assert_eq!(handle.document(timeout), Ok(None));
        assert_eq!(handle.settle(timeout), Ok(None));
        assert!(
            handle
                .evaluate("1", timeout)
                .is_err_and(|error| error.contains("no document"))
        );
    }

    #[test]
    fn clicking_the_welcome_oak_toggle_relays_the_changed_dom() {
        let page = browser::welcome_page();
        let (width, height) = (1280, 800);
        let layout = PageLayout::new(&page, width, height);
        let parsed = html::parse_raw_html(&page.html);
        let blue = parsed
            .get_element_by_id("pick-blue")
            .expect("welcome page has #pick-blue");
        fn find(layout_box: &layout::LayoutBox, node: NodeID) -> Option<layout::Rect> {
            if layout_box.node == Some(node) {
                return Some(layout_box.rect);
            }
            let in_lines = layout_box.lines.iter().flat_map(|line| &line.fragments);
            let atomics = in_lines.filter_map(|fragment| match fragment {
                layout::LineFragment::Atomic(atomic) => Some(atomic),
                _ => None,
            });
            layout_box
                .children
                .iter()
                .chain(atomics)
                .find_map(|child| find(child, node))
        }
        // Find a point in the top bar that hits the toggle or its text.
        let on_blue = |node: NodeID| {
            node == blue || parsed.get_node(node).and_then(|node| node.get_parent()) == Some(blue)
        };
        let target = (0..60)
            .flat_map(|y| (0..width).step_by(4).map(move |x| (x as f32, y as f32)))
            .find_map(|(x, y)| layout.hit_test(x, y, 0.0).filter(|node| on_blue(*node)));
        assert!(
            target.is_some(),
            "#pick-blue should be hit-testable in the top bar"
        );

        let (changed_tx, changed_rx) = mpsc::channel();
        let events = PageEvents::new();
        events.watch_dom(Arc::new(move |dom, _| {
            let _ = changed_tx.send(dom);
        }));
        events.load(&page, test_alert_sink(), test_runtime(), 1.0);
        events.click(target);

        let dom = changed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the toggle click should change the DOM");
        let root = dom.get_element_by_id("page").expect("#page");
        let class = match dom.get_node(root).map(|node| node.get_kind()) {
            Some(NodeKind::Element(element)) => element
                .get_attributes()
                .iter()
                .find(|attribute| attribute.get_name() == "class")
                .map(|attribute| attribute.get_value().clone()),
            _ => None,
        };
        assert_eq!(class.as_deref(), Some("page tree-blue"));

        // Laying out the relayed DOM shows the blue oak instead of the green.
        let blue_oak = layout_with_live(&page, &dom, width, height);
        let oak = |document: &html::HTMLDocument, class: &str| {
            document
                .get_nodes()
                .iter()
                .position(|node| {
                    matches!(node.get_kind(), NodeKind::Element(element)
                    if element.get_name() == "svg"
                        && element.get_attributes().iter().any(|attribute| {
                            attribute.get_name() == "class"
                                && attribute.get_value().split(' ').any(|token| token == class)
                        }))
                })
                .map(NodeID::new)
                .expect("oak svg")
        };
        assert!(find(&layout.tree.root, oak(&dom, "oak-green")).is_some());
        assert!(find(&layout.tree.root, oak(&dom, "oak-blue")).is_none());
        assert!(find(&blue_oak.tree.root, oak(&dom, "oak-blue")).is_some());
        assert!(find(&blue_oak.tree.root, oak(&dom, "oak-green")).is_none());
    }

    #[test]
    fn typing_into_a_page_field_relays_its_value_and_moves_the_caret() {
        let page = Page {
            url: "https://example.test/".into(),
            html: "<body style='margin:0'><input id='q' style='width:200px'></body>".into(),
            stylesheets: Vec::new(),
            scripts: Vec::new(),
            resources: Default::default(),
        };
        let field = html::parse_raw_html(&page.html)
            .get_element_by_id("q")
            .expect("#q");
        let (dom_tx, dom_rx) = mpsc::channel();
        let (focus_tx, focus_rx) = mpsc::channel();
        let events = PageEvents::new();
        events.watch_dom(Arc::new(move |dom, _| {
            let _ = dom_tx.send(dom);
        }));
        events.watch_focus(Arc::new(move |focus| {
            let _ = focus_tx.send(focus);
        }));
        events.load(&page, test_alert_sink(), test_runtime(), 1.0);
        events.pointer_down(Some(field));
        for key in ["h", "i"] {
            let outcome = events.key(browser::KeyInput::new(key));
            assert!(outcome.allowed && outcome.handled, "{key}");
        }
        let focus = events.focus();
        assert_eq!(focus.node, Some(field));
        let state = focus.text.expect("the field is a text control");
        assert_eq!(
            (state.value.as_str(), state.selection.clone()),
            ("hi", 2..2)
        );
        assert!(
            std::iter::from_fn(|| focus_rx.recv_timeout(Duration::from_secs(5)).ok())
                .any(|focus| focus.node == Some(field)),
            "focus changes are relayed"
        );

        let dom = std::iter::from_fn(|| dom_rx.recv_timeout(Duration::from_secs(5)).ok())
            .find(|dom| {
                matches!(dom.get_node(field).map(|node| node.get_kind()),
                    Some(NodeKind::Element(element))
                        if element.get_attribute("value".into())
                            .is_some_and(|value| value.get_value() == "hi"))
            })
            .expect("the typed value is relayed for layout");
        let layout = layout_with_live(&page, &dom, 400, 100);
        let typed = layout.text_control_overlay(&state).expect("laid out");
        let empty = layout
            .text_control_overlay(&browser::TextControlState {
                value: String::new(),
                selection: 0..0,
                ..state.clone()
            })
            .expect("laid out");
        assert!(
            typed.caret.x > empty.caret.x + 2.0,
            "the caret follows the typed text: {typed:?} vs {empty:?}"
        );
        assert!(typed.clip.contains(typed.caret.x, typed.caret.y + 1.0));
    }

    #[test]
    fn long_field_values_scroll_to_keep_the_caret_visible() {
        // Ten pixels per character in a 52-pixel-wide field.
        let measure = |text: &str| Some((text.chars().count() as f32 * 10.0, 52.0));
        let state = |value: &str, caret: usize| browser::TextControlState {
            node: NodeID::new(1),
            value: value.into(),
            selection: caret..caret,
            backward: false,
            multiline: false,
            password: false,
        };
        assert_eq!(control_scroll_offset(&state("abc", 3), 0, measure), 0);
        assert_eq!(control_scroll_offset(&state("abcdefgh", 8), 0, measure), 3);
        // Moving the caret left of the visible text scrolls back to it.
        assert_eq!(control_scroll_offset(&state("abcdefgh", 1), 3, measure), 1);
        // Deleting text scrolls back once everything fits again.
        assert_eq!(control_scroll_offset(&state("abcd", 4), 3, measure), 0);
        let scrolled = scrolled_control_state(&state("abcdefgh", 8), 3);
        assert_eq!(
            (scrolled.value.as_str(), scrolled.selection),
            ("defgh", 5..5)
        );
    }

    fn layout_with_live(
        page: &Page,
        live: &html::HTMLDocument,
        width: u32,
        height: u32,
    ) -> PageLayout {
        PageLayout::new_with_document_state_at(
            page,
            Some(live),
            width,
            height,
            css::SelectorState::default(),
            Duration::ZERO,
        )
    }

    #[test]
    fn tiny_and_empty_pages_are_safe() {
        let page = browser::welcome_page();
        let layout = PageLayout::for_device(&page, 0, 10, 1.0);
        assert!(render_page(&layout, 0, 10, 1.0, 0.0).is_none());
        for (width, height) in [(1, 1), (3, 48), (17, 70)] {
            let layout = PageLayout::for_device(&page, width, height, 2.0);
            let max_scroll = layout.max_scroll();
            for scroll_y in [0.0, max_scroll / 2.0, max_scroll] {
                assert!(render_page(&layout, width, height, 2.0, scroll_y).is_some());
            }
        }
    }

    #[test]
    fn img_files_and_inline_svg_are_laid_out_and_painted() {
        let red_square = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20">
            <rect width="20" height="20" fill="red"/></svg>"#;
        let page = Page {
            url: "https://example.test/".into(),
            html: "<body><img src=\"square.svg\"><img src=\"broken.png\" alt=\"\">\
                   <svg width=\"10\" height=\"10\" viewBox=\"0 0 1 1\">\
                   <rect width=\"1\" height=\"1\" fill=\"blue\"></rect></svg></body>"
                .into(),
            stylesheets: vec!["body { margin: 0 } img, svg { display: block }".into()],
            scripts: Vec::new(),
            resources: browser::PageResources {
                document_policy: None,
                images: vec![
                    browser::ImageResource {
                        src: "square.svg".into(),
                        url: "https://example.test/square.svg".into(),
                        bytes: red_square.as_bytes().into(),
                    },
                    browser::ImageResource {
                        src: "broken.png".into(),
                        url: "https://example.test/broken.png".into(),
                        bytes: b"not an image"[..].into(),
                    },
                ]
                .into(),
                ..Default::default()
            },
        };
        let mut layout = PageLayout::new(&page, 40, 40);
        assert!(
            layout
                .take_timeline()
                .iter()
                .any(|event| event.label == "Decode images")
        );
        // A second layout of the same page reuses the decoded pictures.
        assert!(Arc::ptr_eq(&decoded_images(&page), &decoded_images(&page)));
        let frame = compose_frame(&layout, 40, 40, 1.0, 0.0);
        let pixel = |x: u32, y: u32| {
            let offset = ((y * frame.width + x) * 4) as usize;
            frame.pixels[offset..offset + 4].to_vec()
        };
        // The 20px image, then the broken image (no height), then the
        // 10px inline SVG directly below.
        assert_eq!(pixel(10, 10), [255, 0, 0, 255]);
        assert_eq!(pixel(5, 25), [0, 0, 255, 255]);
        assert_eq!(pixel(15, 25), [255, 255, 255, 255]);
        assert_eq!(pixel(30, 10), [255, 255, 255, 255]);
    }

    #[test]
    fn web_fonts_from_font_face_are_used_for_matching_text() {
        let Some(data) = [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "C:/Windows/Fonts/arial.ttf",
            "/System/Library/Fonts/Supplemental/Arial.ttf",
        ]
        .into_iter()
        .find_map(|path| std::fs::read(path).ok()) else {
            return;
        };
        let font = |family: &str, bytes: &[u8]| browser::FontResource {
            family: family.into(),
            weight: (400, 400),
            italic: false,
            url: format!("https://example.test/{family}.ttf"),
            bytes: bytes.into(),
        };
        let page = Page {
            url: "https://example.test/".into(),
            html: "<body><p id=\"web\">Web font</p><p id=\"bad\">Broken</p></body>".into(),
            stylesheets: vec![
                "body { margin: 0 } #web { font-family: 'Web' } #bad { font-family: Bad }".into(),
            ],
            scripts: Vec::new(),
            resources: browser::PageResources {
                document_policy: None,
                fonts: vec![font("Web", &data), font("Bad", b"not a font")].into(),
                ..Default::default()
            },
        };
        let layout = PageLayout::new(&page, 200, 100);
        let fonts: Vec<_> = layout
            .find_fragments()
            .into_iter()
            .map(|(text, _, _)| (text.text.clone(), text.font))
            .collect();
        assert_eq!(
            fonts,
            [
                ("Web font".to_owned(), layout::FontId(1)),
                ("Broken".to_owned(), layout::FontId::DEFAULT),
            ],
            "the unparsable font is skipped, so its text uses the default"
        );
        let frame = compose_frame(&layout, 200, 100, 1.0, 0.0);
        assert!(
            frame
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[0] < 128)
        );
    }

    fn long_page() -> Page {
        Page {
            url: String::new(),
            html: "<body><div id=\"top\"></div><div id=\"bottom\"></div></body>".into(),
            stylesheets: vec![
                "body { margin: 0 } div { height: 300px } \
                 #top { background-color: red } #bottom { background-color: blue }"
                    .into(),
            ],
            scripts: Vec::new(),
            resources: Default::default(),
        }
    }

    #[test]
    fn scrolling_shows_lower_content_and_shifts_hit_testing() {
        let page = long_page();
        let layout = PageLayout::new(&page, 160, 120);
        assert_eq!(layout.css_size(), (160, 120));
        assert_eq!(layout.max_scroll(), 600.0 - 120.0);

        let pixel = |pixmap: &Pixmap, x: u32, y: u32| {
            let offset = (y * pixmap.width() + x) as usize * 4;
            pixmap.data()[offset..offset + 4].to_vec()
        };
        let top = render_page(&layout, 160, 120, 1.0, 0.0).unwrap();
        assert_eq!(pixel(&top, 10, 60), [255, 0, 0, 255]);
        let scrolled = render_page(&layout, 160, 120, 1.0, 400.0).unwrap();
        assert_eq!(pixel(&scrolled, 10, 60), [0, 0, 255, 255]);

        let document = html::parse_raw_html(&page.html);
        let bottom = document.get_element_by_id("bottom").unwrap();
        let top_node = document.get_element_by_id("top").unwrap();
        assert_eq!(layout.hit_test(10.0, 60.0, 0.0), Some(top_node));
        assert_eq!(layout.hit_test(10.0, 60.0, 400.0), Some(bottom));
    }

    #[test]
    fn cached_band_scrolling_matches_direct_rendering() {
        let Some(font) = OutlineFont::load_first([
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/Library/Fonts/Arial.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
        ]) else {
            return;
        };
        let mut layout = PageLayout::new(&long_page(), 160, 120);
        layout.fonts = FontCollection::new(Some(font));
        // Steps stay inside the first band, then leave it and re-rasterize.
        for scroll in [0.0, 1.0, 30.0, 59.0, 400.0, 401.0, 380.0, 480.0, 0.0] {
            let cached = render_page(&layout, 160, 120, 1.0, scroll).unwrap();
            assert!(
                layout.band.borrow().is_some(),
                "the cached path was not used"
            );
            let mut direct = Pixmap::new(160, 120).unwrap();
            let frame = compose_frame(&layout, 160, 120, 1.0, scroll);
            for (target, source) in direct
                .data_mut()
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(frame.pixels.as_chunks::<4>().0)
            {
                let alpha = u32::from(source[3]);
                for c in 0..3 {
                    target[c] = ((u32::from(source[c]) * alpha + 255 * (255 - alpha)) / 255) as u8;
                }
                target[3] = 255;
            }
            draw_scrollbar(&mut direct, &layout, 1.0, scroll);
            assert_eq!(cached.data(), direct.data(), "scroll {scroll}");
        }
    }

    #[test]
    fn the_scrollbar_thumb_appears_only_on_scrollable_pages_and_tracks_position() {
        // Darkened pixels in the rightmost columns are the overlay thumb.
        let thumb_rows = |pixmap: &Pixmap| -> Vec<u32> {
            (0..pixmap.height())
                .filter(|y| {
                    let offset = (y * pixmap.width() + pixmap.width() - 6) as usize * 4;
                    pixmap.data()[offset] < 200
                })
                .collect()
        };
        let short = Page {
            url: String::new(),
            html: "<body>short</body>".into(),
            stylesheets: Vec::new(),
            scripts: Vec::new(),
            resources: Default::default(),
        };
        let layout = PageLayout::new(&short, 160, 120);
        assert_eq!(layout.max_scroll(), 0.0);
        assert!(thumb_rows(&render_page(&layout, 160, 120, 1.0, 0.0).unwrap()).is_empty());

        let mut page = long_page();
        page.stylesheets = vec!["body { margin: 0 } div { height: 300px }".into()];
        let layout = PageLayout::new(&page, 160, 120);
        let at_top = thumb_rows(&render_page(&layout, 160, 120, 1.0, 0.0).unwrap());
        let at_end = thumb_rows(&render_page(&layout, 160, 120, 1.0, 480.0).unwrap());
        assert!(!at_top.is_empty() && !at_end.is_empty());
        assert!(at_top[0] < 10, "thumb starts at the top: {at_top:?}");
        assert!(
            *at_end.last().unwrap() > 110,
            "thumb ends at the bottom: {at_end:?}"
        );
    }

    #[test]
    fn rendered_page_scripts_use_the_alert_sink() {
        #[derive(Default)]
        struct TestAlert(std::sync::Mutex<Vec<String>>);

        impl AlertSink for TestAlert {
            fn alert(&self, message: &str) {
                self.0.lock().unwrap().push(message.to_owned());
            }
        }

        let alert = Arc::new(TestAlert::default());
        let page = Page {
            url: String::new(),
            html: "<main><script src=\"script.js\"></script></main>".into(),
            stylesheets: Vec::new(),
            scripts: vec!["alert('rendered page')".into()],
            resources: Default::default(),
        };

        let runtime = test_runtime();
        let mut scripts_evaluated = false;
        render_document(
            &page,
            160,
            120,
            1.0,
            alert.clone(),
            &runtime,
            &mut scripts_evaluated,
        );

        assert_eq!(alert.0.lock().unwrap().as_slice(), ["rendered page"]);
    }

    #[test]
    fn welcome_page_alert_still_paints() {
        #[derive(Default)]
        struct Recording(std::sync::Mutex<Vec<String>>);

        impl AlertSink for Recording {
            fn alert(&self, message: &str) {
                self.0.lock().unwrap().push(message.to_owned());
            }
        }

        let welcome = browser::welcome_page();
        let page = Page {
            url: welcome.url,
            html: welcome.html,
            stylesheets: welcome.stylesheets,
            scripts: vec!["alert('Hello from script.js')".into()],
            resources: Default::default(),
        };
        let alert = Arc::new(Recording::default());
        let runtime = test_runtime();
        let mut scripts_evaluated = false;
        let frame = render_demo(
            &page,
            160,
            120,
            1.0,
            alert.clone(),
            &runtime,
            &mut scripts_evaluated,
        );

        assert!(scripts_evaluated);
        assert_eq!(alert.0.lock().unwrap().as_slice(), ["Hello from script.js"]);
        assert_eq!((frame.width, frame.height), (160, 120));
        let inside_bar = (10 * 160 + 10) * 4;
        assert_eq!(
            &frame.pixels[inside_bar..inside_bar + 4],
            &welcome_color(&page, ".topbar", "background-color")
        );
    }

    #[test]
    fn page_pixels_follow_html_text_and_css_colors() {
        let runtime = test_runtime();
        let mut scripts_evaluated = true;
        let mut page = Page {
            url: String::new(),
            html: "<main>Hello</main>".into(),
            stylesheets: vec!["main { background-color: #abc; color: red; }".into()],
            scripts: Vec::new(),
            resources: Default::default(),
        };
        let first = render_document(
            &page,
            160,
            120,
            1.0,
            test_alert_sink(),
            &runtime,
            &mut scripts_evaluated,
        );
        assert_eq!(&first.pixels[..4], &[170, 187, 204, 255]);
        assert!(
            first
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .any(|p| p == [255, 0, 0, 255])
        );

        page.html = "<main>World</main>".into();
        let changed_text = render_document(
            &page,
            160,
            120,
            1.0,
            test_alert_sink(),
            &runtime,
            &mut scripts_evaluated,
        );
        assert_ne!(first.pixels, changed_text.pixels);

        page.stylesheets = vec!["main { background-color: rgb(18, 52, 86); color: #abc; }".into()];
        let changed_css = render_document(
            &page,
            160,
            120,
            1.0,
            test_alert_sink(),
            &runtime,
            &mut scripts_evaluated,
        );
        assert_eq!(&changed_css.pixels[..4], &[18, 52, 86, 255]);
        assert!(
            changed_css
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .any(|p| p == [170, 187, 204, 255])
        );
    }

    #[test]
    fn user_agent_canvas_and_text_colors_reach_the_frame() {
        let runtime = test_runtime();
        let mut scripts_evaluated = true;
        let mut page = Page {
            url: String::new(),
            html: "<html><body><main>Hi</main></body></html>".into(),
            stylesheets: Vec::new(),
            scripts: Vec::new(),
            resources: Default::default(),
        };
        let frame = render_document(
            &page,
            160,
            120,
            1.0,
            test_alert_sink(),
            &runtime,
            &mut scripts_evaluated,
        );
        assert_eq!(&frame.pixels[..4], &[255, 255, 255, 255]);
        assert!(
            frame
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .any(|p| p == [0, 0, 0, 255])
        );

        page.stylesheets = vec!["html { background-color: #123456; color: red; }".into()];
        let frame = render_document(
            &page,
            160,
            120,
            1.0,
            test_alert_sink(),
            &runtime,
            &mut scripts_evaluated,
        );
        assert_eq!(&frame.pixels[..4], &[18, 52, 86, 255]);
        assert!(
            frame
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .any(|p| p == [255, 0, 0, 255])
        );
    }
    #[test]
    fn find_highlights_use_each_fragments_web_font_after_animation_and_reflow() {
        let Some(bytes) = [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "C:/Windows/Fonts/arial.ttf",
            "/System/Library/Fonts/Supplemental/Arial.ttf",
        ]
        .into_iter()
        .find_map(|path| std::fs::read(path).ok()) else {
            return;
        };
        let page = Page {
            url: "https://font.test/".into(),
            html: "<body><div id='spacer'></div><p><span class='web'>Wi</span><span>Wi</span></p></body>".into(),
            stylesheets: vec!["body, p { margin: 0 } .web { font-family: Web } @keyframes grow { from { height: 0px } to { height: 40px } } #spacer { animation: grow 1s linear forwards }".into()],
            scripts: vec![],
            resources: browser::PageResources {
                document_policy: None,
                fonts: vec![browser::FontResource { family: "Web".into(), weight: (400,400), italic: false,
                    url: "https://font.test/web.ttf".into(), bytes: bytes.into() }].into(),
                ..Default::default()
            },
        };
        let mut find = crate::find_in_page::FindInPage::default();
        find.insert("iW");
        for (width, elapsed) in [(320, Duration::ZERO), (180, Duration::from_millis(500))] {
            let mut layout = PageLayout::new_at(&page, width, 100, elapsed);
            layout.animate(elapsed);
            find.replace_runs(layout.find_text());
            assert_eq!(find.count(), "1/1");
            let fragments = layout.find_fragments();
            assert_eq!(fragments[0].0.font, layout::FontId(1));
            assert_eq!(fragments[1].0.font, layout::FontId::DEFAULT);
            let ranges = find.highlight_ranges(false);
            assert_eq!(ranges.len(), 2);
            let backgrounds = layout.text_backgrounds(Some(&find), false);
            for (range, _) in ranges {
                let fragment = fragments[range.run].0;
                let rect = backgrounds[&(fragment as *const layout::TextFragment)][0].rect;
                assert_eq!(
                    rect.x,
                    fragment.rect.x
                        + layout.fonts.font_text_width(
                            fragment.font,
                            &fragment.text[..range.bytes.start],
                            fragment.font_size
                        )
                );
                assert_eq!(
                    rect.width,
                    layout.fonts.font_text_width(
                        fragment.font,
                        &fragment.text[range.bytes],
                        fragment.font_size
                    )
                );
                assert_eq!(rect.y, fragment.rect.y);
                if elapsed > Duration::ZERO {
                    assert!(rect.y >= 20.0);
                }
            }
            for scale in [1.0, 1.5, 2.0] {
                assert!(
                    render_page_with_find(
                        &layout,
                        (width as f64 * scale) as u32,
                        (100.0 * scale) as u32,
                        scale,
                        0.0,
                        Some(&find),
                        false
                    )
                    .is_some()
                );
            }
        }
    }

    /// A page whose `#box` switches its `class` from `off` to `on` when clicked.
    fn toggling_page() -> Page {
        Page {
            url: "https://example.test/".into(),
            html: "<div id=\"box\" class=\"off\">Hi</div>".into(),
            stylesheets: vec![".on { display: none; }".into()],
            scripts: vec![
                "const box = document.getElementById('box');\n\
                 box.addEventListener('click', () => { box.setAttribute('class', 'on'); });"
                    .into(),
            ],
            resources: Default::default(),
        }
    }

    fn box_class(document: &html::HTMLDocument) -> Option<String> {
        let node = document.get_element_by_id("box")?;
        match document.get_node(node)?.get_kind() {
            NodeKind::Element(element) => element
                .get_attributes()
                .iter()
                .find(|attribute| attribute.get_name() == "class")
                .map(|attribute| attribute.get_value().clone()),
            _ => None,
        }
    }

    #[test]
    fn script_failure_keeps_the_session_and_relays_later_dom_changes_for_layout() {
        let (changed_tx, changed_rx) = mpsc::channel();
        let events = PageEvents::new();
        let page = Page {
            url: "https://example.test/".into(),
            html: "<div id=\"box\" class=\"off\">Sign In</div>".into(),
            stylesheets: vec![".off { display: none; } .on { display: block; width: 80px; height: 30px; }".into()],
            scripts: vec![
                "throw 'earlier script';".into(),
                "(function () { var box = document.getElementById('box'); \
                 box.setAttribute('class', 'on'); \
                 box.addEventListener('click', function () { box.setAttribute('class', 'off'); }); })();".into(),
            ],
            resources: Default::default(),
        };
        events.watch_dom(Arc::new(move |dom, _| {
            let _ = changed_tx.send(dom);
        }));
        events.load(&page, test_alert_sink(), test_runtime(), 1.0);
        let dom = changed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("later script should reveal the form");
        assert_eq!(box_class(&dom).as_deref(), Some("on"));
        let layout = layout_with_live(&page, &dom, 200, 100);
        let rect = rect_for_class(&layout, "on").expect("revealed form should be laid out");
        assert_eq!((rect.width, rect.height), (80.0, 30.0));
        assert_eq!(
            events.settled_script_error(Duration::from_secs(5))(),
            Some("Uncaught earlier script".into())
        );

        events.click(dom.get_element_by_id("box"));
        let clicked = changed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("surviving session should handle clicks");
        assert_eq!(box_class(&clicked).as_deref(), Some("off"));
    }

    #[test]
    fn click_listener_dom_changes_reach_the_dom_watcher_once() {
        let (changed_tx, changed_rx) = mpsc::channel();
        let events = PageEvents::new();
        let page = toggling_page();
        events.watch_dom(Arc::new(move |dom, _| {
            let _ = changed_tx.send(dom);
        }));
        events.load_with_viewport(
            &page,
            Arc::new(NoopConsole),
            test_alert_sink(),
            test_runtime(),
            1.0,
            None,
            Arc::new(|_, _| {}),
            None,
        );
        // Answering a snapshot means every earlier command was handled.
        events.snapshot_html().expect("session should answer");
        assert!(
            changed_rx.try_recv().is_err(),
            "loading without script changes reports nothing"
        );

        let target = html::parse_raw_html(&page.html)
            .get_element_by_id("box")
            .expect("#box");
        events.click(Some(target));
        let dom = changed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the click's DOM change should be reported");
        assert_eq!(box_class(&dom).as_deref(), Some("on"));

        // The class is already `on`, so a second click changes nothing.
        events.click(Some(target));
        events.snapshot_html().expect("session should answer");
        assert!(changed_rx.try_recv().is_err());
    }

    #[test]
    fn style_sheet_media_changed_by_a_script_reaches_the_layout() {
        let (changed_tx, changed_rx) = mpsc::channel();
        let events = PageEvents::new();
        let hidden = ".x { display: none }";
        let shown = ".x { display: block; width: 80px; height: 30px }";
        let page = Page {
            url: "https://example.test/".into(),
            html: format!(
                "<html><head><style>{hidden}</style><style id=s media=print>{shown}</style>\
                 </head><body><div class=x>Gmail</div>\
                 <script>document.getElementById('s').media = 'all';</script></body></html>"
            ),
            stylesheets: vec![hidden.into(), format!("@media print {{\n{shown}\n}}")],
            scripts: vec!["document.getElementById('s').media = 'all';".into()],
            resources: browser::PageResources {
                stylesheet_elements: Some(Arc::from([])),
                ..Default::default()
            },
        };
        events.watch_dom(Arc::new(move |dom, sheets| {
            let _ = changed_tx.send((dom, sheets));
        }));
        events.load(&page, test_alert_sink(), test_runtime(), 1.0);
        let (dom, sheets) = changed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the media change should be reported");
        let sheets = sheets.expect("loaded pages report their live style sheets");
        assert_eq!(&sheets[..], [hidden, shown]);

        let state = css::SelectorState::default();
        let before = PageLayout::new_with_document_state_at(
            &page,
            Some(&dom),
            200,
            100,
            state,
            Duration::ZERO,
        );
        assert!(rect_for_class(&before, "x").is_none_or(|rect| rect.width == 0.0));
        let after = PageLayout::new_with_media(
            &page,
            Some(&dom),
            Some(&sheets),
            (200, 100),
            PageMedia::default(),
            state,
            Duration::ZERO,
        );
        let rect = rect_for_class(&after, "x").expect("the print sheet now applies");
        assert_eq!((rect.width, rect.height), (80.0, 30.0));
    }

    #[test]
    fn layout_uses_the_live_document_when_given() {
        let page = toggling_page();
        let parsed = html::parse_raw_html(&page.html);
        let target = parsed.get_element_by_id("box").expect("#box");
        let state = css::SelectorState::default();
        let original =
            PageLayout::new_with_document_state_at(&page, None, 200, 100, state, Duration::ZERO);
        assert!(original.hit_test(10.0, 12.0, 0.0).is_some());

        let mut live = parsed.clone();
        live.set_attribute(target, "class", "on")
            .expect("set class");
        let changed = PageLayout::new_with_document_state_at(
            &page,
            Some(&live),
            200,
            100,
            state,
            Duration::ZERO,
        );
        // `.on { display: none }` removed the only box from the live layout.
        assert_eq!(changed.hit_test(10.0, 12.0, 0.0), None);
    }
    fn interaction_page(css: &str) -> PageLayout {
        PageLayout::new(&Page {
            url: "https://selection.test/".into(),
            html: "<html><body><div id='a'>select me <span>child</span></div><div id='b'>exclude</div></body></html>".into(),
            stylesheets: vec![format!("body {{margin:0}} {css}")],
            scripts: Vec::new(), resources: Default::default(),
        }, 300, 200)
    }

    #[test]
    fn page_selection_highlights_copies_and_respects_both_user_select_names() {
        for property in ["user-select", "-webkit-user-select"] {
            let layout = interaction_page(&format!("#b {{{property}:none}}"));
            let runs = layout.find_fragments();
            let first = runs[0].0;
            let last = runs.last().unwrap().0;
            layout.set_selection(Some((
                (first.rect.x, first.rect.y + 1.0),
                (last.rect.right(), last.rect.y + 1.0),
            )));
            assert!(layout.selected_text().contains("select me"));
            assert!(layout.selected_text().contains("child"));
            assert!(!layout.selected_text().contains("exclude"));
            assert!(!layout.text_backgrounds(None, false).is_empty());
            layout.set_selection(Some((
                (last.rect.x + 1.0, last.rect.y + 1.0),
                (last.rect.right(), last.rect.y + 1.0),
            )));
            assert!(layout.selected_text().is_empty());
        }
    }

    #[test]
    fn select_all_expands_a_click_to_descendant_text() {
        let layout = interaction_page("#a {user-select:all}");
        let first = layout.find_fragments()[0].0;
        let point = (first.rect.x + 1.0, first.rect.y + 1.0);
        layout.set_selection(Some((point, point)));
        assert!(layout.selected_text().contains("select me"));
        assert!(layout.selected_text().contains("child"));
        assert!(!layout.selected_text().contains("exclude"));
    }

    #[test]
    fn css_cursor_inherits_and_hidden_text_does_not_override_it() {
        let layout = interaction_page(
            "#a {cursor:crosshair} span {cursor:pointer} #b {visibility:hidden;cursor:wait}",
        );
        let runs = layout.find_fragments();
        let first = runs[0].0;
        assert_eq!(
            layout.cursor_at(first.rect.x + 1.0, first.rect.y + 1.0),
            "crosshair"
        );
        let child = runs.iter().find(|(t, _, _)| t.text == "child").unwrap().0;
        assert_eq!(
            layout.cursor_at(child.rect.x + 1.0, child.rect.y + 1.0),
            "pointer"
        );
        let hidden = runs.last().unwrap().0;
        assert_ne!(
            layout.cursor_at(hidden.rect.x + 1.0, hidden.rect.y + 1.0),
            "wait"
        );
    }
}
