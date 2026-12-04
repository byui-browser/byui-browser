//! Shared software-painted tab strip, with bounded paging for many tabs.

use crate::toolbar;
use ab_glyph::FontVec;
use chrome::TabId;
use std::time::{Duration, Instant};
use tiny_skia::{Paint, PathBuilder, Pixmap, Rect, Transform};
use unicode_segmentation::UnicodeSegmentation;

/// Logical height of the tab strip row above the address toolbar: the
/// 28-pixel tabs centered on [`ROW_CENTER`] plus a 2-pixel gap below.
pub(crate) const HEIGHT: f64 = ROW_CENTER as f64 + 16.0;
/// Logical distance from the window's top edge to the tabs' vertical center.
///
/// Platforms whose window buttons overlap the tab strip (macOS's traffic
/// lights) center those buttons on this line too, so tabs and window
/// controls sit level with a little room above, like Brave and Chrome.
pub const ROW_CENTER: f32 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Select(TabId),
    Close(TabId),
    New,
    Previous,
    Next,
}

/// Reads the macOS accessibility setting at startup. Other desktops may opt
/// out through BYUI_BROWSER_REDUCED_MOTION=1 until native queries are exposed.
pub(crate) fn reduced_motion() -> bool {
    std::env::var_os("BYUI_BROWSER_REDUCED_MOTION").is_some_and(|v| v == "1")
        || system_reduced_motion()
}

#[cfg(target_os = "macos")]
fn system_reduced_motion() -> bool {
    std::process::Command::new("defaults")
        .args(["read", "com.apple.universalaccess", "reduceMotion"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| String::from_utf8_lossy(&output.stdout).trim() == "1")
}

#[cfg(not(target_os = "macos"))]
fn system_reduced_motion() -> bool {
    false
}

/// One left-button gesture, measured in logical window pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Drag {
    pub id: TabId,
    origin: (f64, f64),
    cursor: (f64, f64),
    initial_offset: f32,
    pub moving: bool,
    pub target: Option<(usize, f32)>,
}

impl Drag {
    pub fn new(action: Option<Action>, cursor: Option<(f64, f64)>) -> Option<Self> {
        let Action::Select(id) = action? else {
            return None;
        };
        Some(Self {
            id,
            origin: cursor?,
            cursor: cursor?,
            initial_offset: 0.0,
            moving: false,
            target: None,
        })
    }

    pub fn anchor(&mut self, base: &Strip, visual: &Strip) {
        let x = |strip: &Strip| {
            strip
                .positions()
                .into_iter()
                .find(|(id, _)| *id == self.id)
                .map(|(_, x)| x)
        };
        if let (Some(base), Some(visual)) = (x(base), x(visual)) {
            self.initial_offset = visual - base;
        }
    }

    pub fn update(&mut self, strip: &Strip, cursor: Option<(f64, f64)>) {
        if let Some((x, y)) = cursor {
            self.cursor = (x, y);
            self.moving |= (x - self.origin.0).hypot(y - self.origin.1) >= 6.0;
        }
        self.target = if self.moving {
            strip.drop_target(self.id, cursor)
        } else {
            None
        };
    }
}

/// Positions interpolate by stable ID; the underlying manager stays unchanged.
pub(crate) struct Motion {
    positions: Vec<(TabId, f32, f32)>,
    started: Instant,
    floating: Option<TabId>,
    lift: f32,
}

const SLIDE_TIME: Duration = Duration::from_millis(150);

impl Motion {
    pub fn new(from: &Strip, to: &Strip, now: Instant) -> Self {
        Self {
            positions: to
                .positions()
                .into_iter()
                .map(|(id, x)| {
                    let old = from
                        .positions()
                        .into_iter()
                        .find(|(old, _)| *old == id)
                        .map_or(x, |(_, x)| x);
                    (id, old, x)
                })
                .collect(),
            started: now,
            floating: from.floating,
            lift: from
                .floating
                .and_then(|id| {
                    let top = |strip: &Strip| {
                        strip
                            .regions
                            .iter()
                            .find(|(a, _)| *a == Action::Select(id))
                            .map(|(_, r)| r.y())
                    };
                    Some(top(to)? - top(from)?)
                })
                .unwrap_or(0.0),
        }
    }

    pub fn running(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) < SLIDE_TIME
            && (self.lift.abs() > 0.01
                || self
                    .positions
                    .iter()
                    .any(|(_, from, to)| (from - to).abs() > 0.01))
    }

    pub fn matches(&self, target: &Strip, ignored: TabId) -> bool {
        target
            .positions()
            .into_iter()
            .filter(|(id, _)| *id != ignored)
            .all(|(id, x)| {
                self.positions
                    .iter()
                    .any(|(old, _, to)| *old == id && (*to - x).abs() < 0.01)
            })
    }

    fn apply(&self, strip: &mut Strip, now: Instant) {
        let t = (now.saturating_duration_since(self.started).as_secs_f32()
            / SLIDE_TIME.as_secs_f32())
        .clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        for &(id, from, to) in &self.positions {
            let lift = if self.floating == Some(id) {
                self.lift * (1.0 - eased)
            } else {
                0.0
            };
            strip.place(id, from + (to - from) * eased, lift);
        }
    }
}

#[derive(Clone)]
pub(crate) struct Strip {
    pub regions: Vec<(Action, Rect)>,
    pub start: usize,
    pub visible: usize,
    pub hovered: Option<Action>,
    pub pressed: Option<Action>,
    floating: Option<TabId>,
}

impl Strip {
    pub fn new(width: f32, ids: &[TabId], offset: usize, inset: f32) -> Self {
        let inset = inset.max(0.0);
        let available = (width - inset - 52.0).max(1.0);
        let overflow = ids.len() as f32 * 96.0 > available;
        let left = inset + if overflow { 76.0 } else { 8.0 };
        let capacity = (((width - left - 44.0) / 96.0).floor() as usize).max(1);
        let start = offset.min(ids.len().saturating_sub(capacity));
        let visible = capacity.min(ids.len().saturating_sub(start));
        let tab_width = ((width - left - 44.0) / (visible.max(1) as f32)).clamp(1.0, 200.0);
        // Top of each 32-pixel tab slot; tabs are 28 tall, 2 below the slot top.
        let y = ROW_CENTER - 16.0;
        let mut regions = Vec::new();
        if overflow {
            regions.push((
                Action::Previous,
                Rect::from_xywh(inset + 8.0, y + 2.0, 28.0, 28.0).unwrap(),
            ));
            regions.push((
                Action::Next,
                Rect::from_xywh(inset + 40.0, y + 2.0, 28.0, 28.0).unwrap(),
            ));
        }
        for (index, id) in ids.iter().skip(start).take(visible).enumerate() {
            let x = left + index as f32 * tab_width;
            regions.push((
                Action::Select(*id),
                // During teardown a native window can briefly report a
                // smaller width than the minimum browser layout. Keep the
                // tab hit region valid instead of panicking on a negative
                // rectangle width.
                Rect::from_xywh(x, y + 2.0, (tab_width - 2.0).max(1.0), 28.0).unwrap(),
            ));
            regions.push((
                Action::Close(*id),
                Rect::from_xywh(x + tab_width - 25.0, y + 4.0, 22.0, 24.0).unwrap(),
            ));
        }
        regions.push((
            Action::New,
            Rect::from_xywh(left + visible as f32 * tab_width + 5.0, y + 2.0, 28.0, 28.0).unwrap(),
        ));
        Self {
            regions,
            start,
            visible,
            hovered: None,
            pressed: None,
            floating: None,
        }
    }
    fn positions(&self) -> Vec<(TabId, f32)> {
        self.regions
            .iter()
            .filter_map(|(a, r)| match a {
                Action::Select(id) => Some((*id, r.x())),
                _ => None,
            })
            .collect()
    }

    fn place(&mut self, id: TabId, x: f32, lift: f32) {
        let Some((_, original)) = self.positions().into_iter().find(|(tab, _)| *tab == id) else {
            return;
        };
        for (action, rect) in &mut self.regions {
            if matches!(action, Action::Select(tab) | Action::Close(tab) if *tab == id) {
                *rect = Rect::from_xywh(
                    rect.x() + x - original,
                    rect.y() - lift,
                    rect.width(),
                    rect.height(),
                )
                .unwrap();
            }
        }
    }

    /// Preview neighbors in the requested order, leaving manager metadata alone.
    pub fn preview(&self, drag: Drag) -> Self {
        let mut preview = self.clone();
        let positions = self.positions();
        let Some(from) = positions.iter().position(|(id, _)| *id == drag.id) else {
            return preview;
        };
        let to = drag
            .target
            .map_or(from, |(index, _)| index.saturating_sub(self.start));
        let mut ids: Vec<_> = positions.iter().map(|(id, _)| *id).collect();
        let id = ids.remove(from);
        ids.insert(to.min(ids.len()), id);
        for (index, id) in ids.into_iter().enumerate() {
            preview.place(id, positions[index].1, 0.0);
        }
        preview
    }

    pub fn visual(&self, motion: Option<&Motion>, drag: Option<Drag>, now: Instant) -> Self {
        let mut visual = self.clone();
        if let Some(motion) = motion {
            motion.apply(&mut visual, now);
        }
        if let Some(drag) = drag.filter(|d| d.moving) {
            let positions = self.positions();
            if let (Some((_, source)), Some((_, first)), Some((_, last))) = (
                positions.iter().find(|(id, _)| *id == drag.id),
                positions.first(),
                positions.last(),
            ) {
                let x = (*source + drag.initial_offset + (drag.cursor.0 - drag.origin.0) as f32)
                    .clamp(*first, *last);
                let top = |strip: &Strip| {
                    strip
                        .regions
                        .iter()
                        .find(|(action, _)| *action == Action::Select(drag.id))
                        .map(|(_, rect)| rect.y())
                        .unwrap_or(0.0)
                };
                // Pointer tracking owns the lift, even while an interrupted
                // slide already carries a vertical offset for this tab.
                let lift = top(&visual) - top(self) + 2.0;
                visual.place(drag.id, x, lift);
            }
        }
        visual.floating = drag
            .filter(|drag| drag.moving)
            .map(|drag| drag.id)
            .or_else(|| {
                motion
                    .filter(|motion| motion.running(now))
                    .and_then(|motion| motion.floating)
            });
        if let Some(id) = visual.floating {
            // Keep the floating tab and its close control above neighbors.
            let mut held = Vec::new();
            visual.regions.retain(|entry| {
                if matches!(entry.0, Action::Select(tab) | Action::Close(tab) if tab == id) {
                    held.push(*entry);
                    false
                } else {
                    true
                }
            });
            visual.regions.extend(held);
        }
        visual
    }

    pub fn action_at(&self, cursor: Option<(f64, f64)>) -> Option<Action> {
        let (x, y) = cursor?;
        // Close controls take precedence over their parent tab.
        self.regions
            .iter()
            .rev()
            .find(|(_, r)| {
                x >= r.left() as f64
                    && x < r.right() as f64
                    && y >= r.top() as f64
                    && y < r.bottom() as f64
            })
            .map(|(a, _)| *a)
    }
    /// The tab under `cursor`, counting its close control as part of the tab.
    ///
    /// Used for middle-click closing, where the whole tab is the target.
    pub fn tab_at(&self, cursor: Option<(f64, f64)>) -> Option<TabId> {
        match self.action_at(cursor)? {
            Action::Select(id) | Action::Close(id) => Some(id),
            Action::New | Action::Previous | Action::Next => None,
        }
    }
    /// Final global index after removal, and marker x, within visible tabs.
    fn drop_target(&self, source: TabId, cursor: Option<(f64, f64)>) -> Option<(usize, f32)> {
        let (x, y) = cursor?;
        let tabs: Vec<_> = self
            .regions
            .iter()
            .filter_map(|(action, rect)| {
                if let Action::Select(id) = action {
                    Some((*id, *rect))
                } else {
                    None
                }
            })
            .collect();
        let first = tabs.first()?.1;
        let last = tabs.last()?.1;
        if !tabs.iter().any(|(id, _)| *id == source)
            || x < f64::from(first.left())
            || x > f64::from(last.right())
            || y < f64::from(first.top())
            || y > f64::from(first.bottom())
        {
            return None;
        }
        let source_index = tabs.iter().position(|(id, _)| *id == source)?;
        // Each visible slot is a final position, including the space occupied
        // by the held tab. Requiring another midpoint crossing made drops in
        // the near half of either neighbor silently return the original index.
        let target_index = tabs
            .iter()
            .position(|(_, rect)| x <= f64::from(rect.right()))
            .unwrap_or(tabs.len() - 1);
        let target = tabs[target_index].1;
        let marker = if target_index > source_index {
            target.right()
        } else {
            target.left()
        };
        Some((self.start + target_index, marker))
    }

    pub fn draw_drag(&self, pixmap: &mut Pixmap, scale: f64, dark: bool, drag: Option<Drag>) {
        let Some(drag) = drag.filter(|drag| drag.moving) else {
            return;
        };
        let transform = Transform::from_scale(scale as f32, scale as f32);
        let accent = toolbar::palette(dark).accent;
        for (action, rect) in &self.regions {
            if *action == Action::Select(drag.id)
                && let Some(shape) = toolbar::rounded_rect(
                    rect.x() + 2.0,
                    rect.y() + 1.0,
                    (rect.width() - 4.0).max(1.0),
                    rect.height() - 2.0,
                    7.0,
                )
            {
                toolbar::fill(
                    pixmap,
                    &shape,
                    toolbar::rgba(77, 163, 255, if dark { 65 } else { 45 }),
                    transform,
                );
                toolbar::stroke(pixmap, &shape, accent, 1.5, transform);
            }
        }
        if let Some((_, x)) = drag.target
            && let Some(marker) = Rect::from_xywh(x - 1.5, ROW_CENTER - 16.0, 3.0, 30.0)
        {
            toolbar::fill(pixmap, &PathBuilder::from_rect(marker), accent, transform);
            // A small top cap distinguishes the insertion point from the
            // active tab's horizontal underline.
            if let Some(cap) = toolbar::rounded_rect(x - 4.0, ROW_CENTER - 17.0, 8.0, 3.0, 1.5) {
                toolbar::fill(pixmap, &cap, accent, transform);
            }
        }
    }

    pub fn draw(
        &self,
        pixmap: &mut Pixmap,
        scale: f64,
        dark: bool,
        active: TabId,
        entries: &[(TabId, String)],
        font: Option<&FontVec>,
    ) {
        let scale = scale as f32;
        let palette = toolbar::palette(dark);
        let mut paint = Paint::default();
        paint.set_color(palette.frame_top);
        let rect = Rect::from_xywh(0.0, 0.0, pixmap.width() as f32 / scale, HEIGHT as f32).unwrap();
        let transform = Transform::from_scale(scale, scale);
        pixmap.fill_path(
            &PathBuilder::from_rect(rect),
            &paint,
            tiny_skia::FillRule::Winding,
            transform,
            None,
        );
        for (action, rect) in &self.regions {
            if let Action::Select(id) = action {
                if self.floating == Some(*id)
                    && let Some(shadow) = toolbar::rounded_rect(
                        rect.x() + 1.0,
                        rect.y() + 3.0,
                        rect.width(),
                        rect.height(),
                        8.0,
                    )
                {
                    toolbar::fill(
                        pixmap,
                        &shadow,
                        toolbar::rgba(0, 0, 0, if dark { 65 } else { 30 }),
                        transform,
                    );
                }
                paint.set_color(if *id == active || self.floating == Some(*id) {
                    palette.active_tab
                } else {
                    palette.hover
                });
                // Inset only the painted leading edge: a four-pixel visual gap
                // without moving titles, close targets, or tab hit regions.
                pixmap.fill_path(
                    &tab_shape(rect.x() + 2.0, rect.y(), rect.width() - 2.0, rect.height())
                        .unwrap(),
                    &paint,
                    tiny_skia::FillRule::Winding,
                    transform,
                    None,
                );
                if *id == active {
                    paint.set_color(palette.accent);
                    // The bottom corners are square, so the underline runs
                    // flush across the tab's full painted width.
                    if let Some(line) = Rect::from_xywh(
                        rect.x() + 2.0,
                        rect.bottom() - 2.0,
                        rect.width() - 2.0,
                        2.0,
                    ) {
                        pixmap.fill_path(
                            &PathBuilder::from_rect(line),
                            &paint,
                            tiny_skia::FillRule::Winding,
                            transform,
                            None,
                        );
                    }
                }
            }
            if matches!(action, Action::Close(_) | Action::New) {
                if matches!(action, Action::Close(_))
                    && self.hovered == Some(*action)
                    && let Some(background) = toolbar::rounded_rect(
                        rect.x(),
                        rect.y() + (rect.height() - rect.width()) / 2.0,
                        rect.width(),
                        rect.width(),
                        rect.width() / 2.0,
                    )
                {
                    let color = if self.pressed == Some(*action) {
                        palette.pressed
                    } else {
                        palette.hover
                    };
                    toolbar::fill(pixmap, &background, color, transform);
                }
                if *action == Action::New && self.hovered == Some(*action) {
                    let mut circle = PathBuilder::new();
                    circle.push_circle(
                        rect.x() + rect.width() / 2.0,
                        rect.y() + rect.height() / 2.0,
                        12.0,
                    );
                    paint.set_color(palette.pressed);
                    pixmap.fill_path(
                        &circle.finish().unwrap(),
                        &paint,
                        tiny_skia::FillRule::Winding,
                        transform,
                        None,
                    );
                }
                let mut path = PathBuilder::new();
                if *action == Action::New {
                    let cx = rect.x() + rect.width() / 2.0;
                    let cy = rect.y() + rect.height() / 2.0;
                    path.move_to(cx - 7.0, cy);
                    path.line_to(cx + 7.0, cy);
                    path.move_to(cx, cy - 7.0);
                    path.line_to(cx, cy + 7.0);
                } else {
                    let icon = close_icon_rect(*rect);
                    path.move_to(icon.left(), icon.top());
                    path.line_to(icon.right(), icon.bottom());
                    path.move_to(icon.right(), icon.top());
                    path.line_to(icon.left(), icon.bottom());
                }
                paint.set_color(if *action == Action::New {
                    palette.text
                } else if self.hovered == Some(*action) {
                    palette.icon
                } else {
                    palette.text_muted
                });
                pixmap.stroke_path(
                    &path.finish().unwrap(),
                    &paint,
                    &tiny_skia::Stroke {
                        width: 1.4,
                        line_cap: tiny_skia::LineCap::Round,
                        ..Default::default()
                    },
                    transform,
                    None,
                );
                continue;
            }
            if let Some(font) = font {
                let text = match action {
                    Action::Select(id) => entries
                        .iter()
                        .find(|(key, _)| key == id)
                        .map_or("New Tab", |(_, title)| title.as_str()),
                    Action::Close(_) => "×",
                    Action::New => "+",
                    Action::Previous => "‹",
                    Action::Next => "›",
                };
                let clip = if matches!(action, Action::Select(_)) {
                    rect.right() - 26.0
                } else {
                    rect.right() - 2.0
                };
                let fitted = if matches!(action, Action::Select(_)) {
                    fit_title(
                        text,
                        font,
                        12.0 * scale,
                        ((clip - rect.x() - 10.0) * scale).max(0.0),
                    )
                } else {
                    text.to_owned()
                };
                toolbar::draw_text(
                    pixmap,
                    font,
                    12.0 * scale,
                    (rect.x()
                        + if matches!(action, Action::Select(_)) {
                            10.0
                        } else {
                            5.0
                        })
                        * scale,
                    (rect.y() + 19.0) * scale,
                    clip * scale,
                    palette.text,
                    &fitted,
                );
            }
        }
    }
}

/// Font-independent close mark centered in the existing click target.
/// Corner radius in logical pixels of a tab's top corners.
const TAB_RADIUS: f32 = 8.0;

/// Outline of a painted tab at `x`, `y`, `w` wide and `h` tall in logical
/// pixels: rounded top corners and square bottom corners, so the active tab's
/// underline meets the tab's sides cleanly. `None` for an empty size.
fn tab_shape(x: f32, y: f32, w: f32, h: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = TAB_RADIUS.min(w / 2.0).min(h);
    // Cubic Bézier quarter-circle approximation, as in `toolbar::rounded_rect`.
    let k = r * 0.4477;
    let mut builder = PathBuilder::new();
    builder.move_to(x, y + h);
    builder.line_to(x, y + r);
    builder.cubic_to(x, y + k, x + k, y, x + r, y);
    builder.line_to(x + w - r, y);
    builder.cubic_to(x + w - k, y, x + w, y + k, x + w, y + r);
    builder.line_to(x + w, y + h);
    builder.close();
    builder.finish()
}

fn close_icon_rect(target: Rect) -> Rect {
    Rect::from_xywh(
        target.x() + target.width() / 2.0 - 4.0,
        target.y() + target.height() / 2.0 - 4.0,
        8.0,
        8.0,
    )
    .unwrap()
}

/// Truncates on grapheme boundaries using the same measured font as drawing.
fn fit_title(title: &str, font: &FontVec, size: f32, width: f32) -> String {
    let ellipsis = "…";
    let mut fitted = String::new();
    for grapheme in title.graphemes(true) {
        let start = fitted.len();
        fitted.push_str(grapheme);
        if toolbar::text_advance(font, size, &fitted) > width {
            fitted.truncate(start);
            while !fitted.is_empty()
                && toolbar::text_advance(font, size, &format!("{fitted}{ellipsis}")) > width
            {
                let last = fitted
                    .grapheme_indices(true)
                    .next_back()
                    .map_or(0, |(i, _)| i);
                fitted.truncate(last);
            }
            if toolbar::text_advance(font, size, ellipsis) <= width {
                fitted.push_str(ellipsis);
            }
            return fitted;
        }
    }
    fitted
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn dragged_tab_follows_pointer_while_neighbors_interpolate_by_id() {
        let base = Strip::new(800.0, &[TabId(0), TabId(1), TabId(2)], 0, 72.0);
        let now = Instant::now();
        let mut drag = Drag::new(Some(Action::Select(TabId(0))), Some((100.0, 20.0))).unwrap();
        drag.update(&base, Some((340.0, 20.0)));
        let preview = base.preview(drag);
        let motion = Motion::new(&base, &preview, now);
        let middle = base.visual(Some(&motion), Some(drag), now + Duration::from_millis(75));
        let x = |strip: &Strip, id| {
            strip
                .positions()
                .into_iter()
                .find(|(tab, _)| *tab == id)
                .unwrap()
                .1
        };
        assert_eq!(x(&middle, TabId(0)), 320.0);
        assert_eq!(
            middle
                .regions
                .iter()
                .find(|(a, _)| *a == Action::Select(TabId(0)))
                .unwrap()
                .1
                .top(),
            4.0
        );
        assert!(x(&middle, TabId(1)) > 80.0 && x(&middle, TabId(1)) < 280.0);
        assert_eq!(middle.regions.last().unwrap().0, Action::Close(TabId(0)));
        let end = base.visual(Some(&motion), Some(drag), now + SLIDE_TIME);
        assert_eq!(x(&end, TabId(1)), 80.0);
        assert!(!motion.running(now + SLIDE_TIME));
        assert_eq!(base.positions()[0], (TabId(0), 80.0));

        let mut left = Drag::new(Some(Action::Select(TabId(2))), Some((500.0, 20.0))).unwrap();
        left.update(&base, Some((300.0, 20.0)));
        let left_preview = base.preview(left);
        assert_eq!(x(&left_preview, TabId(1)), 480.0);
        let left_visual = base.visual(None, Some(left), now);
        assert_eq!(x(&left_visual, TabId(2)), 280.0);
        let source = left_visual
            .regions
            .iter()
            .find(|(a, _)| *a == Action::Select(TabId(2)))
            .unwrap()
            .1;
        let close = left_visual
            .regions
            .iter()
            .find(|(a, _)| *a == Action::Close(TabId(2)))
            .unwrap()
            .1;
        assert!(close.left() >= source.left() && close.right() <= source.right());
    }

    #[test]
    fn retargeting_and_drop_settle_start_at_the_current_visual_position() {
        let base = Strip::new(800.0, &[TabId(0), TabId(1), TabId(2)], 0, 72.0);
        let now = Instant::now();
        let mut drag = Drag::new(Some(Action::Select(TabId(0))), Some((100.0, 20.0))).unwrap();
        drag.update(&base, Some((340.0, 20.0)));
        let target = base.preview(drag);
        let motion = Motion::new(&base, &target, now);
        let floating = base.visual(Some(&motion), Some(drag), now + Duration::from_millis(75));
        let drop = Motion::new(&floating, &target, now);
        let sampled = target.visual(Some(&drop), None, now);
        for (id, x) in floating.positions() {
            assert_eq!(
                sampled
                    .positions()
                    .into_iter()
                    .find(|(tab, _)| *tab == id)
                    .unwrap()
                    .1,
                x
            );
        }
        assert_eq!(
            target
                .visual(Some(&drop), None, now + SLIDE_TIME)
                .positions(),
            target.positions()
        );
        let midway = target.visual(Some(&drop), None, now + Duration::from_millis(75));
        let mut next_drag = Drag::new(Some(Action::Select(TabId(0))), Some((330.0, 20.0))).unwrap();
        next_drag.anchor(&target, &midway);
        next_drag.update(&target, Some((340.0, 20.0)));
        let visual = target.visual(
            Some(&drop),
            Some(next_drag),
            now + Duration::from_millis(75),
        );
        let left = |s: &Strip| {
            s.positions()
                .into_iter()
                .find(|(id, _)| *id == TabId(0))
                .unwrap()
                .1
        };
        assert!((left(&visual) - left(&midway) - 10.0).abs() < 0.01);
    }

    #[test]
    fn neighboring_tab_regions_change_target_before_their_midpoints() {
        let strip = Strip::new(1120.0, &[TabId(0), TabId(1), TabId(2)], 0, 88.0);
        // Replay the reported native logical coordinates: the old algorithm
        // left both drops at their source indices.
        assert_eq!(
            strip.drop_target(TabId(1), Some((227.82, 19.64))),
            Some((0, 96.0))
        );
        assert_eq!(
            strip.drop_target(TabId(0), Some((359.88, 26.51))),
            Some((1, 494.0))
        );
        assert_eq!(
            strip.drop_target(TabId(0), Some((510.0, 20.0))),
            Some((2, 694.0))
        );
        assert_eq!(
            strip.drop_target(TabId(2), Some((490.0, 20.0))),
            Some((1, 296.0))
        );
        // Cross just beyond each neighbor's leading/trailing boundary.
        assert_eq!(
            strip.drop_target(TabId(0), Some((297.0, 20.0))).unwrap().0,
            1
        );
        assert_eq!(
            strip.drop_target(TabId(1), Some((293.0, 20.0))).unwrap().0,
            0
        );
    }

    #[test]
    fn drag_threshold_and_control_exclusion_preserve_clicks() {
        let strip = Strip::new(800.0, &[TabId(0), TabId(1), TabId(2)], 0, 72.0);
        for (action, rect) in &strip.regions {
            let cursor = Some((f64::from(rect.x() + 2.0), f64::from(rect.y() + 2.0)));
            assert_eq!(
                Drag::new(Some(*action), cursor).is_some(),
                matches!(action, Action::Select(_))
            );
        }
        let mut drag = Drag::new(Some(Action::Select(TabId(0))), Some((100.0, 20.0))).unwrap();
        drag.update(&strip, Some((105.9, 20.0)));
        assert!(!drag.moving);
        drag.update(&strip, Some((106.0, 20.0)));
        assert!(drag.moving);
        drag.update(&strip, Some((100.0, 100.0)));
        assert!(drag.target.is_none());
    }

    #[test]
    fn visible_drop_targets_use_global_order_and_ignore_overflow_controls() {
        let ids: Vec<_> = (0..12).map(TabId).collect();
        for (width, offset) in [(800.0, 0), (420.0, 4), (800.0, 4)] {
            let strip = Strip::new(width, &ids, offset, 72.0);
            let tabs: Vec<_> = strip
                .regions
                .iter()
                .filter_map(|(action, rect)| {
                    if let Action::Select(id) = action {
                        Some((*id, *rect))
                    } else {
                        None
                    }
                })
                .collect();
            let (first, first_rect) = tabs[0];
            let (last, last_rect) = tabs[tabs.len() - 1];
            assert_eq!(
                strip
                    .drop_target(last, Some((f64::from(first_rect.left()), 20.0)))
                    .unwrap()
                    .0,
                strip.start
            );
            assert_eq!(
                strip
                    .drop_target(first, Some((f64::from(last_rect.right()), 20.0)))
                    .unwrap()
                    .0,
                strip.start + strip.visible - 1
            );
            for (action, rect) in &strip.regions {
                if matches!(action, Action::Previous | Action::Next | Action::New) {
                    assert!(
                        strip
                            .drop_target(first, Some((f64::from(rect.x() + 5.0), 20.0)))
                            .is_none()
                    );
                }
            }
        }
    }

    #[test]
    fn drag_feedback_renders_at_each_device_scale_in_both_palettes() {
        let ids = [TabId(0), TabId(1)];
        let strip = Strip::new(800.0, &ids, 0, 72.0);
        let mut drag = Drag::new(Some(Action::Select(ids[0])), Some((100.0, 20.0))).unwrap();
        drag.update(&strip, Some((450.0, 20.0)));
        for scale in [1.0, 2.0] {
            for dark in [false, true] {
                let mut frame =
                    Pixmap::new((800.0 * scale) as u32, (HEIGHT * scale) as u32).unwrap();
                strip.draw_drag(&mut frame, scale, dark, Some(drag));
                let source = 100.0;
                let pixel = |frame: &Pixmap, x: f64, y: f64| {
                    frame.pixel((x * scale) as u32, (y * scale) as u32).unwrap()
                };
                let border = pixel(&frame, 82.0, 20.0);
                assert!(border.alpha() > 200);
                assert!(border.blue() > border.red());
                assert!(pixel(&frame, source, 20.0).alpha() > 35);
                let marker = f64::from(drag.target.unwrap().1);
                assert_eq!(pixel(&frame, marker, 20.0).alpha(), 255);

                // Moving left relocates the marker. Canceling removes all feedback.
                let mut left = drag;
                left.update(&strip, Some((source, 20.0)));
                assert_ne!(left.target.unwrap().1, drag.target.unwrap().1);
                let mut next = frame.clone();
                next.fill(tiny_skia::Color::TRANSPARENT);
                strip.draw_drag(&mut next, scale, dark, Some(left));
                assert_eq!(pixel(&next, marker, 20.0).alpha(), 0);
                let mut canceled = next.clone();
                canceled.fill(tiny_skia::Color::TRANSPARENT);
                strip.draw_drag(&mut canceled, scale, dark, None);
                assert!(canceled.pixels().iter().all(|pixel| pixel.alpha() == 0));
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn long_labels_fit_using_font_width_and_complete_graphemes() {
        let font = toolbar::load_ui_font([
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
        ])
        .unwrap();
        for scale in [1.0, 1.5, 2.0] {
            let size = 12.0 * scale;
            let width = 90.0 * scale;
            for title in [
                "A very long document title that must be truncated",
                "Cafe\u{301} 👩‍💻 browser title with many words",
            ] {
                let fitted = fit_title(title, &font, size, width);
                assert!(fitted.ends_with('…'));
                assert!(toolbar::text_advance(&font, size, &fitted) <= width);
                let prefix = fitted.strip_suffix('…').unwrap();
                assert!(title.starts_with(prefix));
                assert!(
                    title
                        .grapheme_indices(true)
                        .any(|(index, _)| index == prefix.len())
                        || prefix.len() == title.len()
                );
            }
            assert_eq!(fit_title("New Tab", &font, size, 200.0 * scale), "New Tab");
            assert_eq!(fit_title("long", &font, size, 0.0), "");
        }
    }

    #[test]
    fn close_marks_are_centered_padded_and_target_their_own_tab() {
        let ids = [TabId(0), TabId(1), TabId(2)];
        for width in [420.0, 640.0, 1120.0] {
            let strip = Strip::new(width, &ids, 0, 72.0);
            for (action, target) in &strip.regions {
                let Action::Close(id) = action else { continue };
                let tab = strip
                    .regions
                    .iter()
                    .find(|(a, _)| *a == Action::Select(*id))
                    .unwrap()
                    .1;
                let icon = close_icon_rect(*target);
                assert_eq!(icon.y() + icon.height() / 2.0, tab.y() + tab.height() / 2.0);
                assert!(icon.right() <= tab.right() - 8.0);
                assert_eq!(icon.width(), 8.0);
                assert_eq!(target.width(), 22.0);
                assert_eq!(target.height(), 24.0);
                assert!(icon.left() > tab.left());
                assert_eq!(
                    strip.action_at(Some(((icon.x() + 4.0) as f64, (icon.y() + 4.0) as f64))),
                    Some(Action::Close(*id))
                );
            }
        }
    }

    #[test]
    fn middle_click_target_covers_the_whole_tab_but_not_strip_buttons() {
        let ids: Vec<_> = (0..40).map(TabId).collect();
        let strip = Strip::new(640.0, &ids, 0, 72.0);
        for (action, rect) in &strip.regions {
            let center = Some((
                (rect.x() + rect.width() / 2.0) as f64,
                (rect.y() + rect.height() / 2.0) as f64,
            ));
            let left_edge = Some((rect.x() as f64 + 1.0, rect.y() as f64 + 1.0));
            match action {
                Action::Select(id) | Action::Close(id) => {
                    assert_eq!(strip.tab_at(center), Some(*id));
                    assert_eq!(strip.tab_at(left_edge), Some(*id));
                }
                Action::New | Action::Previous | Action::Next => {
                    assert_eq!(strip.tab_at(center), None);
                }
            }
        }
        assert_eq!(strip.tab_at(Some((10.0, f64::from(ROW_CENTER)))), None);
        assert_eq!(strip.tab_at(None), None);
    }

    #[test]
    fn active_tab_has_square_bottom_corners_under_a_full_underline() {
        for dark in [false, true] {
            let id = TabId(0);
            let strip = Strip::new(640.0, &[id], 0, 72.0);
            let tab = strip
                .regions
                .iter()
                .find(|(a, _)| *a == Action::Select(id))
                .unwrap()
                .1;
            let mut frame = Pixmap::new(1280, 200).unwrap();
            strip.draw(&mut frame, 2.0, dark, id, &[], None);
            let palette = toolbar::palette(dark);
            let rgb = |color: tiny_skia::Color| {
                let color = color.to_color_u8();
                [color.red(), color.green(), color.blue()]
            };
            let at = |x: f32, y: f32| {
                let pixel = frame.pixel((x * 2.0) as u32, (y * 2.0) as u32).unwrap();
                [pixel.red(), pixel.green(), pixel.blue()]
            };
            let bottom = tab.bottom() - 0.5;
            // The painted tab starts 2 pixels in; the underline reaches its
            // outermost bottom corner pixels on both sides.
            assert_eq!(at(tab.x() + 2.25, bottom), rgb(palette.accent));
            assert_eq!(at(tab.right() - 0.25, bottom), rgb(palette.accent));
            // The top corners stay rounded.
            assert_eq!(at(tab.x() + 2.25, tab.y() + 0.25), rgb(palette.frame_top));
            assert_eq!(
                at(tab.right() - 0.25, tab.y() + 0.25),
                rgb(palette.frame_top)
            );
        }
    }

    #[test]
    fn close_hover_and_press_are_distinct_local_and_clear_on_pointer_exit() {
        for dark in [false, true] {
            for scale in [1.0, 2.0] {
                let id = TabId(0);
                let mut strip = Strip::new(640.0, &[id], 0, 72.0);
                let rect = strip
                    .regions
                    .iter()
                    .find(|(a, _)| *a == Action::Close(id))
                    .unwrap()
                    .1;
                let draw = |strip: &Strip| {
                    let mut frame =
                        Pixmap::new((640.0 * scale) as u32, (100.0 * scale) as u32).unwrap();
                    strip.draw(&mut frame, scale, dark, id, &[], None);
                    frame
                };
                let idle = draw(&strip);
                strip.hovered = Some(Action::Close(id));
                let hover = draw(&strip);
                strip.pressed = Some(Action::Close(id));
                let pressed = draw(&strip);
                assert_ne!(idle.data(), hover.data());
                assert_ne!(hover.data(), pressed.data());
                for y in 0..idle.height() {
                    for x in 0..idle.width() {
                        if idle.pixel(x, y) != pressed.pixel(x, y) {
                            let (x, y) = ((x as f64 + 0.5) / scale, (y as f64 + 0.5) / scale);
                            assert!(x >= f64::from(rect.left()) && x < f64::from(rect.right()));
                            assert!(y >= f64::from(rect.top()) && y < f64::from(rect.bottom()));
                        }
                    }
                }
                strip.hovered = None;
                assert_eq!(draw(&strip).data(), idle.data());
            }
        }
    }

    #[test]
    fn plus_hover_is_circular_and_local_in_both_themes() {
        for dark in [false, true] {
            for scale in [1.0, 1.5, 2.0] {
                let id = TabId(0);
                let mut strip = Strip::new(640.0, &[id], 0, 72.0);
                let target = strip
                    .regions
                    .iter()
                    .find(|(a, _)| *a == Action::New)
                    .unwrap()
                    .1;
                let mut idle = Pixmap::new((640.0 * scale) as u32, (100.0 * scale) as u32).unwrap();
                strip.draw(&mut idle, scale, dark, id, &[], None);
                strip.hovered = Some(Action::New);
                let mut hover = Pixmap::new(idle.width(), idle.height()).unwrap();
                strip.draw(&mut hover, scale, dark, id, &[], None);
                assert_ne!(idle.data(), hover.data());
                for y in 0..idle.height() {
                    for x in 0..idle.width() {
                        if idle.pixel(x, y) != hover.pixel(x, y) {
                            let cx = (x as f64 + 0.5) / scale;
                            let cy = (y as f64 + 0.5) / scale;
                            assert!(
                                (cx - (target.x() + 14.0) as f64).hypot(cy - f64::from(ROW_CENTER))
                                    <= 13.0
                            );
                        }
                    }
                }
                strip.hovered = None;
                strip.draw(&mut hover, scale, dark, id, &[], None);
                assert_eq!(idle.data(), hover.data());
            }
        }
    }

    #[test]
    fn plus_follows_tabs_as_they_open_close_and_overflow() {
        let ids: Vec<_> = (0..40).map(TabId).collect();
        let mut previous = 0.0;
        for count in [1, 2, 3, 40] {
            let strip = Strip::new(1120.0, &ids[..count], 0, 72.0);
            let plus = strip
                .regions
                .iter()
                .find(|(a, _)| *a == Action::New)
                .unwrap()
                .1;
            let last = strip
                .regions
                .iter()
                .rfind(|(a, _)| matches!(a, Action::Select(_)))
                .unwrap()
                .1;
            assert_eq!(plus.left(), last.right() + 7.0);
            assert_eq!(plus.width(), 28.0);
            assert_eq!(plus.y() + plus.height() / 2.0, ROW_CENTER);
            assert!(plus.right() <= 1120.0);
            assert!(plus.left() > previous);
            previous = plus.left();
        }
        let one = Strip::new(1120.0, &ids[..1], 0, 72.0);
        assert!(
            one.regions
                .iter()
                .find(|(a, _)| *a == Action::New)
                .unwrap()
                .1
                .right()
                < 400.0
        );
    }

    #[test]
    fn tabs_shrink_and_reserve_native_window_controls() {
        let ids = [TabId(0), TabId(1), TabId(2), TabId(3)];
        for inset in [0.0, 72.0] {
            let one = Strip::new(640.0, &ids[..1], 0, inset);
            let many = Strip::new(640.0, &ids, 0, inset);
            let tab_width = |strip: &Strip| {
                strip
                    .regions
                    .iter()
                    .find(|(action, _)| matches!(action, Action::Select(_)))
                    .unwrap()
                    .1
                    .width()
            };
            assert!(tab_width(&many) < tab_width(&one));
            for x in 0..inset as u32 {
                assert_eq!(
                    many.action_at(Some((x as f64, f64::from(ROW_CENTER)))),
                    None
                );
            }
            assert!(many.regions.iter().all(|(_, rect)| rect.left() >= inset));
            let plus = many
                .regions
                .iter()
                .find(|(a, _)| *a == Action::New)
                .unwrap()
                .1;
            assert_eq!(
                many.action_at(Some(((plus.x() + 15.0) as f64, f64::from(ROW_CENTER)))),
                Some(Action::New)
            );
        }
    }

    #[test]
    fn extremely_narrow_windows_keep_tab_regions_valid() {
        let strip = Strip::new(1.0, &[TabId(0)], 0, 0.0);
        assert!(
            strip
                .regions
                .iter()
                .all(|(_, rect)| rect.width() > 0.0 && rect.height() > 0.0)
        );
    }

    #[test]
    fn layout_bounds_overflow_and_close_targets_are_exact() {
        let ids: Vec<_> = (0..40).map(TabId).collect();
        for width in [420.0, 640.0, 1120.0] {
            for count in [1, 2, 40] {
                for offset in [0, 1, 100] {
                    let strip = Strip::new(width, &ids[..count], offset, 72.0);
                    assert!(strip.visible >= 1);
                    assert!(strip.start + strip.visible <= count);
                    for (action, rect) in &strip.regions {
                        assert!(rect.left() >= 72.0 && rect.right() <= width);
                        assert!(rect.top() >= 0.0 && rect.bottom() <= HEIGHT as f32);
                        if !matches!(action, Action::Select(_)) {
                            assert_eq!(
                                strip.action_at(Some((
                                    (rect.x() + rect.width() / 2.0) as f64,
                                    (rect.y() + rect.height() / 2.0) as f64
                                ))),
                                Some(*action)
                            );
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn active_style_changes_pixels_without_touching_the_page_or_toolbar() {
        let ids = [TabId(0), TabId(1)];
        let entries = vec![(ids[0], "Welcome".into()), (ids[1], "Example".into())];
        for dark in [false, true] {
            for scale in [1.0, 1.5, 2.0] {
                let strip = Strip::new(640.0, &ids, 0, 72.0);
                let mut a = Pixmap::new((640.0 * scale) as u32, (400.0 * scale) as u32).unwrap();
                let mut b = a.clone();
                strip.draw(&mut a, scale, dark, ids[0], &entries, None);
                strip.draw(&mut b, scale, dark, ids[1], &entries, None);
                assert_ne!(a.data(), b.data());
                let stride = a.width() as usize * 4;
                assert!(
                    a.data()[(HEIGHT * scale) as usize * stride..]
                        .iter()
                        .all(|p| *p == 0)
                );
            }
        }
    }
    #[test]
    fn normal_fullscreen_sized_and_restored_frames_keep_controls_above_the_page() {
        let ids = [TabId(0), TabId(1), TabId(2)];
        let entries = vec![
            (ids[0], "Welcome".into()),
            (ids[1], "Example".into()),
            (ids[2], "Other".into()),
        ];
        for dark in [false, true] {
            let mut normal = None;
            for (width, height, scale) in [(1120, 720, 1.0), (1728, 1117, 2.0), (1120, 720, 1.0)] {
                let state = toolbar::ChromeState {
                    dark,
                    ..Default::default()
                };
                let w = (width as f64 * scale) as u32;
                let h = (height as f64 * scale) as u32;
                let strip = Strip::new(width as f32, &ids, 0, 72.0);
                let mut frame = toolbar::compose(
                    w,
                    h,
                    scale,
                    &state,
                    "https://example.com/full/path",
                    None,
                    None,
                )
                .unwrap();
                strip.draw(&mut frame, scale, dark, ids[0], &entries, None);
                let page = toolbar::page_rect(w, h, scale).unwrap();
                assert_eq!(page.y, (toolbar::PAGE_TOP * scale) as u32);
                assert_eq!(
                    toolbar::hit_test(width as f64 / 2.0, HEIGHT + 26.0, width as f64),
                    Some(toolbar::Control::Address)
                );
                assert_eq!(
                    strip
                        .regions
                        .iter()
                        .filter(|(a, _)| *a == Action::New)
                        .count(),
                    1
                );
                for (action, rect) in &strip.regions {
                    assert!(rect.bottom() as f64 * scale < page.y as f64);
                    if matches!(action, Action::New | Action::Close(_)) {
                        assert_eq!(
                            strip.action_at(Some((
                                (rect.x() + rect.width() / 2.0) as f64,
                                (rect.y() + rect.height() / 2.0) as f64
                            ))),
                            Some(*action)
                        );
                    }
                }
                let selected = strip
                    .regions
                    .iter()
                    .find(|(a, _)| *a == Action::Select(ids[0]))
                    .unwrap()
                    .1;
                let blue = frame
                    .pixel(
                        ((selected.x() + 10.0) as f64 * scale) as u32,
                        ((selected.bottom() - 1.0) as f64 * scale) as u32,
                    )
                    .unwrap();
                assert_eq!(blue.blue(), if dark { 255 } else { 182 });
                assert_eq!(blue.red(), if dark { 77 } else { 0 });
                // Hover-only repainting must preserve the same chrome pixels at every size.
                let mut partial = toolbar::compose_controls(
                    w,
                    h,
                    scale,
                    &state,
                    "https://example.com/full/path",
                    None,
                )
                .unwrap();
                strip.draw(&mut partial, scale, dark, ids[0], &entries, None);
                assert_eq!(partial.data(), &frame.data()[..partial.data().len()]);
                if scale == 1.0 {
                    if let Some(original) = &normal {
                        assert_eq!(frame.data(), original);
                    } else {
                        normal = Some(frame.data().to_vec());
                    }
                }
            }
        }
    }
}
