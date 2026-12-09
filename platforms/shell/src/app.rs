//! The winit application shared by the desktop shells: window creation,
//! pointer handling for the painted chrome, and presenting frames through
//! `softbuffer`.

use crate::tab_alerts::PageAlerts;
use crate::tab_strip::{Action as TabAction, Drag as TabDrag, Motion as TabMotion, Strip};
use crate::tabs::TabState;
use chrome::{TabId, TabManager};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ab_glyph::FontVec;
use net::{NetworkEvent, NetworkPhase, Url};
use tiny_skia::Pixmap;
use webapis::NavigationBehavior;

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::error::EventLoopError;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Theme, Window, WindowAttributes, WindowId};

use crate::compat_panel::{CompatState, ShellAuditor, ShellScriptEngine};
use crate::context_menu::{Appearance, ContextMenu, MenuAction};
use crate::elements_panel::{DockTab, ElementsPanel};
use crate::find_in_page::{Action as FindAction, FindInPage};
use crate::page_source::PageSource;
use crate::site_info;
use crate::storage_panel::{StorageActionIntent, StorageClick, StorageKeyResult, StorageSnapshot};
use crate::storage_source::StorageEdit;
use crate::theme_preference;
use crate::toolbar::{self, Control};
use devtools::performance::{EventCategory, PerformanceLog, TimelineEvent};

const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// Farthest, in logical pixels, a second click may land from the first and
/// still count as a double-click in the Storage table or the address field.
const DOUBLE_CLICK_SLOP: f64 = 4.0;

/// Which DevTools view an input event belongs to: the dock inside the
/// browser window or the separate DevTools window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DevtoolsView {
    /// `TabState::elements`, docked in the browser window.
    Dock,
    /// `TabState::devtools_panel`, shown in the DevTools window.
    Window,
}

/// CSS pixels the page scrolls per arrow-key press.
const ARROW_SCROLL: f32 = 40.0;

/// CSS pixels the page scrolls per wheel line; one wheel notch is three
/// lines.
const WHEEL_LINE_SCROLL: f32 = 20.0;

/// CSS pixels of the previous view kept on screen by Page Up, Page Down, and
/// Space, so the reader keeps their place.
const PAGE_SCROLL_OVERLAP: f32 = 40.0;

/// How long after the last scroll step the page's `:hover` state is
/// recomputed. Hover changes restyle and lay out the whole page, which takes
/// far longer than a frame on large pages; doing that while content moves
/// under the pointer made scrolling stutter, so like other browsers the
/// shell waits for scrolling to settle.
const SCROLL_HOVER_DELAY: Duration = Duration::from_millis(150);

/// Smallest and largest supported page zoom, expressed as a multiplier.
const PAGE_ZOOM_RANGE: (f64, f64) = (0.5, 3.0);
/// Page zoom increment for each keyboard shortcut press.
const PAGE_ZOOM_STEP: f64 = 0.1;

/// Time between CSS animation frames: about 60 frames per second. Frames
/// that take longer to style, lay out, and paint simply arrive later.
const ANIMATION_FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// A caret movement in the address field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaretMove {
    /// One character toward the start.
    Left,
    /// One character toward the end.
    Right,
    /// Before the first character.
    Start,
    WordLeft,
    WordRight,
    /// After the last character.
    End,
}

/// Finds a URL word edge, treating punctuation as separators and preserving UTF-8.
fn word_boundary(text: &str, caret: usize, forward: bool) -> usize {
    if forward {
        let mut end = caret;
        let mut word = false;
        for (offset, ch) in text[caret..].char_indices() {
            if word && !ch.is_alphanumeric() {
                break;
            }
            word |= ch.is_alphanumeric();
            end = caret + offset + ch.len_utf8();
        }
        end
    } else {
        let mut start = caret;
        let mut word = false;
        for (offset, ch) in text[..caret].char_indices().rev() {
            if word && !ch.is_alphanumeric() {
                break;
            }
            word |= ch.is_alphanumeric();
            start = offset;
        }
        start
    }
}

/// A press in the address field that has not been released yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AddressPress {
    /// Whether the field already had keyboard focus before the press. A
    /// click without a drag on an unfocused field selects the whole address,
    /// as in other browsers; on a focused field it places the caret.
    was_focused: bool,
    /// Whether the pointer has moved the caret away from where it went down.
    dragged: bool,
    /// Whether this press was the second click of a double-click, which
    /// selects the whole address and ignores any drag until release.
    double: bool,
}

/// How a native shell wants its window set up.
///
/// Every shell keeps the operating system's own window decorations (title
/// bar buttons, borders, resize handles); the differences between desktops
/// are captured here.
#[derive(Clone, Copy, Debug)]
pub struct Platform {
    /// Adjusts the default window attributes before the window is created,
    /// for example to make the titlebar transparent so the toolbar extends
    /// under it. The title and sizes are already set when this runs.
    pub configure_window: fn(WindowAttributes) -> WindowAttributes,
    /// Finishes setting up the main browser window once it exists, for
    /// changes the window attributes cannot express. macOS uses it to give
    /// the titlebar the toolbar's height so the traffic lights sit centered
    /// beside the toolbar controls. Runs once, before the first redraw.
    pub window_created: fn(&Window),
    /// Synchronizes native window chrome after size/full-screen changes and before
    /// drawing or sleeping. Must be idempotent; return true only when native
    /// layout changed, so the shell discards its cached frame and repaints.
    /// Platforms without special chrome handling should return false.
    pub window_changed: fn(&Window) -> bool,
    /// Returns font files to try, in order, for toolbar text. The first one
    /// that loads is used; if none loads the toolbar omits its text.
    pub ui_font_files: fn() -> Vec<PathBuf>,
    /// Returns font files to try, in order, for page text, with the
    /// system's default serif font first to match other browsers. The first
    /// one that loads is used; if none loads, pages use the built-in bitmap
    /// font.
    pub page_font_files: fn() -> Vec<PathBuf>,
    /// Returns the installed faces for the generic families page text can
    /// name (`sans-serif`, `serif`, `monospace`), each with its candidate
    /// files. Pages that ask for one of these families, or for a platform
    /// font name mapped onto one such as Arial or Courier New, draw with
    /// these faces; other text uses the page font. An empty list leaves every
    /// family on the page font.
    pub page_font_faces: fn() -> Vec<crate::PageFontFace>,
    /// Logical width at the tab strip's left reserved for the system's window
    /// buttons when they overlap the window contents, as macOS's traffic
    /// lights do on a transparent titlebar, including the gap before the
    /// first tab. Only the tab strip row reserves it; the toolbar below starts
    /// at the window edge. Zero when the system draws its buttons in a
    /// separate titlebar above the window contents.
    pub window_controls_inset: f32,
}

struct App {
    platform: Platform,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    devtools_window: Option<Rc<Window>>,
    devtools_surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    devtools_cursor: Option<(f64, f64)>,
    address_press: Option<AddressPress>,
    font: Option<FontVec>,
    tab: TabState,
    tabs: TabManager,
    inactive: HashMap<TabId, TabState>,
    tab_pressed: Option<TabAction>,
    tab_drag: Option<TabDrag>,
    tab_motion: Option<TabMotion>,
    reduced_tab_motion: bool,
    next_tab_frame: Option<Instant>,
    /// Tab under the middle button when it was pressed; released over the
    /// same tab, that tab closes.
    middle_tab_pressed: Option<TabId>,
    strip_offset: usize,
    refresh: Option<browser::refresh::RefreshClient>,
    modifiers: ModifiersState,
    cursor: Option<(f64, f64)>,
    /// While the page is scrolling, the earliest time its `:hover` state may
    /// be recomputed; `None` when hover tracks the pointer directly. See
    /// [`SCROLL_HOVER_DELAY`].
    hover_update_after: Option<Instant>,
    frame: Vec<u32>,
    frame_key: Option<(u32, u32, u64, bool)>,
    last_toolbar_click: Option<Instant>,
    /// Time and pointer position of the last press in the address field, to
    /// recognize a double-click that selects the whole address.
    last_address_click: Option<(Instant, (f64, f64))>,
    /// Time and position of the last Storage-tab click, to recognize a
    /// double-click that edits a row.
    last_storage_click: Option<(Instant, (f64, f64))>,
    last_elements_click: Option<(Instant, html::NodeID)>,
    runtime: browser::BrowserRuntime,
    alerts: Arc<PageAlerts>,
    page_press: bool,
    find_pressed: Option<FindAction>,
    context_menu: Option<ContextMenu>,
    appearance: Appearance,
    appearance_path: Option<PathBuf>,
    address_history: crate::address_history::AddressHistory,
    system_dark: Option<bool>,
    site_info_open: bool,
    menu_pressed: Option<MenuAction>,
    source_font: Option<FontVec>,
    source_close_pressed: bool,
    elements_close_pressed: bool,
    auditor: Option<Arc<ShellAuditor>>,
    loader: Option<browser::PageLoader>,
    /// The color-scheme preference sent to sites as a client hint, and the
    /// sites' `Accept-CH` opt-ins, shared with the page loader.
    client_hints: Arc<net::ClientHints>,
    proxy: Option<EventLoopProxy<UserEvent>>,
    /// Set when the last tab is closed; `about_to_wait` then exits the event
    /// loop, which quits the application like closing its window.
    exit_requested: bool,
    /// MCP clients waiting for the active tab to become idle; answered by
    /// [`App::answer_mcp_waiters`] after each turn of the event loop.
    mcp_waiters: Vec<std::sync::mpsc::Sender<crate::mcp_bridge::ActivePage>>,
}

/// Messages that background threads post to the UI thread's event loop.
pub(crate) enum UserEvent {
    /// A page script queued an `alert` dialog in [`PageAlerts`].
    AlertPending,
    OpenDevtools {
        tab: TabId,
        document: u64,
    },
    /// A background page load finished.
    Navigated {
        tab: TabId,
        /// The navigation this result belongs to; stale ones are dropped.
        id: u64,
        /// The loaded page or the reason it failed.
        navigation: browser::Navigation,
        /// History behavior selected by the initiating navigation.
        behavior: NavigationBehavior,
    },
    /// The main document of a background load was redirected; the address
    /// bar shows `url` while the load continues.
    Redirected {
        tab: TabId,
        /// The navigation this redirect belongs to; stale ones are dropped.
        id: u64,
        /// Where the navigation is being redirected to.
        url: String,
    },
    /// A page script requested navigation through its `Location` object.
    LocationNavigate {
        tab: TabId,
        document: u64,
        url: Url,
        behavior: NavigationBehavior,
    },
    /// A page script completed a Fetch API request.
    FetchRequestCompleted {
        tab: TabId,
        document: u64,
        record: webapis::FetchRecord,
    },
    /// A JavaScript command finished in the tab's live page realm.
    ConsoleCommandCompleted {
        tab: TabId,
        document: u64,
        result: Result<String, String>,
    },
    /// The page's focused element or text-control caret changed.
    FocusChanged {
        tab: TabId,
        /// The script run this state belongs to; stale ones are dropped.
        document: u64,
        focus: Box<crate::content::PageFocus>,
    },
    /// A page script changed its document's DOM or style sheets; the tab
    /// lays out `dom` with `stylesheets`.
    DomChanged {
        tab: TabId,
        /// The script run this tree belongs to; stale ones are dropped.
        document: u64,
        dom: Box<html::HTMLDocument>,
        /// The page's current author style sheets, or `None` to keep the
        /// loaded page's.
        stylesheets: Option<Arc<[String]>>,
    },
    /// An MCP client (`--mcp`) asked the window to do something.
    Mcp(crate::mcp_bridge::McpRequest),
    /// A background compatibility audit finished.
    AuditFinished {
        tab: TabId,
        /// The audit this result belongs to; stale ones are dropped.
        id: u64,
        report: Box<devtools::compat::AuditReport>,
    },
}

/// Maps CSS keyword fallbacks to the native cursor.
fn css_cursor_icon(keyword: &str) -> CursorIcon {
    match keyword {
        "pointer" => CursorIcon::Pointer,
        "text" => CursorIcon::Text,
        "vertical-text" => CursorIcon::VerticalText,
        "crosshair" => CursorIcon::Crosshair,
        "help" => CursorIcon::Help,
        "wait" => CursorIcon::Wait,
        "progress" => CursorIcon::Progress,
        "move" => CursorIcon::Move,
        "grab" => CursorIcon::Grab,
        "grabbing" => CursorIcon::Grabbing,
        "not-allowed" => CursorIcon::NotAllowed,
        "no-drop" => CursorIcon::NoDrop,
        "copy" => CursorIcon::Copy,
        "alias" => CursorIcon::Alias,
        "context-menu" => CursorIcon::ContextMenu,
        "cell" => CursorIcon::Cell,
        "all-scroll" => CursorIcon::AllScroll,
        "zoom-in" => CursorIcon::ZoomIn,
        "zoom-out" => CursorIcon::ZoomOut,
        "e-resize" => CursorIcon::EResize,
        "w-resize" => CursorIcon::WResize,
        "n-resize" => CursorIcon::NResize,
        "s-resize" => CursorIcon::SResize,
        "ne-resize" => CursorIcon::NeResize,
        "nw-resize" => CursorIcon::NwResize,
        "se-resize" => CursorIcon::SeResize,
        "sw-resize" => CursorIcon::SwResize,
        "ew-resize" => CursorIcon::EwResize,
        "ns-resize" => CursorIcon::NsResize,
        "nesw-resize" => CursorIcon::NeswResize,
        "nwse-resize" => CursorIcon::NwseResize,
        "col-resize" => CursorIcon::ColResize,
        "row-resize" => CursorIcon::RowResize,
        _ => CursorIcon::Default,
    }
}

impl App {
    fn new(platform: Platform) -> Self {
        let root = browser::application_data_directory()
            .expect("application data directory should be available");
        let runtime =
            browser::BrowserRuntime::open(&root).expect("browser storage should initialize");
        let mut app = Self::with_runtime(platform, runtime, Some(root.join("appearance")));
        app.reduced_tab_motion = crate::tab_strip::reduced_motion();
        app.address_history =
            crate::address_history::AddressHistory::open(root.join("address-history"));
        app
    }

    fn with_runtime(
        platform: Platform,
        runtime: browser::BrowserRuntime,
        appearance_path: Option<PathBuf>,
    ) -> Self {
        let appearance = appearance_path
            .as_deref()
            .map_or(Appearance::System, |path| {
                theme_preference::load(path)
                    .inspect_err(|error| {
                        log::warn!("could not load appearance preference: {error}")
                    })
                    .unwrap_or_default()
            });
        let refresh = browser::refresh::RefreshClient::new()
            .map_err(|error| {
                log::error!("refresh initialization failed: {error}");
            })
            .ok();
        let mut tabs = TabManager::new();
        let id = tabs.open("byui://welcome");
        let alerts = Arc::new(PageAlerts::new());
        alerts.set_document(id, 0);
        let mut tab = TabState::new(id);
        tab.chrome.dark = appearance.is_dark(None);
        // Sites' client-hint opt-ins persist beside the appearance
        // preference, in the application data directory.
        let client_hints = Arc::new(
            match appearance_path.as_deref().and_then(std::path::Path::parent) {
                Some(root) => net::ClientHints::with_store(root.join("client-hints")),
                None => net::ClientHints::new(),
            },
        );
        client_hints.set_prefers_dark(tab.chrome.dark);
        let loader =
            browser::PageLoader::with_runtime_and_client_hints(&runtime, Arc::clone(&client_hints))
                .map_err(|error| log::error!("page loader initialization failed: {error}"))
                .ok();
        Self {
            refresh,
            platform,
            window: None,
            surface: None,
            devtools_window: None,
            devtools_surface: None,
            devtools_cursor: None,
            address_press: None,
            font: None,
            tab,
            tabs,
            inactive: HashMap::new(),
            tab_pressed: None,
            tab_drag: None,
            tab_motion: None,
            reduced_tab_motion: false,
            next_tab_frame: None,
            middle_tab_pressed: None,
            strip_offset: 0,
            modifiers: ModifiersState::default(),
            cursor: None,
            hover_update_after: None,
            frame: Vec::new(),
            frame_key: None,
            last_toolbar_click: None,
            last_address_click: None,
            last_storage_click: None,
            last_elements_click: None,
            runtime,
            alerts,
            page_press: false,
            find_pressed: None,
            context_menu: None,
            appearance,
            appearance_path,
            address_history: crate::address_history::AddressHistory::default(),
            system_dark: None,
            site_info_open: false,
            menu_pressed: None,
            source_font: None,
            source_close_pressed: false,
            elements_close_pressed: false,
            auditor: None,
            loader,
            client_hints,
            proxy: None,
            exit_requested: false,
            mcp_waiters: Vec::new(),
        }
    }

    fn tab_state(&self, id: TabId) -> Option<&TabState> {
        if self.tab.id == id {
            Some(&self.tab)
        } else {
            self.inactive.get(&id)
        }
    }

    fn with_tab(&mut self, id: TabId, update: impl FnOnce(&mut Self)) {
        if self.tab.id == id {
            update(self);
            return;
        }
        let Some(mut target) = self.inactive.remove(&id) else {
            return;
        };
        std::mem::swap(&mut self.tab, &mut target);
        update(self);
        self.tabs.update_url(self.tab.id, &self.tab.address);
        std::mem::swap(&mut self.tab, &mut target);
        self.inactive.insert(id, target);
    }

    fn tab_entries(&self) -> Vec<(TabId, String)> {
        self.tabs
            .tabs()
            .iter()
            .map(|tab| {
                (
                    tab.id,
                    self.tab_state(tab.id).map_or_else(
                        || chrome::DEFAULT_TAB_TITLE.to_owned(),
                        |state| state.title.clone(),
                    ),
                )
            })
            .collect()
    }

    fn base_strip(&self) -> Strip {
        let width = self
            .window
            .as_ref()
            .map_or(1120.0, |w| w.inner_size().width as f64 / w.scale_factor())
            as f32;
        let mut strip = Strip::new(
            width,
            &self.tabs.tabs().iter().map(|t| t.id).collect::<Vec<_>>(),
            self.strip_offset,
            self.platform.window_controls_inset,
        );
        strip.hovered = strip.action_at(self.cursor);
        strip
    }

    fn strip(&self) -> Strip {
        let mut strip =
            self.base_strip()
                .visual(self.tab_motion.as_ref(), self.tab_drag, Instant::now());
        strip.hovered = if self.tab_drag.is_some_and(|drag| drag.moving) {
            None
        } else {
            strip.action_at(self.cursor)
        };
        strip.pressed = self.tab_pressed;
        strip
    }

    fn reveal_active_tab(&mut self) {
        let strip = self.strip();
        let index = self
            .tabs
            .tabs()
            .iter()
            .position(|t| Some(t.id) == self.tabs.active())
            .unwrap_or(0);
        self.strip_offset = if index < strip.start {
            index
        } else if index >= strip.start + strip.visible {
            index + 1 - strip.visible
        } else {
            strip.start
        };
    }

    fn reset_tab_interaction(&mut self) {
        self.cancel_tab_drag();
        self.tab.console_input.focused = false;
        self.dismiss_context_menu();
        self.dismiss_site_info();
        self.find_pressed = None;
        self.source_close_pressed = false;
        self.elements_close_pressed = false;
        self.page_press = false;
        self.tab_pressed = None;
        self.middle_tab_pressed = None;
        self.tab.chrome.dark = self.appearance_dark();
        self.update_error_appearance();
        self.tab.chrome.hovered = None;
        self.tab.chrome.pressed = None;
        self.last_toolbar_click = None;
        self.last_address_click = None;
        self.last_elements_click = None;
        self.address_press = None;
        self.devtools_cursor = None;
        self.sync_navigation_controls();
        if self.devtools_window.is_some() {
            self.ensure_devtools_panel();
        }
        self.frame_key = None;
        if self.tab.find.is_some() {
            self.tab.page = None;
        }
        let scale = self
            .window
            .as_ref()
            .map_or(1.0, |window| window.scale_factor());
        self.tab
            .page_events
            .set_device_pixel_ratio(scale * self.tab.page_zoom);
        self.tab.page_events.set_scroll_y(self.tab.scroll_y);
        self.tab.next_animation_frame = None;
        self.pump_animations();
        self.reveal_active_tab();
        self.redraw();
    }

    fn new_tab(&mut self) {
        let id = self.tabs.open("byui://welcome");
        let old = std::mem::replace(&mut self.tab, TabState::new(id));
        self.inactive.insert(old.id, old);
        self.alerts.set_document(id, 0);
        if let Some(proxy) = self.proxy.clone() {
            self.alerts.set_proxy(proxy);
        }
        self.reset_tab_interaction();
        self.ensure_welcome_loaded();
        // A fresh tab is for typing an address, as in other browsers.
        self.begin_address_edit();
    }

    /// Opens `url` in a new tab, as a link with `target="_blank"` or a
    /// modifier click does. With `background`, the current tab stays
    /// selected while the new one loads.
    fn open_in_new_tab(&mut self, url: &str, background: bool) {
        let previous = self.tab.id;
        let id = self.tabs.open(url);
        let old = std::mem::replace(&mut self.tab, TabState::new(id));
        self.inactive.insert(old.id, old);
        self.alerts.set_document(id, 0);
        if let Some(proxy) = self.proxy.clone() {
            self.alerts.set_proxy(proxy);
        }
        self.reset_tab_interaction();
        self.tab.address = url.to_owned();
        self.tab.address_before_edit = self.tab.address.clone();
        self.tab.title = url.to_owned();
        self.start_navigation(url);
        if background {
            self.switch_tab(previous);
        }
        self.frame_key = None;
        self.redraw();
    }

    /// Applies the page focus its session reported: `:focus` styling and
    /// the text caret.
    fn apply_page_focus(&mut self, focus: crate::content::PageFocus) {
        if self.tab.selector_state.focused != focus.node {
            self.tab.selector_state.focused = focus.node;
            self.invalidate_page_style();
        }
        let scroll = match (&focus.text, &self.tab.page_layout) {
            (Some(state), Some(layout)) if !state.multiline => {
                let previous = self
                    .tab
                    .control_scroll
                    .filter(|(node, _)| *node == state.node)
                    .map_or(0, |(_, scroll)| scroll);
                let scroll = crate::content::control_scroll_offset(state, previous, |text| {
                    layout.control_text_extent(state.node, text)
                });
                (scroll > 0).then_some((state.node, scroll))
            }
            _ => None,
        };
        if scroll != self.tab.control_scroll {
            self.tab.control_scroll = scroll;
            self.tab.page_layout_stale = true;
        }
        if self.tab.page_focus != focus || self.tab.page_layout_stale {
            self.tab.page_focus = focus;
            self.tab.page = None;
            self.frame_key = None;
            self.redraw();
        }
    }

    /// Whether keyboard input goes to the page rather than browser fields.
    fn page_has_keyboard_focus(&self) -> bool {
        !self.tab.chrome.address_focused
            && !self.tab.find.as_ref().is_some_and(|find| find.focused)
            && self.tab.page_source.is_none()
    }

    /// The modifier keys held now, for page key and click events.
    fn page_modifiers(&self) -> browser::KeyModifiers {
        browser::KeyModifiers {
            ctrl: self.modifiers.control_key(),
            shift: self.modifiers.shift_key(),
            alt: self.modifiers.alt_key(),
            meta: self.modifiers.super_key(),
        }
    }

    fn switch_tab(&mut self, id: TabId) {
        if self.tab.id == id || !self.inactive.contains_key(&id) {
            return;
        }
        if !self.tabs.activate(id) {
            return;
        }
        let target = self.inactive.remove(&id).expect("existing tab state");
        let old = std::mem::replace(&mut self.tab, target);
        self.inactive.insert(old.id, old);
        self.reset_tab_interaction();
        self.resize_elements();
    }

    /// Closes tab `id`. Closing the only remaining tab quits the application
    /// instead: the tab is left in place and [`App::exit_requested`] is set.
    fn close_tab(&mut self, id: TabId) {
        self.cancel_tab_drag();
        if self.tab_state(id).is_none() {
            return;
        }
        if self.tabs.tab_count() == 1 {
            log::info!("last tab closed, exiting");
            self.tab.page_events.unload();
            self.exit_requested = true;
            return;
        }
        if self.tab.id == id {
            self.tab.page_events.unload();
        } else if let Some(tab) = self.inactive.get(&id) {
            tab.page_events.unload();
        }
        self.tabs.close(id);
        self.alerts.close_tab(id);
        if self.tab.id == id {
            let next = self.tabs.active().expect("another tab remains open");
            self.tab = self.inactive.remove(&next).expect("neighbor tab state");
            self.reset_tab_interaction();
            self.ensure_welcome_loaded();
            self.resize_elements();
        } else {
            self.inactive.remove(&id);
            self.reveal_active_tab();
            self.frame_key = None;
            self.redraw();
        }
    }

    /// Handles tab shortcuts with Control (or Command on macOS) held and no
    /// Shift or Alt: `T` opens a tab, `W` closes the active tab, `1`–`8`
    /// select that tab by position, and `9` selects the last tab. Returns
    /// whether the key was consumed.
    fn tab_shortcut(&mut self, key: &Key) -> bool {
        let shortcut = self.modifiers.control_key()
            || (cfg!(target_os = "macos") && self.modifiers.super_key());
        if !shortcut || self.modifiers.shift_key() || self.modifiers.alt_key() {
            return false;
        }
        let Key::Character(character) = key else {
            return false;
        };
        match character.to_ascii_lowercase().as_str() {
            "t" => self.new_tab(),
            "w" => self.close_tab(self.tab.id),
            digit @ ("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9") => {
                let tabs = self.tabs.tabs();
                let index = match digit {
                    "9" => tabs.len().saturating_sub(1),
                    _ => usize::from(digit.as_bytes()[0] - b'1'),
                };
                if let Some(id) = tabs.get(index).map(|tab| tab.id) {
                    self.switch_tab(id);
                }
            }
            _ => return false,
        }
        true
    }

    fn handle_user_event(&mut self, event: UserEvent) {
        match event {
            // Present only after a frame; background alerts stay queued for their owner.
            UserEvent::AlertPending => self.redraw(),
            UserEvent::OpenDevtools { .. } => {}
            UserEvent::Navigated {
                tab,
                id,
                navigation,
                behavior,
            } => self.with_tab(tab, |app| app.navigation_finished(id, navigation, behavior)),
            UserEvent::Redirected { tab, id, url } => {
                self.with_tab(tab, |app| app.navigation_redirected(id, &url))
            }
            UserEvent::LocationNavigate {
                tab,
                document,
                url,
                behavior,
            } => {
                if self
                    .tab_state(tab)
                    .is_some_and(|state| state.document_id == document)
                {
                    if let NavigationBehavior::NewTab { background } = behavior {
                        self.open_in_new_tab(url.as_str(), background);
                    } else {
                        self.with_tab(tab, |app| {
                            app.start_navigation_with_behavior(url.as_str(), behavior)
                        });
                    }
                }
            }
            UserEvent::FetchRequestCompleted {
                tab,
                document,
                record,
            } => {
                if self
                    .tab_state(tab)
                    .is_some_and(|state| state.document_id == document)
                {
                    self.with_tab(tab, |app| {
                        app.tab.network_log.record(
                            devtools::network::RequestEntry::new(
                                record.url,
                                record.status,
                                devtools::network::ResourceType::Other,
                                record.duration_ms,
                            )
                            .with_details(
                                devtools::network::RequestDetails {
                                    method: record.method,
                                    request_headers: record.request_headers,
                                    request_payload: record.request_payload,
                                    status_text: record.status_text,
                                    response_headers: record.response_headers,
                                    response_payload: record.response_payload,
                                    response_size: record.response_size,
                                    failure: record.failure,
                                },
                            ),
                        );
                        if let Some(panel) = &mut app.tab.elements {
                            sync_devtools_panel(
                                panel,
                                &app.tab.network_log,
                                &app.tab.console,
                                &app.tab.performance,
                            );
                        }
                    });
                    if self.tab.id == tab {
                        self.redraw();
                    }
                }
            }
            UserEvent::ConsoleCommandCompleted {
                tab,
                document,
                result,
            } => {
                let active = self.tab.id == tab;
                self.with_tab(tab, |app| {
                    if app.tab.document_id != document {
                        return;
                    }
                    if let Ok(mut console) = app.tab.console.lock() {
                        match result {
                            Ok(value) if !value.is_empty() => {
                                console.log(devtools::Level::Log, &value)
                            }
                            Ok(_) => {}
                            Err(error) => console.log(devtools::Level::Error, &error),
                        }
                    }
                    if let Some(panel) = &mut app.tab.elements {
                        sync_devtools_panel(
                            panel,
                            &app.tab.network_log,
                            &app.tab.console,
                            &app.tab.performance,
                        );
                    }
                    // The command may have changed cookies or web storage.
                    app.refresh_storage();
                });
                if active {
                    self.redraw();
                }
            }
            UserEvent::FocusChanged {
                tab,
                document,
                focus,
            } => {
                let active = self.tab.id == tab;
                self.with_tab(tab, |app| {
                    if app.tab.document_id != document {
                        return;
                    }
                    app.apply_page_focus(*focus);
                });
                if active {
                    self.frame_key = None;
                    self.redraw();
                }
            }
            UserEvent::DomChanged {
                tab,
                document,
                dom,
                stylesheets,
            } => {
                let active = self.tab.id == tab;
                self.with_tab(tab, |app| {
                    // A newer script run, such as a reload, owns the tab now.
                    if app.tab.document_id != document {
                        return;
                    }
                    app.tab.live_document = Some((document, *dom));
                    app.tab.live_stylesheets = stylesheets;
                    app.tab.page = None;
                    // Relaid out by the next `paint`; until then clicks
                    // hit-test the layout that is still on screen.
                    app.tab.page_layout_stale = true;
                });
                if active {
                    self.frame_key = None;
                    self.redraw();
                }
            }
            UserEvent::AuditFinished { tab, id, report } => {
                self.with_tab(tab, |app| app.audit_finished(id, *report))
            }
            UserEvent::Mcp(request) => self.handle_mcp(request),
        }
    }

    /// Carries out a request from the MCP thread on the active tab, the same
    /// way the matching toolbar action would.
    fn handle_mcp(&mut self, request: crate::mcp_bridge::McpRequest) {
        use crate::mcp_bridge::McpRequest;
        match request {
            McpRequest::WhenIdle(reply) => {
                self.mcp_waiters.push(reply);
                // A frame must be presented before page scripts start.
                self.redraw();
            }
            McpRequest::Navigate(address) => {
                log::info!("MCP navigation to {address}");
                self.tab.suggestion_selected = None;
                self.tab.address = address;
                self.submit_address();
            }
            McpRequest::Back(reply) => {
                let possible = self.tab.error_document || self.tab.browser_state.can_go_back();
                if possible {
                    self.activate(Control::Back);
                }
                let _ = reply.send(possible);
            }
            McpRequest::Forward(reply) => {
                let possible = self.tab.browser_state.can_go_forward();
                if possible {
                    self.activate(Control::Forward);
                }
                let _ = reply.send(possible);
            }
            McpRequest::Reload => self.activate(Control::Reload),
            McpRequest::Closed => self.exit_requested = true,
        }
    }

    /// Whether the active tab has nothing left to do for an MCP client: no
    /// load or reload is in flight and the shown document's scripts have
    /// been handed to its page session.
    fn mcp_tab_idle(&self) -> bool {
        !self.tab.chrome.loading
            && self.tab.reload_completion.is_none()
            && (self.tab.scripts_evaluated || self.tab.loaded_page.is_none())
    }

    /// Answers every waiting MCP client once the active tab is idle.
    fn answer_mcp_waiters(&mut self) {
        if self.mcp_waiters.is_empty() || !self.mcp_tab_idle() {
            return;
        }
        let url = match (&self.tab.failed_address, &self.tab.loaded_page) {
            (Some(failed), _) if self.tab.error_document => failed.clone(),
            (_, Some(page)) if !page.url.is_empty() => page.url.clone(),
            _ => self.tab.address.clone(),
        };
        for waiter in self.mcp_waiters.drain(..) {
            let _ = waiter.send(crate::mcp_bridge::ActivePage {
                tab: self.tab.id,
                document_id: self.tab.document_id,
                url: url.clone(),
                failed: self.tab.error_document,
                page: self.tab.page_events.handle(),
                console: Arc::clone(&self.tab.console),
            });
        }
    }

    fn poll_reloads(&mut self) {
        self.poll_reload();
        let ids: Vec<_> = self.inactive.keys().copied().collect();
        for id in ids {
            self.with_tab(id, |app| app.poll_reload());
        }
    }

    fn begin_loading(&mut self) -> u64 {
        self.tab.loading_id += 1;
        self.tab.chrome.loading = true;
        self.tab.loading_started = Some(Instant::now());
        // The first paint is requested below. The next sample waits a frame
        // so the bar keeps moving without redrawing in a tight loop.
        self.tab.loading_bar_frame = Some(Instant::now() + ANIMATION_FRAME_INTERVAL);
        self.redraw();
        self.tab.loading_id
    }

    fn finish_loading(&mut self, id: u64) {
        if id == self.tab.loading_id {
            self.tab.chrome.loading = false;
            self.tab.chrome.load_progress = 0.0;
            self.tab.loading_started = None;
            self.tab.loading_bar_frame = None;
            self.redraw();
        }
    }

    /// Schedules the next address-bar load sample. Hidden tabs keep their
    /// start time and are not woken until they are selected again.
    fn pump_loading_bar_at(&mut self, now: Instant) -> Option<Instant> {
        if !self.tab.chrome.loading {
            self.tab.loading_bar_frame = None;
            return None;
        }
        let due = self.tab.loading_bar_frame.unwrap_or(now);
        if now < due {
            return Some(due);
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
        let next = now + ANIMATION_FRAME_INTERVAL;
        self.tab.loading_bar_frame = Some(next);
        Some(next)
    }

    fn poll_reload(&mut self) {
        if self
            .tab
            .reload_completion
            .as_ref()
            .is_some_and(|(_, done)| done())
        {
            let (id, _) = self.tab.reload_completion.take().expect("completed reload");
            self.finish_loading(id);
        }
    }

    fn open_find(&mut self) {
        self.dismiss_context_menu();
        self.dismiss_site_info();
        self.close_page_source();
        self.tab.chrome.address_focused = false;
        if let Some(panel) = &mut self.tab.elements {
            panel.storage.blur();
        }
        let find = self.tab.find.get_or_insert_with(FindInPage::default);
        find.focus();
        self.tab.chrome.find_open = true;
        self.tab.find_reveal = true;
        self.tab.page = None;
        self.tab.page_layout = None;
        self.frame_key = None;
        self.redraw();
    }

    fn close_find(&mut self) {
        self.tab.find = None;
        self.find_pressed = None;
        self.tab.chrome.find_open = false;
        self.tab.find_reveal = false;
        self.tab.page = None;
        self.tab.page_layout = None;
        self.frame_key = None;
        self.redraw();
    }

    fn find_step(&mut self, previous: bool) {
        if let Some(find) = &mut self.tab.find {
            find.step(previous);
            find.focused = true;
            self.tab.chrome.address_focused = false;
        }
        self.tab.find_reveal = true;
        self.tab.page = None;
        self.redraw();
    }

    /// Consumes Find input before either address editing or page shortcuts.
    fn find_key(&mut self, key: &Key) -> bool {
        let shortcut = self.modifiers.control_key()
            || (cfg!(target_os = "macos") && self.modifiers.super_key());
        if shortcut && matches!(key,Key::Character(c) if c.eq_ignore_ascii_case("f")) {
            self.open_find();
            return true;
        }
        if self.tab.page_source.is_some() || self.context_menu.is_some() {
            return false;
        }
        if self.tab.elements.is_some()
            && self.tab.find.as_ref().is_some_and(|f| !f.focused)
            && *key == Key::Named(NamedKey::Escape)
        {
            return false;
        }
        if self.tab.find.is_some() && *key == Key::Named(NamedKey::Escape) {
            self.close_find();
            return true;
        }
        let Some(find) = &mut self.tab.find else {
            return false;
        };
        if !find.focused {
            return false;
        }
        if shortcut {
            match key {
                Key::Character(c) if c.eq_ignore_ascii_case("a") => find.select_all(),
                Key::Character(c) if c.eq_ignore_ascii_case("v") => {
                    match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                        Ok(text) => find.insert(&text),
                        Err(error) => log::warn!("Find paste failed: {error}"),
                    }
                }
                // Let existing browser-level shortcuts (address, zoom, Reload) run.
                Key::Character(c)
                    if ["l", "r", "+", "=", "-", "_", "0"]
                        .contains(&c.to_ascii_lowercase().as_str()) =>
                {
                    return false;
                }
                _ => {}
            }
        } else {
            match key {
                Key::Named(NamedKey::Enter) => {
                    self.find_step(self.modifiers.shift_key());
                    return true;
                }
                // Winit reports Space as a named key on macOS, not character text.
                Key::Named(NamedKey::Space) if !self.modifiers.alt_key() => find.insert(" "),
                Key::Named(NamedKey::Backspace) => find.delete(false),
                Key::Named(NamedKey::Delete) => find.delete(true),
                Key::Named(NamedKey::ArrowLeft) => find.move_caret(-1),
                Key::Named(NamedKey::ArrowRight) => find.move_caret(1),
                Key::Named(NamedKey::Home) => find.end(false),
                Key::Named(NamedKey::End) => find.end(true),
                Key::Named(NamedKey::Tab) => {
                    find.focused = false;
                }
                Key::Character(c) if !self.modifiers.alt_key() => find.insert(c),
                _ => {}
            }
        }
        self.tab.find_reveal = true;
        self.tab.page = None;
        self.redraw();
        true
    }

    fn appearance_dark(&self) -> bool {
        self.appearance.is_dark(self.system_dark)
    }

    fn set_appearance(&mut self, appearance: Appearance) {
        self.appearance = appearance;
        self.apply_appearance();
        if let Some(path) = &self.appearance_path
            && let Err(error) = theme_preference::save(path, appearance)
        {
            log::warn!("could not save appearance preference: {error}");
        }
    }

    fn set_system_appearance(&mut self, theme: Option<Theme>) {
        self.system_dark = theme.map(|theme| theme == Theme::Dark);
        self.apply_appearance();
    }

    /// Supplies an existing platform UI font only to browser-owned errors.
    /// Generic CSS font names alone do not register a system font face.
    fn attach_error_font(&self, page: &mut browser::Page) {
        for path in (self.platform.ui_font_files)() {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            if render::OutlineFont::from_web_font_bytes(&bytes).is_none() {
                continue;
            }
            page.resources.fonts = vec![browser::FontResource {
                family: "Browser Error UI".into(),
                weight: (100, 900),
                italic: false,
                url: String::new(),
                bytes: bytes.into(),
            }]
            .into();
            break;
        }
    }

    fn update_error_appearance(&mut self) {
        if !self.tab.error_document {
            return;
        }
        let stylesheet = browser::error_page_stylesheet(self.appearance_dark());
        if let Some(page) = &mut self.tab.loaded_page
            && page.stylesheets.first() != Some(&stylesheet)
        {
            page.stylesheets = vec![stylesheet];
            self.tab.page = None;
            self.tab.page_layout = None;
            self.frame_key = None;
        }
    }

    fn apply_appearance(&mut self) {
        self.update_error_appearance();
        let dark = self.appearance_dark();
        // Pages follow the browser's appearance: sites that opted in to the
        // color-scheme client hint get it on their next load, and every
        // page restyles for `prefers-color-scheme`.
        self.client_hints.set_prefers_dark(dark);
        if self.tab.chrome.dark != dark {
            self.tab.chrome.dark = dark;
            // The page restyles, so its layout and bitmap are rebuilt.
            self.tab.page_layout_stale = true;
            self.tab.page = None;
            for tab in self.inactive.values_mut() {
                tab.chrome.dark = dark;
                tab.page_layout_stale = true;
                tab.page = None;
            }
            self.frame_key = None;
        }
        self.redraw();
    }

    fn redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
        if let Some(window) = &self.devtools_window {
            window.request_redraw();
        }
    }

    /// Page-owned DevTools data is restored when the shared native window changes tabs.
    fn ensure_devtools_panel(&mut self) {
        if self.tab.devtools_panel.is_none() {
            let html = self.tab.loaded_page.as_ref().map(|page| page.html.as_str());
            self.tab.devtools_panel = Some(ElementsPanel::new(html));
        }
        if let Some(panel) = &mut self.tab.devtools_panel {
            panel.set_console_prompt(self.tab.console_input.text().to_owned());
        }
    }

    fn sync_navigation_controls(&mut self) {
        self.tab.chrome.can_go_back = self.tab.browser_state.can_go_back()
            || (self.tab.error_document && self.tab.browser_state.current_url().is_some());
        self.tab.chrome.can_go_forward = self.tab.browser_state.can_go_forward();
    }

    fn request_devtools(&mut self) {
        if let Some(proxy) = &self.proxy {
            let _ = proxy.send_event(UserEvent::OpenDevtools {
                tab: self.tab.id,
                document: self.tab.document_id,
            });
        } else {
            self.toggle_elements();
        }
    }

    fn close_devtools_window(&mut self) {
        if self.devtools_window.take().is_some() {
            self.devtools_surface = None;
            self.tab.devtools_panel = None;
            self.devtools_cursor = None;
            log::info!("DevTools window closed");
        }
    }

    fn paint_devtools(&mut self) {
        let Some(window) = &self.devtools_window else {
            return;
        };
        window.set_title(&format!("BYUI Browser DevTools — {}", self.tab.title));
        let size = window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return;
        };
        let scale = window.scale_factor();
        let Some(mut pixmap) = Pixmap::new(width.get(), height.get()) else {
            return;
        };
        self.draw_devtools(&mut pixmap, scale);
        let Some(surface) = &mut self.devtools_surface else {
            return;
        };
        if let Err(error) = surface.resize(width, height) {
            log::warn!("failed to resize DevTools window surface: {error}");
            return;
        }
        let Ok(mut buffer) = surface.buffer_mut() else {
            return;
        };
        for (destination, source) in buffer.iter_mut().zip(pixmap.pixels()) {
            *destination = (u32::from(source.red()) << 16)
                | (u32::from(source.green()) << 8)
                | u32::from(source.blue());
        }
        if let Err(error) = buffer.present() {
            log::warn!("failed to present DevTools window: {error}");
        }
    }

    fn draw_devtools(&mut self, pixmap: &mut Pixmap, scale: f64) {
        let dark = self.appearance_dark();
        let background = if dark {
            toolbar::palette(dark).panel
        } else {
            tiny_skia::Color::from_rgba8(249, 250, 251, 255)
        };
        pixmap.fill(background);
        if let Some(panel) = &mut self.tab.devtools_panel {
            sync_devtools_panel(
                panel,
                &self.tab.network_log,
                &self.tab.console,
                &self.tab.performance,
            );
            panel.draw(
                pixmap,
                scale,
                dark,
                self.devtools_cursor,
                self.font.as_ref(),
                self.source_font.as_ref(),
            );
        }
    }

    /// Accepts a successfully loaded document and records one visit.
    ///
    /// Navigation calls this only after loading succeeds. Repaints, Reload,
    /// and the error page for a failed load must not call it.
    fn page_loaded(&mut self, url: &str, page: browser::Page) {
        self.page_loaded_with_behavior(url, page, NavigationBehavior::Auto);
    }

    fn record_page_resources(&mut self, url: &str, page: &browser::Page) {
        let Ok(base) = Url::parse(url) else {
            return;
        };
        let document = html::parse_raw_html(&page.html);
        let mut stylesheet_index = 0;
        let mut script_index = 0;
        let nodes = (0..)
            .map(html::NodeID::new)
            .map_while(|id| document.get_node(id).map(|node| (id, node)));
        for (_id, node) in nodes {
            let html::NodeKind::Element(element) = node.get_kind() else {
                continue;
            };
            let attributes = element.get_attributes();
            let resource = match element.get_name().as_str() {
                "link"
                    if attributes.iter().any(|attribute| {
                        attribute.get_name().eq_ignore_ascii_case("rel")
                            && attribute
                                .get_value()
                                .split_ascii_whitespace()
                                .any(|value| value.eq_ignore_ascii_case("stylesheet"))
                    }) =>
                {
                    let reference = attributes
                        .iter()
                        .find(|attribute| attribute.get_name().eq_ignore_ascii_case("href"))
                        .map(|attribute| attribute.get_value().as_str());
                    let loaded = stylesheet_index < page.stylesheets.len();
                    stylesheet_index += 1;
                    reference.map(|reference| {
                        (
                            reference,
                            devtools::network::ResourceType::Stylesheet,
                            loaded,
                        )
                    })
                }
                "style" => {
                    let inline = format!("{url}#inline-style-{stylesheet_index}");
                    stylesheet_index += 1;
                    self.tab
                        .network_log
                        .record(devtools::network::RequestEntry::new(
                            inline,
                            Some(200),
                            devtools::network::ResourceType::Stylesheet,
                            0,
                        ));
                    None
                }
                "script" => {
                    let reference = attributes
                        .iter()
                        .find(|attribute| attribute.get_name().eq_ignore_ascii_case("src"))
                        .map(|attribute| attribute.get_value().as_str());
                    let loaded = script_index < page.scripts.len();
                    script_index += 1;
                    reference.map(|reference| {
                        (reference, devtools::network::ResourceType::Script, loaded)
                    })
                }
                _ => None,
            };
            let Some((reference, kind, loaded)) = resource else {
                if element.get_name().as_str() == "script"
                    && !attributes
                        .iter()
                        .any(|attribute| attribute.get_name().eq_ignore_ascii_case("src"))
                {
                    let inline = format!("{url}#inline-script-{}", script_index.saturating_sub(1));
                    self.tab
                        .network_log
                        .record(devtools::network::RequestEntry::new(
                            inline,
                            Some(200),
                            devtools::network::ResourceType::Script,
                            0,
                        ));
                }
                continue;
            };
            let resolved = base
                .join(reference)
                .map(|resolved| resolved.to_string())
                .unwrap_or_else(|_| reference.to_owned());
            self.tab
                .network_log
                .record(devtools::network::RequestEntry::new(
                    resolved,
                    loaded.then_some(200),
                    kind,
                    0,
                ));
        }
    }

    fn page_loaded_with_behavior(
        &mut self,
        url: &str,
        page: browser::Page,
        behavior: NavigationBehavior,
    ) {
        log::debug!("page displayed: {url}");
        if behavior != NavigationBehavior::Reload {
            self.address_history.record(url);
        }
        self.tab.document_id += 1;
        self.alerts.set_document(self.tab.id, self.tab.document_id);
        self.tab.page_events.unload();
        self.tab.title = crate::tabs::page_title(&page, url);
        self.tab.error_document = false;
        self.tab.failed_address = None;
        self.tab.loaded_page = Some(page);
        self.tab.animation_clock = None;
        self.tab.next_animation_frame = None;
        self.tab.selection = None;
        self.tab.selector_state = css::SelectorState::default();
        self.tab.page_focus = crate::content::PageFocus::default();
        self.tab.control_scroll = None;
        self.refresh_devtools_document();
        if let Ok(mut console) = self.tab.console.lock() {
            console.clear();
        }
        self.tab.console_input.reset();
        self.clear_performance();
        self.tab
            .network_log
            .record(devtools::network::RequestEntry::new(
                url,
                Some(200),
                devtools::network::ResourceType::Document,
                0,
            ));
        if let Some(page) = self.tab.loaded_page.clone() {
            self.record_page_resources(url, &page);
        }
        if let Some(panel) = &mut self.tab.devtools_panel {
            sync_devtools_panel(
                panel,
                &self.tab.network_log,
                &self.tab.console,
                &self.tab.performance,
            );
        }
        self.tab.find_reveal = self.tab.find.is_some();
        // Scripts of the new document run after its first frame is presented.
        self.tab.scripts_evaluated = false;
        self.frame_key = None;
        if behavior != NavigationBehavior::History
            && let Some(previous) = self.tab.history_rollback.take()
        {
            self.tab.browser_state = previous;
        }
        match behavior {
            NavigationBehavior::Auto | NavigationBehavior::NewTab { .. } => {
                self.tab.browser_state.record_visit(url)
            }
            NavigationBehavior::Replace => self.tab.browser_state.replace_current(url),
            NavigationBehavior::Reload | NavigationBehavior::History => {}
        }
        if behavior == NavigationBehavior::History {
            self.tab.history_rollback = None;
        }
        self.tab.address = url.to_owned();
        self.tab.address_before_edit = self.tab.address.clone();
        self.tabs.update_url(self.tab.id, &self.tab.address);
        self.sync_navigation_controls();
        self.tab.chrome.address_caret = self.tab.address.len();
        self.tab.chrome.address_anchor = None;
        self.tab.chrome.address_focused = false;
        self.tab.page = None;
        self.tab.page_layout = None;
        self.tab.scroll_y = 0.0;
        self.redraw();
    }

    /// Replaces synthetic resource rows with completed controller diagnostics.
    fn record_network_diagnostics(&mut self, events: &[NetworkEvent]) {
        #[derive(Default)]
        struct RequestTiming {
            url: String,
            started: Option<Instant>,
            queue_started: Option<Instant>,
            queue_ms: Option<u64>,
            transport_started: Option<Instant>,
            headers_ms: Option<u64>,
            status: Option<u16>,
            method: String,
            request_headers: Vec<(String, String)>,
            response_headers: Vec<(String, String)>,
        }

        let mut requests: HashMap<u64, RequestTiming> = HashMap::new();
        let mut completed = Vec::new();
        for event in events {
            let request = requests.entry(event.request_id).or_default();
            request.url = event.url.clone();
            request.status = event.status.or(request.status);
            if let Some(method) = &event.method {
                request.method = method.clone();
            }
            if !event.request_headers.is_empty() {
                request.request_headers = event.request_headers.clone();
            }
            if !event.response_headers.is_empty() {
                request.response_headers = event.response_headers.clone();
            }
            match event.phase {
                NetworkPhase::Started => request.started = Some(event.at),
                NetworkPhase::QueueStarted => request.queue_started = Some(event.at),
                NetworkPhase::QueueAdmitted => {
                    request.queue_ms = request.queue_started.map(|started| {
                        event.at.saturating_duration_since(started).as_millis() as u64
                    });
                }
                NetworkPhase::TransportStarted => request.transport_started = Some(event.at),
                NetworkPhase::ResponseHeaders => {
                    request.headers_ms = request.transport_started.map(|started| {
                        event.at.saturating_duration_since(started).as_millis() as u64
                    });
                }
                NetworkPhase::Completed | NetworkPhase::Failed | NetworkPhase::Aborted => {
                    completed.push((event.request_id, event.at, event.status));
                }
                _ => {}
            }
        }
        if completed.is_empty() {
            return;
        }
        completed.sort_by_key(|(_, ended, _)| *ended);
        self.tab.network_log.clear();
        for (index, (id, ended, terminal_status)) in completed.into_iter().enumerate() {
            let Some(request) = requests.remove(&id) else {
                continue;
            };
            let duration_ms = request
                .started
                .map(|started| ended.saturating_duration_since(started).as_millis() as u64)
                .unwrap_or_default();
            let resource_type = if index == 0 {
                devtools::network::ResourceType::Document
            } else {
                resource_type_for_url(&request.url)
            };
            self.tab.network_log.record(
                devtools::network::RequestEntry::new(
                    request.url,
                    terminal_status.or(request.status),
                    resource_type,
                    duration_ms,
                )
                .with_network_timing(request.queue_ms, request.headers_ms)
                .with_details(devtools::network::RequestDetails {
                    method: if request.method.is_empty() {
                        "GET".to_owned()
                    } else {
                        request.method
                    },
                    request_headers: request.request_headers,
                    response_headers: request.response_headers,
                    ..Default::default()
                }),
            );
        }
    }

    fn begin_address_edit(&mut self) {
        if let Some(find) = &mut self.tab.find {
            find.focused = false;
        }
        if let Some(panel) = &mut self.tab.elements {
            panel.storage.blur();
        }
        self.tab.address_before_edit = self.tab.address.clone();
        self.select_all_address();
        self.tab.chrome.address_focused = true;
        self.redraw();
    }

    fn cancel_address_edit(&mut self) {
        self.tab.suggestions.clear();
        self.tab.suggestion_selected = None;
        self.frame_key = None;
        self.tab.address = self.tab.address_before_edit.clone();
        self.tab.chrome.address_caret = self.tab.address.len();
        self.tab.chrome.address_anchor = None;
        self.tab.chrome.address_focused = false;
        self.redraw();
    }

    fn submit_address(&mut self) {
        if let Some(index) = self.tab.suggestion_selected.take()
            && let Some((_, target, tab)) = self.tab.suggestions.get(index).cloned()
        {
            self.tab.suggestions.clear();
            if let Some(id) = tab {
                self.cancel_address_edit();
                self.switch_tab(id);
                return;
            }
            self.tab.address = target;
        }
        self.tab.suggestions.clear();
        self.frame_key = None;
        let address = self.tab.address.trim().to_owned();
        self.tab.address = address.clone();
        self.tab.chrome.address_caret = self.tab.address.len();
        self.tab.chrome.address_anchor = None;
        self.tab.chrome.address_focused = false;
        if address == "byui://welcome" {
            // Bump the id so an older load still in flight cannot replace it.
            log::debug!("address submitted: {address}");
            log::debug!("navigating to {address}");
            self.tab.navigation_id += 1;
            let id = self.begin_loading();
            self.finish_loading(id);
            self.tab.navigation_loading = None;
            self.page_loaded(&address, browser::welcome_page());
        } else {
            log::debug!("address submitted: {address}");
            self.start_navigation(&address);
        }
        self.redraw();
    }

    /// Loads `address` on the background loader. The result comes back as a
    /// [`UserEvent::Navigated`]; the UI keeps showing the current page until
    /// then.
    fn start_navigation(&mut self, address: &str) {
        self.start_navigation_from(address, NavigationBehavior::Auto, None);
    }

    fn start_navigation_with_behavior(&mut self, address: &str, behavior: NavigationBehavior) {
        let initiating_document = self
            .tab
            .loaded_page
            .as_ref()
            .and_then(|page| net::Url::parse(&page.url).ok());
        self.start_navigation_from(address, behavior, initiating_document);
    }

    fn start_navigation_from(
        &mut self,
        address: &str,
        behavior: NavigationBehavior,
        initiating_document: Option<net::Url>,
    ) {
        if behavior != NavigationBehavior::History
            && let Some(previous) = self.tab.history_rollback.take()
        {
            self.tab.browser_state = previous;
        }
        self.tab.navigation_id += 1;
        let id = self.tab.navigation_id;
        let loading = self.begin_loading();
        let (Some(loader), Some(proxy)) = (&self.loader, self.proxy.clone()) else {
            log::warn!("navigation to {address} unavailable: page loader is not running");
            self.finish_loading(loading);
            self.tab.navigation_loading = None;
            if behavior == NavigationBehavior::History
                && let Some(previous) = self.tab.history_rollback.take()
            {
                self.tab.browser_state = previous;
            }
            return;
        };
        self.tab.navigation_loading = Some((id, loading));
        log::debug!("navigating to {address}");
        let tab = self.tab.id;
        let redirect_proxy = proxy.clone();
        loader.load_with_redirects_from(
            address,
            initiating_document,
            move |url| {
                let _ = redirect_proxy.send_event(UserEvent::Redirected { tab, id, url });
            },
            move |navigation| {
                // A closed event loop means the app is exiting; nothing to do.
                let _ = proxy.send_event(UserEvent::Navigated {
                    tab,
                    id,
                    navigation,
                    behavior,
                });
            },
        );
    }

    /// Shows the target of a redirect in the address bar while the load that
    /// followed it is still in flight, so a chain of redirects is visible hop
    /// by hop. Ignored for superseded navigations and while the user is
    /// editing the address.
    fn navigation_redirected(&mut self, id: u64, url: &str) {
        if id != self.tab.navigation_id
            || !matches!(self.tab.navigation_loading, Some((loading, _)) if loading == id)
            || self.tab.chrome.address_focused
        {
            return;
        }
        log::debug!("navigation redirected to {url}");
        self.tab.address = url.to_owned();
        self.tab.address_before_edit = self.tab.address.clone();
        self.tab.chrome.address_caret = self.tab.address.len();
        self.tab.chrome.address_anchor = None;
        self.frame_key = None;
        self.redraw();
    }

    /// Applies a finished load. A failure shows the built-in error page and
    /// leaves the typed address in the bar; it is not recorded as a visit.
    fn navigation_finished(
        &mut self,
        id: u64,
        navigation: browser::Navigation,
        behavior: NavigationBehavior,
    ) {
        if id != self.tab.navigation_id {
            return;
        }
        if let Some((navigation_id, loading)) = self.tab.navigation_loading
            && navigation_id == id
        {
            self.tab.navigation_loading = None;
            self.finish_loading(loading);
        }
        if behavior == NavigationBehavior::History
            && navigation.result.is_err()
            && let Some(previous) = self.tab.history_rollback.take()
        {
            self.tab.browser_state = previous;
            self.sync_navigation_controls();
            self.record_performance(navigation.timeline);
            self.redraw();
            return;
        }
        match navigation.result {
            Ok(page) => {
                log::debug!(
                    "loaded {} ({} bytes of html)",
                    navigation.address,
                    page.html.len()
                );
                self.page_loaded_with_behavior(&navigation.address, page, behavior)
            }
            Err(error) => {
                // `browser::load` already logged the failure at error level.
                log::debug!("showing error page for {}: {error}", navigation.address);
                self.tab.document_id += 1;
                self.alerts.set_document(self.tab.id, self.tab.document_id);
                self.tab.page_events.unload();
                let mut page = browser::error_page(&navigation.address, &error);
                self.attach_error_font(&mut page);
                page.stylesheets = vec![browser::error_page_stylesheet(self.appearance_dark())];
                self.tab.error_document = true;
                self.tab.failed_address = Some(navigation.address.clone());
                self.tab.title = crate::tabs::page_title(&page, &navigation.address);
                self.tab.loaded_page = Some(page);
                self.tab.animation_clock = None;
                self.tab.next_animation_frame = None;
                self.refresh_devtools_document();
                self.clear_performance();
                self.tab
                    .network_log
                    .record(devtools::network::RequestEntry::new(
                        &navigation.address,
                        None,
                        devtools::network::ResourceType::Document,
                        0,
                    ));
                if let Some(panel) = &mut self.tab.devtools_panel {
                    sync_devtools_panel(
                        panel,
                        &self.tab.network_log,
                        &self.tab.console,
                        &self.tab.performance,
                    );
                }
                self.tab.find_reveal = self.tab.find.is_some();
                self.tab.scripts_evaluated = false;
                self.frame_key = None;
                self.tab.page = None;
                self.tab.page_layout = None;
                self.tab.scroll_y = 0.0;
                if behavior == NavigationBehavior::History
                    && let Some(previous) = self.tab.history_rollback.take()
                {
                    self.tab.browser_state = previous;
                }
                self.sync_navigation_controls();
                self.redraw();
            }
        }
        self.record_network_diagnostics(&navigation.network_events);
        if let Some(panel) = &mut self.tab.devtools_panel {
            sync_devtools_panel(
                panel,
                &self.tab.network_log,
                &self.tab.console,
                &self.tab.performance,
            );
        }
        // Replace coarse loader download spans with phases emitted by `net`.
        // Parse, style, layout, paint, and script events remain unchanged.
        let mut timeline = navigation.timeline;
        timeline.retain(|event| event.category != EventCategory::Network);
        timeline.extend(network_phase_timeline(&navigation.network_events));
        self.record_performance(timeline);
    }

    /// Starts a fresh Performance timeline for a newly shown page.
    fn clear_performance(&mut self) {
        if let Ok(mut performance) = self.tab.performance.lock() {
            performance.clear();
        }
    }

    /// Adds `events` to the Performance tab's timeline.
    fn record_performance(&self, events: impl IntoIterator<Item = TimelineEvent>) {
        record_events(&self.tab.performance, events);
    }

    fn key_input(&mut self, event: KeyEvent) {
        if event.state == ElementState::Pressed {
            if self.tab.console_input.focused {
                if let Some(source) = self.tab.console_input.key(&event.logical_key.as_ref()) {
                    if let Ok(mut console) = self.tab.console.lock() {
                        console.log(devtools::Level::Log, &format!("> {source}"));
                    }
                    match self.tab.page_events.evaluate_console(source) {
                        Ok(receiver) => {
                            let proxy = self.proxy.clone();
                            let tab = self.tab.id;
                            let document = self.tab.document_id;
                            thread::spawn(move || {
                                let result = receiver
                                    .recv_timeout(Duration::from_secs(10))
                                    .unwrap_or_else(|_| {
                                        Err("page session did not respond".to_owned())
                                    });
                                if let Some(proxy) = proxy {
                                    let _ = proxy.send_event(UserEvent::ConsoleCommandCompleted {
                                        tab,
                                        document,
                                        result,
                                    });
                                }
                            });
                        }
                        Err(error) => {
                            if let Ok(mut console) = self.tab.console.lock() {
                                console.log(devtools::Level::Error, &error);
                            }
                        }
                    }
                }
                let prompt = self.tab.console_input.text().to_owned();
                if let Some(panel) = &mut self.tab.elements {
                    panel.set_console_prompt(prompt.clone());
                }
                if let Some(panel) = &mut self.tab.devtools_panel {
                    panel.set_console_prompt(prompt);
                }
                self.redraw();
                return;
            }
            self.key_down(event.logical_key.as_ref());
        }
    }

    /// Converts winit's logical key into the UI Events `KeyboardEvent.key`
    /// value used by page scripts.
    fn page_key_name(key: &Key<&str>) -> String {
        match key {
            Key::Character(value) => (*value).to_owned(),
            Key::Named(NamedKey::Space) => " ".into(),
            Key::Named(value) => format!("{value:?}"),
            Key::Dead(value) => value.map_or_else(|| "Dead".into(), |value| value.to_string()),
            Key::Unidentified(_) => "Unidentified".into(),
        }
    }

    /// Converts winit's physical key debug name into the UI Events `code`
    /// value. The enum's code variants intentionally use the same names.
    fn page_key_code(event: &KeyEvent) -> String {
        let value = format!("{:?}", event.physical_key);
        value
            .strip_prefix("Code(")
            .and_then(|value| value.strip_suffix(')'))
            .unwrap_or(&value)
            .to_owned()
    }

    /// Copies, cuts, or pastes (`"c"`, `"x"`, `"v"`) with the page's
    /// focused text control and the system clipboard.
    fn page_clipboard(&mut self, command: &str) {
        let focus = self.tab.page_events.focus();
        let Some(state) = focus.text else {
            return;
        };
        match command.to_ascii_lowercase().as_str() {
            "c" => {
                if let Some(text) = state.selected_text()
                    && let Err(error) = arboard::Clipboard::new()
                        .and_then(|mut clipboard| clipboard.set_text(text.to_owned()))
                {
                    log::warn!("failed to copy from the page field: {error}");
                }
            }
            "x" => {
                if let Some(text) = self.tab.page_events.cut()
                    && let Err(error) =
                        arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text))
                {
                    log::warn!("failed to cut from the page field: {error}");
                }
            }
            "v" => match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
                Ok(text) => self.tab.page_events.insert_text(text),
                Err(error) => log::warn!("failed to paste into the page field: {error}"),
            },
            _ => {}
        }
    }

    /// Applies browser shortcuts and address-field editing for a pressed key.
    fn key_down(&mut self, key: Key<&str>) {
        let modifiers = self.modifiers;
        // Command is the shortcut modifier on macOS; Control works everywhere.
        let shortcut =
            modifiers.control_key() || (cfg!(target_os = "macos") && modifiers.super_key());
        if shortcut && let Key::Character(character) = key {
            match character.to_ascii_lowercase().as_str() {
                "+" | "=" => {
                    self.set_page_zoom(self.tab.page_zoom + PAGE_ZOOM_STEP);
                    return;
                }
                "-" | "_" => {
                    self.set_page_zoom(self.tab.page_zoom - PAGE_ZOOM_STEP);
                    return;
                }
                "0" => {
                    self.set_page_zoom(1.0);
                    return;
                }
                "l" => {
                    self.begin_address_edit();
                    return;
                }
                "r" => {
                    self.activate(Control::Reload);
                    return;
                }
                "a" if self.tab.chrome.address_focused => {
                    self.select_all_address();
                    self.redraw();
                    return;
                }
                "c" if self.tab.chrome.address_focused => {
                    // Copy the selection, or the whole address when nothing
                    // is selected.
                    let text = self
                        .tab
                        .chrome
                        .address_selection(&self.tab.address)
                        .map_or(self.tab.address.as_str(), |(start, end)| {
                            &self.tab.address[start..end]
                        })
                        .to_owned();
                    if let Err(error) =
                        arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text))
                    {
                        log::warn!("failed to copy the address: {error}");
                    }
                    return;
                }
                "c" | "x" | "v"
                    if self.page_has_keyboard_focus() && self.tab.page_focus.text.is_some() =>
                {
                    self.page_clipboard(character);
                    return;
                }
                "a" if !self.tab.chrome.address_focused => {
                    self.tab.selection = self
                        .tab
                        .page_layout
                        .as_ref()
                        .and_then(|layout| layout.select_all_range());
                    if let Some(layout) = &self.tab.page_layout {
                        layout.set_selection(self.tab.selection);
                    }
                    self.tab.page = None;
                    self.frame_key = None;
                    self.redraw();
                    return;
                }
                "c" if !self.tab.chrome.address_focused => {
                    let text = self
                        .tab
                        .page_layout
                        .as_ref()
                        .map(|layout| layout.selected_text())
                        .unwrap_or_default();
                    if !text.is_empty()
                        && let Err(error) = arboard::Clipboard::new()
                            .and_then(|mut clipboard| clipboard.set_text(text))
                    {
                        log::warn!("failed to copy page selection: {error}");
                    }
                    return;
                }
                "x" if self.tab.chrome.address_focused => {
                    if let Some((start, end)) = self.tab.chrome.address_selection(&self.tab.address)
                    {
                        let text = self.tab.address[start..end].to_owned();
                        match arboard::Clipboard::new()
                            .and_then(|mut clipboard| clipboard.set_text(text))
                        {
                            Ok(()) => self.delete_address_text(false),
                            Err(error) => log::warn!("failed to cut address: {error}"),
                        }
                    }
                    return;
                }
                "v" if self.tab.chrome.address_focused => {
                    match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
                        Ok(text) => self.insert_address_text(&text),
                        Err(error) => log::warn!("failed to paste into the address: {error}"),
                    }
                    return;
                }
                _ => {}
            }
        }
        if !self.tab.chrome.address_focused {
            return;
        }
        match key {
            Key::Named(NamedKey::Space) if !shortcut => self.insert_address_text(" "),
            Key::Named(NamedKey::Escape) if !self.tab.suggestions.is_empty() => {
                self.tab.suggestions.clear();
                self.tab.suggestion_selected = None;
                self.frame_key = None;
                self.redraw();
            }
            Key::Named(NamedKey::Enter) => self.submit_address(),
            Key::Named(NamedKey::Escape) => self.cancel_address_edit(),
            Key::Named(NamedKey::Backspace | NamedKey::Delete) => {
                let forward = key == Key::Named(NamedKey::Delete);
                if self
                    .tab
                    .chrome
                    .address_selection(&self.tab.address)
                    .is_none()
                {
                    let movement = if cfg!(target_os = "macos") && modifiers.super_key() {
                        Some(if forward {
                            CaretMove::End
                        } else {
                            CaretMove::Start
                        })
                    } else if modifiers.control_key()
                        || (cfg!(target_os = "macos") && modifiers.alt_key())
                    {
                        Some(if forward {
                            CaretMove::WordRight
                        } else {
                            CaretMove::WordLeft
                        })
                    } else {
                        None
                    };
                    if let Some(movement) = movement {
                        let anchor = self.address_caret();
                        self.move_address_caret(movement);
                        self.tab.chrome.address_anchor = Some(anchor);
                    }
                }
                self.delete_address_text(forward);
            }
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowUp)
                if !self.tab.suggestions.is_empty() =>
            {
                let count = self.tab.suggestions.len();
                let next = if key == Key::Named(NamedKey::ArrowDown) {
                    self.tab.suggestion_selected.map_or(0, |i| (i + 1) % count)
                } else {
                    self.tab
                        .suggestion_selected
                        .map_or(count - 1, |i| (i + count - 1) % count)
                };
                self.tab.suggestion_selected = Some(next);
                self.frame_key = None;
                self.redraw();
            }
            Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight)
                if modifiers.control_key()
                    || (cfg!(target_os = "macos") && modifiers.alt_key()) =>
            {
                self.move_address_caret(if key == Key::Named(NamedKey::ArrowLeft) {
                    CaretMove::WordLeft
                } else {
                    CaretMove::WordRight
                });
            }
            // Command+Left/Right jump to the ends on macOS, like Home/End.
            Key::Named(NamedKey::ArrowLeft)
                if cfg!(target_os = "macos") && modifiers.super_key() =>
            {
                self.move_address_caret(CaretMove::Start)
            }
            Key::Named(NamedKey::ArrowRight)
                if cfg!(target_os = "macos") && modifiers.super_key() =>
            {
                self.move_address_caret(CaretMove::End)
            }
            Key::Named(NamedKey::ArrowLeft) => self.move_address_caret(CaretMove::Left),
            Key::Named(NamedKey::ArrowRight) => self.move_address_caret(CaretMove::Right),
            Key::Named(NamedKey::Home | NamedKey::ArrowUp) => {
                self.move_address_caret(CaretMove::Start)
            }
            Key::Named(NamedKey::End | NamedKey::ArrowDown) => {
                self.move_address_caret(CaretMove::End)
            }
            Key::Character(character)
                if !modifiers.control_key() && !modifiers.alt_key() && !modifiers.super_key() =>
            {
                self.insert_address_text(character);
            }
            _ => {}
        }
    }

    /// Caret position clamped to a character boundary of the address.
    fn address_caret(&self) -> usize {
        toolbar::floor_char_boundary(&self.tab.address, self.tab.chrome.address_caret)
    }

    /// Selects the whole address, leaving the caret at its end.
    fn select_all_address(&mut self) {
        self.tab.chrome.address_anchor = Some(0);
        self.tab.chrome.address_caret = self.tab.address.len();
    }

    /// Deletes the selected address text, if any, leaving the caret where it
    /// was, and clears the selection. Returns whether text was selected.
    fn delete_address_selection(&mut self) -> bool {
        let selection = self.tab.chrome.address_selection(&self.tab.address);
        self.tab.chrome.address_anchor = None;
        let Some((start, end)) = selection else {
            return false;
        };
        self.tab.address.replace_range(start..end, "");
        self.tab.chrome.address_caret = start;
        true
    }

    /// Types `text` at the caret, replacing the selection if there is one.
    ///
    /// Control characters such as the newlines of a multi-line paste are
    /// dropped, since an address is a single line.
    fn insert_address_text(&mut self, text: &str) {
        self.delete_address_selection();
        let text: String = text
            .chars()
            .filter(|character| !character.is_control())
            .collect();
        let caret = self.address_caret();
        self.tab.address.insert_str(caret, &text);
        self.tab.chrome.address_caret = caret + text.len();
        self.refresh_address_suggestions();
        self.redraw();
    }

    /// Deletes the character after the caret when `forward`, else the one
    /// before it; selected text is deleted instead.
    fn delete_address_text(&mut self, forward: bool) {
        if !self.delete_address_selection() {
            let caret = self.address_caret();
            if forward {
                if caret < self.tab.address.len() {
                    self.tab.address.remove(caret);
                }
                self.tab.chrome.address_caret = caret;
            } else if let Some(previous) = self.tab.address[..caret].chars().next_back() {
                let start = caret - previous.len_utf8();
                self.tab.address.remove(start);
                self.tab.chrome.address_caret = start;
            }
        }
        self.refresh_address_suggestions();
        self.redraw();
    }

    /// Moves the caret, collapsing a selection first. Left and Right collapse
    /// a selection to its start or end without moving further, as text
    /// fields on every platform do.
    fn move_address_caret(&mut self, movement: CaretMove) {
        let caret = self.address_caret();
        let selection = self.tab.chrome.address_selection(&self.tab.address);
        let extending = self.modifiers.shift_key();
        if extending {
            self.tab.chrome.address_anchor.get_or_insert(caret);
        } else {
            self.tab.chrome.address_anchor = None;
        }
        let selection = if extending { None } else { selection };
        self.tab.chrome.address_caret = match (movement, selection) {
            (CaretMove::WordLeft, Some((start, _))) => start,
            (CaretMove::WordRight, Some((_, end))) => end,
            (CaretMove::WordLeft, None) => word_boundary(&self.tab.address, caret, false),
            (CaretMove::WordRight, None) => word_boundary(&self.tab.address, caret, true),
            (CaretMove::Start, _) => 0,
            (CaretMove::End, _) => self.tab.address.len(),
            (CaretMove::Left, Some((start, _))) => start,
            (CaretMove::Right, Some((_, end))) => end,
            (CaretMove::Left, None) => self.tab.address[..caret]
                .chars()
                .next_back()
                .map_or(caret, |previous| caret - previous.len_utf8()),
            (CaretMove::Right, None) => self.tab.address[caret..]
                .chars()
                .next()
                .map_or(caret, |next| caret + next.len_utf8()),
        };
        log::trace!("address caret moved to {}", self.tab.chrome.address_caret);
        self.redraw();
    }

    /// Offers saved visits, session history, and open tabs without remote requests.
    fn refresh_address_suggestions(&mut self) {
        let query = self.tab.address.trim().to_lowercase();
        let mut rows = Vec::new();
        if !query.is_empty() {
            for entry in self.tab_entries() {
                if entry.0 == self.tab.id {
                    continue;
                }
                if let Some(tab) = self.tab_state(entry.0) {
                    let url = tab.browser_state.current_url().unwrap_or(&tab.address);
                    if url.to_lowercase().contains(&query)
                        || tab.title.to_lowercase().contains(&query)
                    {
                        rows.push((
                            format!("{} — Switch to tab", tab.title),
                            url.to_owned(),
                            Some(tab.id),
                        ));
                    }
                }
            }
            for url in self.address_history.urls().iter().rev() {
                if url.to_lowercase().contains(&query)
                    && !rows.iter().any(|(_, target, _)| target == url)
                {
                    rows.push((url.clone(), url.clone(), None));
                }
            }
            for tab in std::iter::once(&self.tab).chain(self.inactive.values()) {
                for url in tab.browser_state.visited_urls().iter().rev() {
                    if url.to_lowercase().contains(&query)
                        && !rows.iter().any(|(_, target, _)| target == url)
                    {
                        rows.push((url.clone(), url.clone(), None));
                    }
                }
            }
            rows.truncate(6);
            let search = format!(
                "https://www.google.com/search?q={}",
                self.tab
                    .address
                    .trim()
                    .bytes()
                    .map(|b| format!("%{b:02X}"))
                    .collect::<String>()
            );
            rows.push((
                format!("Search Google for {}", self.tab.address.trim()),
                search,
                None,
            ));
        }
        self.tab.suggestions = rows;
        self.tab.suggestion_selected = None;
        self.frame_key = None;
    }

    /// Returns the address byte offset under the pointer, for placing the
    /// caret where the user presses or drags in the address field.
    fn address_offset_under_pointer(&self) -> Option<usize> {
        let window = self.window.as_ref()?;
        let (x, _) = self.cursor?;
        let scale = window.scale_factor();
        let width = window.inner_size().to_logical::<f64>(scale).width;
        Some(toolbar::address_offset_at(
            x,
            width,
            scale as f32,
            self.font.as_ref(),
            &self.tab.address,
        ))
    }

    /// Starts a press in the address field at byte `offset`: focuses the
    /// field and puts the caret there, ready for a drag to extend the
    /// selection.
    #[cfg(test)]
    fn press_address_at(&mut self, offset: usize) {
        self.press_address(offset, false);
    }

    /// Starts a press in the address field. A `double` press (the second
    /// click of a double-click) selects the whole address; otherwise it
    /// focuses the field and puts the caret at `offset`, ready for a drag.
    fn press_address(&mut self, offset: usize, double: bool) {
        let was_focused = self.tab.chrome.address_focused;
        if !was_focused {
            if let Some(find) = &mut self.tab.find {
                find.focused = false;
            }
            self.tab.address_before_edit = self.tab.address.clone();
            self.tab.chrome.address_focused = true;
        }
        let offset = toolbar::floor_char_boundary(&self.tab.address, offset);
        self.tab.chrome.address_anchor = Some(offset);
        self.tab.chrome.address_caret = offset;
        self.address_press = Some(AddressPress {
            was_focused,
            dragged: false,
            double,
        });
        if double {
            self.select_all_address();
        }
        self.redraw();
    }

    /// Moves the dragging end of the address selection to byte `offset`
    /// while a press in the field is held.
    fn drag_address_to(&mut self, offset: usize) {
        let Some(press) = &mut self.address_press else {
            return;
        };
        if press.double {
            return;
        }
        let offset = toolbar::floor_char_boundary(&self.tab.address, offset);
        if offset == self.tab.chrome.address_caret {
            return;
        }
        press.dragged = true;
        self.tab.chrome.address_caret = offset;
        self.redraw();
    }

    /// Ends a press in the address field. A click that did not drag selects
    /// the whole address if the field was not focused before, like other
    /// browsers; otherwise the caret or dragged selection stays.
    fn release_address(&mut self) {
        let Some(press) = self.address_press.take() else {
            return;
        };
        if !press.dragged && !press.was_focused {
            self.select_all_address();
        }
        self.redraw();
    }

    fn ensure_welcome_loaded(&mut self) {
        if self.tab.loaded_page.is_none() {
            // Record only after the existing loader returns successfully.
            let page = browser::welcome_page();
            self.page_loaded("byui://welcome", page);
        }
    }

    fn set_hovered(&mut self, hovered: Option<Control>) {
        let hovered = hovered.filter(|control| control.is_enabled(&self.tab.chrome));
        if self.tab.chrome.hovered != hovered {
            log::trace!("hover changed: {hovered:?}");
            self.tab.chrome.hovered = hovered;
            if let Some(window) = &self.window {
                window.set_cursor(if hovered == Some(Control::Address) {
                    CursorIcon::Text
                } else {
                    CursorIcon::Default
                });
            }
            self.redraw();
        }
    }

    fn refresh_hover(&mut self) {
        let (Some(window), Some((x, y))) = (&self.window, self.cursor) else {
            return;
        };
        let width = window
            .inner_size()
            .to_logical::<f64>(window.scale_factor())
            .width;
        self.set_hovered(toolbar::hit_test(x, y, width));
        if self.page_press
            && let Some(point) = self.page_point(x, y)
            && let Some((anchor, _)) = self.tab.selection
        {
            self.tab.selection = Some((anchor, point));
            if let Some(layout) = &self.tab.page_layout {
                layout.set_selection(self.tab.selection);
            }
            self.tab.page = None;
            self.frame_key = None;
            self.redraw();
        }
        self.update_page_cursor();
    }

    fn dismiss_context_menu(&mut self) {
        if self.context_menu.take().is_some() {
            log::trace!("context menu dismissed");
            // Restore the page underneath the popup, without re-evaluating scripts.
            self.frame_key = None;
            self.redraw();
        }
        self.menu_pressed = None;
    }

    fn site_info_popup(&self) -> Option<site_info::Popup> {
        let window = self.window.as_ref()?;
        let size = window.inner_size().to_logical::<f64>(window.scale_factor());
        site_info::Popup::new(size.width, size.height)
    }

    fn site_info_url(&self) -> &str {
        self.tab.loaded_page.as_ref().map_or("", |page| &page.url)
    }

    fn dismiss_site_info(&mut self) {
        if std::mem::take(&mut self.site_info_open) {
            self.frame_key = None;
            self.redraw();
        }
    }

    fn site_info_escape(&mut self, key: &Key) -> bool {
        if self.site_info_open && *key == Key::Named(NamedKey::Escape) {
            self.dismiss_site_info();
            return true;
        }
        false
    }

    /// Clicks inside the popup never reach the page. Outside clicks dismiss
    /// it and continue to their normal target, including tabs and the URL.
    fn site_info_mouse_input(&mut self, popup: site_info::Popup, state: ElementState) -> bool {
        if popup.contains(self.cursor) {
            if state == ElementState::Pressed && popup.close_at(self.cursor) {
                self.dismiss_site_info();
            }
            return true;
        }
        if state == ElementState::Pressed {
            self.dismiss_site_info();
            // The button also toggles the popup closed.
            return self.tab.chrome.hovered == Some(Control::SiteInfo);
        }
        false
    }

    /// Opens the toolbar overflow menu beneath the browser controls.
    fn open_overflow_menu(&mut self) {
        self.dismiss_context_menu();
        let Some(window) = &self.window else {
            return;
        };
        let size = window.inner_size().to_logical::<f64>(window.scale_factor());
        self.context_menu = Some(ContextMenu::overflow(size.width, size.height));
        self.tab.chrome.pressed = None;
        self.set_hovered(None);
        self.frame_key = None;
        self.redraw();
    }

    fn open_appearance_menu(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let size = window.inner_size().to_logical::<f64>(window.scale_factor());
        self.context_menu = Some(ContextMenu::appearance(
            size.width,
            size.height,
            self.appearance,
        ));
        self.redraw();
    }

    /// Clears the network state shared by all future page navigations.
    fn clear_cache(&mut self) {
        let Some(loader) = &self.loader else {
            log::warn!("cache clear unavailable: page loader is not running");
            return;
        };
        loader.clear_cache();
        log::info!("cleared page-load HTTP and CORS-preflight caches");
    }

    fn close_page_source(&mut self) {
        if self.tabs.active() == Some(self.tab.id) {
            self.source_close_pressed = false;
        }
        if self.tab.page_source.take().is_some() {
            log::debug!("page source view closed");
            self.frame_key = None;
            self.redraw();
        }
    }

    fn show_page_source(&mut self) {
        if let Some(find) = &mut self.tab.find {
            find.focused = false;
        }
        if let Some(page) = &self.tab.loaded_page {
            log::debug!("page source view opened ({} bytes)", page.html.len());
            self.tab.page_source = Some(PageSource::new(&page.html));
            self.frame_key = None;
            self.redraw();
        }
    }

    fn scroll_page_source(&mut self, lines: isize) {
        if let (Some(source), Some(window)) = (&mut self.tab.page_source, &self.window) {
            let size = window.inner_size().to_logical::<f64>(window.scale_factor());
            source.scroll(lines, size.width, size.height);
            self.redraw();
        }
    }

    fn scroll_page_source_page(&mut self, direction: isize) {
        if let (Some(source), Some(window)) = (&mut self.tab.page_source, &self.window) {
            let size = window.inner_size().to_logical::<f64>(window.scale_factor());
            source.scroll_page(direction, size.width, size.height);
            self.redraw();
        }
    }

    fn resize_elements(&mut self) {
        if let (Some(panel), Some(window)) = (&mut self.tab.elements, &self.window) {
            let size = window.inner_size().to_logical::<f64>(window.scale_factor());
            panel.resize(size.width, size.height);
        }
    }

    fn show_elements(&mut self) {
        if let Some(find) = &mut self.tab.find {
            find.focused = false;
        }
        let live_html = self.tab.page_events.snapshot_html();
        let html = live_html
            .as_deref()
            .filter(|html| !html.is_empty())
            .or_else(|| self.tab.loaded_page.as_ref().map(|page| page.html.as_str()));
        self.tab.elements = Some(ElementsPanel::new(html));
        if let Some(panel) = &mut self.tab.elements {
            panel.set_console_prompt(self.tab.console_input.text().to_owned());
            sync_devtools_panel(
                panel,
                &self.tab.network_log,
                &self.tab.console,
                &self.tab.performance,
            );
        }
        self.resize_elements();
        self.tab.chrome.address_focused = false;
        self.page_press = false;
        self.frame_key = None;
        self.redraw();
    }

    fn toggle_elements(&mut self) {
        if self.tab.elements.is_some() {
            self.close_elements();
        } else {
            self.show_elements();
        }
    }

    /// Opens the dock (if needed) on the Compatibility tab and audits the
    /// loaded page once per dock.
    fn show_compatibility(&mut self) {
        if self.tab.elements.is_none() {
            self.show_elements();
        }
        self.select_dock_tab(DockTab::Compatibility);
    }

    fn select_dock_tab(&mut self, tab: DockTab) {
        let Some(panel) = &mut self.tab.elements else {
            return;
        };
        panel.set_tab(tab);
        if tab == DockTab::Compatibility && *panel.compat.state() == CompatState::Idle {
            self.start_audit();
        }
        // Choosing Storage (again) reloads it from the live page.
        if tab == DockTab::Storage {
            self.refresh_storage();
        }
        self.redraw();
    }

    /// The DevTools panel of the active tab shown by `view`.
    fn devtools_view(&mut self, view: DevtoolsView) -> Option<&mut ElementsPanel> {
        match view {
            DevtoolsView::Dock => self.tab.elements.as_mut(),
            DevtoolsView::Window => self.tab.devtools_panel.as_mut(),
        }
    }

    /// Reloads the Storage tab of every open DevTools view of the active
    /// tab that is showing it. Without a live page session the panel shows
    /// its default snapshot: every category, no origins.
    fn refresh_storage(&mut self) {
        let showing = [&self.tab.elements, &self.tab.devtools_panel]
            .into_iter()
            .flatten()
            .any(|panel| panel.tab() == DockTab::Storage);
        if !showing {
            return;
        }
        let snapshot = self.tab.page_events.storage_snapshot().unwrap_or_default();
        for panel in [&mut self.tab.elements, &mut self.tab.devtools_panel]
            .into_iter()
            .flatten()
            .filter(|panel| panel.tab() == DockTab::Storage)
        {
            panel.storage.set_snapshot(snapshot.clone());
        }
        self.redraw();
    }

    /// Performs a Storage-tab intent against the live page, with the key and
    /// value collected by the panel's editor for Add and Edit, and shows the
    /// resulting snapshot in both DevTools views.
    fn perform_storage_intent(&mut self, intent: StorageActionIntent, edit: Option<StorageEdit>) {
        log::debug!("storage intent: {intent:?}");
        let snapshot = self
            .tab
            .page_events
            .apply_storage_intent(intent, edit)
            .unwrap_or_default();
        for panel in [&mut self.tab.elements, &mut self.tab.devtools_panel]
            .into_iter()
            .flatten()
        {
            panel.storage.set_snapshot(snapshot.clone());
        }
        self.redraw();
    }

    /// Routes a primary click at `cursor` to the Storage tab of `view`,
    /// recognizing double-clicks, and performs any intent it returns.
    /// Returns whether the click changed the panel.
    fn storage_click(&mut self, view: DevtoolsView, cursor: Option<(f64, f64)>) -> bool {
        let now = Instant::now();
        let double = cursor.is_some_and(|(x, y)| {
            self.last_storage_click
                .is_some_and(|(at, (last_x, last_y))| {
                    now.duration_since(at) < DOUBLE_CLICK
                        && (x - last_x).abs() <= DOUBLE_CLICK_SLOP
                        && (y - last_y).abs() <= DOUBLE_CLICK_SLOP
                })
        });
        self.last_storage_click = if double {
            None
        } else {
            cursor.map(|cursor| (now, cursor))
        };
        let Some(panel) = self.devtools_view(view) else {
            return false;
        };
        match panel.storage.click(cursor, double) {
            StorageClick::Action(intent) => {
                self.perform_storage_intent(intent, None);
                true
            }
            StorageClick::Changed | StorageClick::FocusFilter => true,
            StorageClick::Ignored => false,
        }
    }

    /// Offers a pressed key to the Storage tab of `view` when it has
    /// keyboard focus. While its filter or editor is focused every key is
    /// consumed, so typing never reaches the page or the Console prompt;
    /// the focused table consumes only the keys it uses. Shortcut chords
    /// (Control, or Command on macOS) are left to the browser. Returns
    /// whether the key was consumed.
    fn storage_key(&mut self, view: DevtoolsView, key: &Key<&str>) -> bool {
        let modifiers = self.modifiers;
        if modifiers.control_key() || (cfg!(target_os = "macos") && modifiers.super_key()) {
            return false;
        }
        if view == DevtoolsView::Dock && self.browser_text_focused() {
            return false;
        }
        let Some(panel) = self.devtools_view(view) else {
            return false;
        };
        if panel.tab() != DockTab::Storage {
            return false;
        }
        match panel.storage.key(key) {
            StorageKeyResult::Ignored => return false,
            StorageKeyResult::Handled => {}
            StorageKeyResult::Action(intent, edit) => self.perform_storage_intent(intent, edit),
        }
        self.redraw();
        true
    }

    /// Whether the address field or the find bar of the browser window has
    /// keyboard focus; they take precedence over the docked Storage tab.
    fn browser_text_focused(&self) -> bool {
        self.tab.chrome.address_focused || self.tab.find.as_ref().is_some_and(|find| find.focused)
    }

    /// Whether the Storage tab of `view` would consume `key`, so its
    /// release is kept from the page as well.
    fn storage_captures_key(&self, view: DevtoolsView, key: &Key<&str>) -> bool {
        if view == DevtoolsView::Dock && self.browser_text_focused() {
            return false;
        }
        let panel = match view {
            DevtoolsView::Dock => self.tab.elements.as_ref(),
            DevtoolsView::Window => self.tab.devtools_panel.as_ref(),
        };
        panel
            .is_some_and(|panel| panel.tab() == DockTab::Storage && panel.storage.captures_key(key))
    }

    /// Audits the loaded page off the UI thread; the result arrives as
    /// [`UserEvent::AuditFinished`]. Without an event loop (tests) the audit
    /// runs inline.
    fn start_audit(&mut self) {
        let Some(panel) = &mut self.tab.elements else {
            return;
        };
        let Some(page) = self.tab.loaded_page.clone() else {
            panel
                .compat
                .set_state(CompatState::Unavailable("No loaded page to audit"));
            return;
        };
        panel.compat.set_state(CompatState::Auditing);
        self.tab.audit_id += 1;
        let id = self.tab.audit_id;
        let tab = self.tab.id;
        let auditor = Arc::clone(
            self.auditor
                .get_or_insert_with(|| Arc::new(ShellAuditor::new(ShellScriptEngine::new()))),
        );
        // Read the error only once the page session has caught up, so a
        // just-loaded page's scripts have run and an earlier page's failure
        // is not reported against it.
        let script_error = self
            .tab
            .page_events
            .settled_script_error(Duration::from_secs(5));
        log::debug!("compatibility audit {id} started for {}", page.url);
        let run = move || {
            let script_error = script_error();
            Box::new(crate::compat_panel::audit_page(
                &auditor,
                &page,
                script_error.as_deref(),
            ))
        };
        match self.proxy.clone() {
            Some(proxy) => {
                std::thread::spawn(move || {
                    let report = run();
                    let _ = proxy.send_event(UserEvent::AuditFinished { tab, id, report });
                });
            }
            None => {
                let report = run();
                self.audit_finished(id, *report);
            }
        }
    }

    fn audit_finished(&mut self, id: u64, report: devtools::compat::AuditReport) {
        if id != self.tab.audit_id {
            log::debug!("dropping stale compatibility audit {id}");
            return;
        }
        log::debug!(
            "compatibility audit {id} finished: {} findings",
            report.findings.len()
        );
        if let Some(panel) = &mut self.tab.elements {
            panel.compat.set_state(CompatState::Ready(report));
            self.redraw();
        }
    }

    /// Points open DevTools (the dock and the DevTools window) at the newly
    /// loaded page. They stay open on the same tab; the Elements tree and
    /// Compatibility audit start over for the new document. An audit still
    /// running for the previous page is discarded; if the dock is showing
    /// Compatibility, a new one starts once the page's scripts are sent to
    /// the page session (see `about_to_wait`).
    fn refresh_devtools_document(&mut self) {
        self.tab.audit_id += 1;
        let html = self.tab.loaded_page.as_ref().map(|page| page.html.as_str());
        if self.tab.page_source.is_some() {
            self.tab.page_source = html.map(PageSource::new);
        }
        for panel in [&mut self.tab.elements, &mut self.tab.devtools_panel]
            .into_iter()
            .flatten()
        {
            panel.load_document(html);
            // The old page session is unloaded; until the new one runs (see
            // `about_to_wait`) Storage shows no origins.
            panel.storage.set_snapshot(StorageSnapshot::default());
        }
        self.frame_key = None;
        self.redraw();
    }

    fn close_elements(&mut self) {
        // Any audit still running belongs to the closed dock.
        self.tab.audit_id += 1;
        if self.tab.elements.take().is_some() {
            self.frame_key = None;
            self.redraw();
        }
        if self.tabs.active() == Some(self.tab.id) {
            self.elements_close_pressed = false;
            self.page_press = false;
        }
    }

    fn key_pressed(&mut self, key: &Key) {
        if self.modifiers.control_key()
            && self.modifiers.shift_key()
            && matches!(key, Key::Character(character) if character.eq_ignore_ascii_case("h"))
        {
            self.request_devtools();
            return;
        }
        if *key == Key::Named(NamedKey::Escape) {
            if self.context_menu.is_some() {
                self.dismiss_context_menu();
            } else if self.tab.page_source.is_some() {
                self.close_page_source();
            } else if let Some(panel) = &mut self.tab.elements
                && panel.dismiss_menu()
            {
                self.redraw();
            } else {
                self.close_elements();
            }
            return;
        }
        if self.tab.page_source.is_none()
            && !self.tab.chrome.address_focused
            && let (Some(panel), Key::Named(key)) = (&mut self.tab.elements, key)
        {
            panel.key(key);
            self.redraw();
            return;
        }
        if self.tab.page_source.is_some() {
            match key {
                Key::Named(NamedKey::ArrowDown) => self.scroll_page_source(1),
                Key::Named(NamedKey::ArrowUp) => self.scroll_page_source(-1),
                Key::Named(NamedKey::PageDown) => self.scroll_page_source_page(1),
                Key::Named(NamedKey::PageUp) => self.scroll_page_source_page(-1),
                Key::Named(NamedKey::Home) => self.scroll_page_source(isize::MIN),
                Key::Named(NamedKey::End) => self.scroll_page_source(isize::MAX),
                _ => {}
            }
            return;
        }
        if self.tab.chrome.address_focused {
            return;
        }
        let page = (self.page_viewport_height() - PAGE_SCROLL_OVERLAP).max(ARROW_SCROLL);
        let delta = match key {
            Key::Named(NamedKey::ArrowDown) => ARROW_SCROLL,
            Key::Named(NamedKey::ArrowUp) => -ARROW_SCROLL,
            Key::Named(NamedKey::PageDown) => page,
            Key::Named(NamedKey::PageUp) => -page,
            Key::Named(NamedKey::Space) if self.modifiers.shift_key() => -page,
            Key::Named(NamedKey::Space) => page,
            Key::Named(NamedKey::Home) => f32::NEG_INFINITY,
            Key::Named(NamedKey::End) => f32::INFINITY,
            _ => return,
        };
        self.scroll_page_by(delta);
    }

    /// The page viewport's height in CSS pixels, or zero before the first
    /// layout.
    fn page_viewport_height(&self) -> f32 {
        self.tab
            .page_layout
            .as_ref()
            .map_or(0.0, |layout| layout.css_size().1 as f32)
    }

    /// Combines all pending Reload tasks with the selected tab's next frame.
    fn wakeup_deadline(&self, now: Instant, animation: Option<Instant>) -> Option<Instant> {
        let reload = (self.tab.reload_completion.is_some()
            || self
                .inactive
                .values()
                .any(|tab| tab.reload_completion.is_some()))
        .then_some(now + Duration::from_millis(40));
        let loading_bar = self
            .tab
            .chrome
            .loading
            .then(|| self.tab.loading_bar_frame.unwrap_or(now));
        [reload, animation, self.hover_update_after, loading_bar]
            .into_iter()
            .flatten()
            .min()
    }

    /// Samples only the visible tab; hidden tabs retain elapsed wall-clock time.
    fn pump_animations(&mut self) -> Option<Instant> {
        self.pump_animations_at(Instant::now())
    }

    fn pump_animations_at(&mut self, now: Instant) -> Option<Instant> {
        let (Some(layout), Some(clock)) = (&mut self.tab.page_layout, self.tab.animation_clock)
        else {
            self.tab.next_animation_frame = None;
            return None;
        };
        // Events from a layout built this frame fire even if nothing is
        // left to animate, such as `animationend` of a short animation.
        let events = layout.take_animation_events();
        self.tab.page_events.animation_events(events);
        if !layout.is_animating() {
            self.tab.next_animation_frame = None;
            return None;
        }
        let due = *self.tab.next_animation_frame.get_or_insert(now);
        if now < due {
            return Some(due);
        }
        layout.animate(now.saturating_duration_since(clock));
        self.tab
            .page_events
            .animation_events(layout.take_animation_events());
        record_events(&self.tab.performance, layout.take_timeline());
        if let Some(find) = &mut self.tab.find {
            // Highlights follow text that the animation moved.
            find.replace_runs(layout.find_text());
        }
        // An animation can shrink the page below the current scroll position.
        let scroll_y = self.tab.scroll_y.clamp(0.0, layout.max_scroll());
        let still_running = layout.is_animating();
        if scroll_y != self.tab.scroll_y {
            self.tab.scroll_y = scroll_y;
            self.tab.page_events.set_scroll_y(scroll_y);
        }
        // Only the page pixmap changes. The DevTools window is not repainted
        // every frame.
        self.tab.page = None;
        if let Some(window) = &self.window {
            window.request_redraw();
        }
        let next = now + ANIMATION_FRAME_INTERVAL;
        self.tab.next_animation_frame = still_running.then_some(next);
        still_running.then_some(next)
    }

    /// Scrolls the page down by `delta` CSS pixels (up when negative),
    /// stopping at the top and bottom of the document, and repaints when
    /// the position changed.
    fn scroll_page_by(&mut self, delta: f32) {
        let max_scroll = self
            .tab
            .page_layout
            .as_ref()
            .map_or(0.0, crate::content::PageLayout::max_scroll);
        let target = (self.tab.scroll_y + delta).clamp(0.0, max_scroll);
        if target == self.tab.scroll_y {
            return;
        }
        log::trace!("page scrolled to {target:.1} of {max_scroll:.1}");
        self.dismiss_context_menu();
        self.tab.scroll_y = target;
        self.tab.page_events.set_scroll_y(self.tab.scroll_y);
        self.hover_update_after = Some(Instant::now() + SCROLL_HOVER_DELAY);
        // Only the page pixmap changes; the layout is reused.
        self.tab.page = None;
        self.redraw();
    }

    /// Changes page zoom and updates the page viewport, render scale, and
    /// script-visible device pixel ratio together.
    fn set_page_zoom(&mut self, zoom: f64) {
        let zoom = zoom.clamp(PAGE_ZOOM_RANGE.0, PAGE_ZOOM_RANGE.1);
        if (zoom - self.tab.page_zoom).abs() < f64::EPSILON {
            return;
        }
        self.tab.page_zoom = zoom;
        self.tab.find_reveal = self.tab.find.is_some();
        self.tab.page = None;
        self.tab.page_layout = None;
        self.tab.scroll_y = 0.0;
        self.tab.page_events.set_scroll_y(self.tab.scroll_y);
        let device_pixel_ratio = self
            .window
            .as_ref()
            .map_or(zoom, |window| window.scale_factor() * zoom);
        self.tab
            .page_events
            .set_device_pixel_ratio(device_pixel_ratio);
        self.frame_key = None;
        self.redraw();
    }

    fn open_context_menu(&mut self, width: u32, height: u32, scale: f64) {
        self.dismiss_context_menu();
        if self.tab.page_source.is_some() {
            return;
        }
        // The DevTools dock has its own menus, such as Network's columns.
        if let Some(panel) = &mut self.tab.elements
            && panel.contains(self.cursor)
        {
            if panel.context_click(self.cursor) {
                self.redraw();
            }
            return;
        }
        self.tab.chrome.pressed = None;
        self.last_toolbar_click = None;
        let Some((x, y)) = self.cursor else {
            return;
        };
        let Some(card) =
            toolbar::page_rect_with_find(width, height, scale, self.tab.find.is_some())
        else {
            return;
        };
        if x < f64::from(card.x) / scale
            || x >= f64::from(card.x + card.width) / scale
            || y < f64::from(card.y) / scale
            || y >= f64::from(card.y + card.height) / scale
        {
            return;
        }
        log::debug!("context menu opened at ({x:.0}, {y:.0})");
        self.context_menu = Some(ContextMenu::new(
            x,
            y,
            f64::from(width) / scale,
            f64::from(height) / scale,
        ));
        self.set_hovered(None);
        self.frame_key = None;
        self.redraw();
    }

    /// Middle-clicking a tab closes it, like other desktop browsers. The tab
    /// closes on release, and only when the release lands on the pressed tab.
    fn middle_mouse_input(&mut self, state: ElementState) {
        let on_strip = self
            .cursor
            .is_some_and(|(_, y)| (0.0..crate::tab_strip::HEIGHT).contains(&y));
        let tab = if on_strip {
            self.strip().tab_at(self.cursor)
        } else {
            None
        };
        match state {
            ElementState::Pressed => self.middle_tab_pressed = tab,
            ElementState::Released => {
                if let Some(id) = self.middle_tab_pressed.take().filter(|id| Some(*id) == tab) {
                    self.dismiss_context_menu();
                    self.dismiss_site_info();
                    self.close_tab(id);
                }
            }
        }
    }

    fn tab_drag_escape(&mut self, key: &Key) -> bool {
        if *key == Key::Named(NamedKey::Escape) && self.tab_drag.is_some() {
            self.cancel_tab_drag();
            return true;
        }
        false
    }

    fn cancel_tab_drag(&mut self) {
        let had_feedback = self.tab_drag.take().is_some()
            || self.tab_motion.is_some()
            || self.tab_pressed.is_some();
        self.tab_motion = None;
        self.next_tab_frame = None;
        if had_feedback {
            self.tab_pressed = None;
            self.redraw();
        }
    }

    /// Runs before page hover and DevTools resizing while a tab is held.
    fn move_tab_pointer(&mut self, cursor: Option<(f64, f64)>) -> bool {
        let now = Instant::now();
        let from = self.strip();
        let Some(mut drag) = self.tab_drag.take() else {
            return false;
        };
        let base = self.base_strip();
        drag.update(&base, cursor);
        if drag.moving {
            let target = base.preview(drag);
            if self.reduced_tab_motion {
                self.tab_motion = Some(TabMotion::new(&target, &target, now));
            } else if self
                .tab_motion
                .as_ref()
                .is_none_or(|motion| !motion.matches(&target, drag.id))
            {
                self.tab_motion = Some(TabMotion::new(&from, &target, now));
            }
        }
        self.tab_drag = Some(drag);
        self.cursor = cursor;
        self.redraw();
        true
    }

    fn finish_tab_drag(&mut self) -> bool {
        let from = self.strip();
        let Some(mut drag) = self.tab_drag.take() else {
            return false;
        };
        drag.update(&self.base_strip(), self.cursor);
        if !drag.moving {
            return false;
        }
        self.tab_pressed = None;
        if let Some((position, _)) = drag.target {
            self.tabs.move_tab(drag.id, position);
        }
        self.tab_motion = if self.reduced_tab_motion {
            None
        } else {
            Some(TabMotion::new(&from, &self.base_strip(), Instant::now()))
        };
        self.next_tab_frame = None;
        self.redraw();
        true
    }

    fn pump_tab_motion_at(&mut self, now: Instant) -> Option<Instant> {
        let running = self
            .tab_motion
            .as_ref()
            .is_some_and(|motion| motion.running(now));
        if !running {
            self.next_tab_frame = None;
            if self.tab_drag.is_none() && self.tab_motion.take().is_some() {
                self.redraw();
            }
            return None;
        }
        let due = *self.next_tab_frame.get_or_insert(now);
        if now >= due {
            self.redraw();
            self.next_tab_frame = Some(now + Duration::from_millis(16));
        }
        self.next_tab_frame
    }

    fn left_mouse_input(&mut self, state: ElementState) {
        if state == ElementState::Released && self.finish_tab_drag() {
            return;
        }
        // A press anywhere outside the dock takes keyboard focus from the
        // Storage tab's filter, editor, or table.
        if state == ElementState::Pressed
            && let Some(panel) = &mut self.tab.elements
            && !panel.contains(self.cursor)
            && panel.storage.has_focus()
        {
            panel.storage.blur();
            self.redraw();
        }
        if self.tab.chrome.address_focused
            && let Some(window) = &self.window
            && let Some(index) = toolbar::suggestion_at(
                window.inner_size().width as f32 / window.scale_factor() as f32,
                self.cursor,
                self.tab.suggestions.len(),
            )
        {
            if state == ElementState::Pressed {
                self.tab.suggestion_selected = Some(index);
                self.submit_address();
            }
            return;
        }

        let previous_tab = self.tab.elements.as_ref().map(ElementsPanel::tab);
        if let Some(panel) = &mut self.tab.elements
            && panel.dock_mouse(self.cursor, state == ElementState::Pressed)
        {
            let tab = panel.tab();
            if previous_tab != Some(tab) {
                self.select_dock_tab(tab);
            }
            self.page_press = false;
            self.redraw();
            return;
        }

        if self.site_info_open
            && let Some(popup) = self.site_info_popup()
            && self.site_info_mouse_input(popup, state)
        {
            return;
        }
        if let Some(menu) = self.context_menu {
            match state {
                ElementState::Pressed => {
                    self.menu_pressed = menu.action_at(self.cursor);
                    if !menu.contains(self.cursor) {
                        self.dismiss_context_menu();
                    }
                }
                ElementState::Released => {
                    // Disabled rows and padding have no press action and leave
                    // the popup open. They never fall through to browser controls.
                    if self.menu_pressed.is_none() {
                        return;
                    }
                    let action = self
                        .menu_pressed
                        .filter(|action| Some(*action) == menu.action_at(self.cursor));
                    self.dismiss_context_menu();
                    log::debug!("context menu action: {action:?}");
                    match action {
                        Some(MenuAction::Reload) => self.activate(Control::Reload),
                        Some(MenuAction::ClearCache) => self.clear_cache(),
                        Some(MenuAction::OpenAppearance) => self.open_appearance_menu(),
                        Some(MenuAction::SetAppearance(appearance)) => {
                            self.set_appearance(appearance)
                        }
                        Some(MenuAction::PageSource) => self.show_page_source(),
                        Some(MenuAction::Inspect) => self.show_elements(),
                        Some(MenuAction::Compatibility) => self.show_compatibility(),
                        None => {}
                    }
                }
            }
            return;
        }
        let on_strip = self
            .cursor
            .is_some_and(|(_, y)| (0.0..crate::tab_strip::HEIGHT).contains(&y));
        if on_strip || self.tab_pressed.is_some() {
            self.page_press = false;
            self.address_press = None;
            self.tab.chrome.pressed = None;
            self.source_close_pressed = false;
            self.elements_close_pressed = false;
            self.find_pressed = None;
            let action = self.strip().action_at(self.cursor);
            match state {
                ElementState::Pressed => {
                    self.tab_pressed = action;
                    let base = self.base_strip();
                    let visual = self.strip();
                    self.tab_drag = TabDrag::new(action, self.cursor);
                    if let Some(drag) = &mut self.tab_drag {
                        drag.anchor(&base, &visual);
                    }
                    self.page_press = false;
                    if action.is_none() {
                        self.set_hovered(None);
                        self.pressed();
                    }
                }
                ElementState::Released => {
                    if let Some(action) = self.tab_pressed.take().filter(|a| Some(*a) == action) {
                        match action {
                            TabAction::Select(id) => self.switch_tab(id),
                            TabAction::Close(id) => self.close_tab(id),
                            TabAction::New => self.new_tab(),
                            TabAction::Previous => {
                                let strip = self.strip();
                                self.strip_offset =
                                    strip.start.saturating_sub(strip.visible.max(1));
                                self.frame_key = None;
                                self.redraw();
                            }
                            TabAction::Next => {
                                let strip = self.strip();
                                self.strip_offset =
                                    strip.start.saturating_add(strip.visible.max(1));
                                self.frame_key = None;
                                self.redraw();
                            }
                        }
                    }
                }
            }
            self.redraw();
            return;
        }
        if self.tab.page_source.is_some() {
            let close = self
                .tab
                .page_source
                .as_ref()
                .is_some_and(|source| source.close_at(self.cursor));
            match state {
                ElementState::Pressed => {
                    self.source_close_pressed = close;
                    // Preserve toolbar dismissal, consuming the click.
                    if self.cursor.is_some_and(|(_, y)| y < toolbar::PAGE_TOP) {
                        self.close_page_source();
                    }
                }
                ElementState::Released => {
                    if self.source_close_pressed && close {
                        self.close_page_source();
                    }
                    self.source_close_pressed = false;
                }
            }
            return;
        }
        if let Some(find) = &mut self.tab.find {
            let width = self
                .window
                .as_ref()
                .map_or(420.0, |w| w.inner_size().width as f64 / w.scale_factor())
                as f32;
            let on_bar = self.cursor.is_some_and(|(_, y)| {
                y >= toolbar::PAGE_TOP && y < toolbar::PAGE_TOP + crate::find_in_page::HEIGHT as f64
            });
            if on_bar || self.find_pressed.is_some() {
                let action = FindInPage::action_at(width, self.cursor);
                match state {
                    ElementState::Pressed => {
                        self.find_pressed = action;
                        self.page_press = false;
                    }
                    ElementState::Released => {
                        let selected = self.find_pressed.take().filter(|a| Some(*a) == action);
                        match selected {
                            Some(FindAction::Close) => self.close_find(),
                            Some(FindAction::Next) => self.find_step(false),
                            Some(FindAction::Previous) => self.find_step(true),
                            Some(FindAction::Field) => {
                                if let Some(find) = &mut self.tab.find {
                                    find.focus();
                                }
                                self.tab.chrome.address_focused = false;
                                self.redraw();
                            }
                            None => {}
                        }
                    }
                }
                return;
            }
            if state == ElementState::Pressed {
                find.focused = false;
                self.redraw();
            }
        }
        if let Some(panel) = &self.tab.elements {
            let inside = panel.contains(self.cursor);
            let close = panel.close_at(self.cursor);
            if inside || self.elements_close_pressed {
                let tab = panel.tab_at(self.cursor);
                match state {
                    ElementState::Pressed => {
                        self.elements_close_pressed = close;
                        self.page_press = false;
                        self.tab.chrome.address_focused = false;
                        if let Some(tab) = tab {
                            self.last_elements_click = None;
                            self.select_dock_tab(tab);
                        } else if panel.tab() == DockTab::Storage {
                            if self.storage_click(DevtoolsView::Dock, self.cursor) {
                                self.redraw();
                            }
                        } else if let Some(panel) = &mut self.tab.elements {
                            let node = panel.tree_row_node_at(self.cursor);
                            let now = Instant::now();
                            let double = node.is_some_and(|node| {
                                self.last_elements_click.is_some_and(|(last, last_node)| {
                                    last_node == node && now.duration_since(last) < DOUBLE_CLICK
                                })
                            });
                            self.last_elements_click = node.map(|node| (now, node));
                            let changed = if double {
                                self.last_elements_click = None;
                                panel.double_click(self.cursor)
                            } else {
                                panel.click(self.cursor)
                            };
                            if changed {
                                self.redraw();
                            }
                        }
                        self.tab.console_input.focused = self
                            .tab
                            .elements
                            .as_ref()
                            .is_some_and(|panel| panel.tab() == DockTab::Console);
                    }
                    ElementState::Released => {
                        if self.elements_close_pressed && close {
                            self.close_elements();
                        }
                        self.elements_close_pressed = false;
                        self.page_press = false;
                    }
                }
                return;
            }
        }
        match state {
            ElementState::Pressed => {
                self.tab.console_input.focused = false;
                self.pressed();
            }
            ElementState::Released => {
                let page_press = self.page_press;
                self.page_press = false;
                let page_target = self.cursor.and_then(|(x, y)| self.page_node_at(x, y));
                let retry_pressed = self.is_error_retry(self.tab.selector_state.active);
                if self.tab.selector_state.active.take().is_some() {
                    self.invalidate_page_style();
                }
                if let Some(control) = self.tab.chrome.pressed.take() {
                    self.redraw();
                    if control == Control::Address {
                        // The press already focused the field; dragging
                        // outside it still selects, so release anywhere.
                        self.release_address();
                    } else if self.tab.chrome.hovered == Some(control) {
                        self.activate(control);
                    }
                } else if page_press
                    && self
                        .tab
                        .page_layout
                        .as_ref()
                        .is_none_or(|layout| layout.selected_text().is_empty())
                    && let Some((x, y)) = self.cursor
                    && self.pointer_is_on_page(x, y)
                {
                    if let Some(panel) = &mut self.tab.elements
                        && panel.inspect_enabled()
                    {
                        panel.select_inspected_element(page_target);
                        self.redraw();
                    } else if self.is_error_retry(page_target) {
                        if retry_pressed {
                            self.retry_error();
                        }
                    } else {
                        let modifiers = self.page_modifiers();
                        self.tab
                            .page_events
                            .click_with_modifiers(page_target, modifiers);
                    }
                }
            }
        }
    }

    /// Recognizes only a button in the browser-owned error document.
    fn is_error_retry(&self, target: Option<html::NodeID>) -> bool {
        if !self.tab.error_document {
            return false;
        }
        let Some(page) = &self.tab.loaded_page else {
            return false;
        };
        let document = html::parse_raw_html(page.html.clone());
        let Some(button) = document.get_element_by_id("browser-error-retry") else {
            return false;
        };
        let mut node = target;
        while let Some(id) = node {
            if id == button {
                return true;
            }
            node = document.get_node(id).and_then(|node| node.get_parent());
        }
        false
    }

    fn retry_error(&mut self) {
        if !self.tab.error_document || self.tab.navigation_loading.is_some() {
            return;
        }
        if let Some(address) = self.tab.failed_address.clone() {
            self.start_navigation(&address);
        }
    }

    /// Prepares history movement separately from dispatching its async load.
    fn history_target(&mut self, control: Control) -> Option<String> {
        let previous = self
            .tab
            .history_rollback
            .clone()
            .unwrap_or_else(|| self.tab.browser_state.clone());
        let address = if control == Control::Back && self.tab.error_document {
            // Failed targets never entered history. The first Back restores
            // the current successful entry without moving the cursor.
            self.tab.browser_state.current_url().map(str::to_owned)
        } else {
            match control {
                Control::Back => self.tab.browser_state.go_back(),
                Control::Forward => self.tab.browser_state.go_forward(),
                _ => None,
            }
        };
        if address.is_some() {
            self.tab.history_rollback = Some(previous);
        }
        address
    }

    fn activate(&mut self, control: Control) {
        match control {
            Control::Back | Control::Forward => {
                if let Some(address) = self.history_target(control) {
                    self.start_navigation_with_behavior(&address, NavigationBehavior::History);
                }
            }
            Control::Reload => {
                log::debug!("reload requested");
                log::debug!("toolbar action: reload");
                if let Some(refresh) = &self.refresh {
                    if let Some(task) = refresh.refresh(&self.tab.browser_state) {
                        let id = self.begin_loading();
                        self.tab.reload_completion =
                            Some((id, Box::new(move || task.is_finished())));
                    }
                } else {
                    log::error!("refresh unavailable: initialization failed");
                }
                // Reload keeps the scroll position, clamped to the new layout.
                self.tab.page = None;
                self.tab.page_layout = None;
                self.tab.scripts_evaluated = false;
                self.redraw();
            }
            Control::Address => {
                log::debug!("toolbar action: address");
                self.begin_address_edit()
            }
            Control::Menu => self.open_overflow_menu(),
            Control::SiteInfo => {
                self.dismiss_context_menu();
                self.site_info_open = self.site_info_popup().is_some();
                self.update_page_hover();
                self.redraw();
            }
        }
    }

    fn sync_platform_window(&mut self) {
        if let Some(window) = &self.window
            && (self.platform.window_changed)(window)
        {
            self.frame_key = None;
            window.request_redraw();
        }
    }

    fn paint(&mut self) {
        self.update_page_cursor();
        self.sync_platform_window();
        if self.window.is_none() || self.surface.is_none() {
            return;
        }
        self.ensure_welcome_loaded();
        self.tab.chrome.can_go_back = self.tab.browser_state.can_go_back()
            || (self.tab.error_document && self.tab.browser_state.current_url().is_some());
        self.tab.chrome.can_go_forward = self.tab.browser_state.can_go_forward();
        let strip_entries = self.tab_entries();
        let strip = self.strip();
        let address = self.tab.address.clone();
        let dark = self.appearance_dark();
        let site_info = self
            .site_info_open
            .then(|| self.site_info_popup())
            .flatten();
        let site_info_url = site_info.map(|_| self.site_info_url().to_owned());
        let (Some(window), Some(surface)) = (&self.window, &mut self.surface) else {
            return;
        };
        let paint_started = Instant::now();
        let size = window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return;
        };
        let scale = window.scale_factor();
        let page_scale = scale * self.tab.page_zoom;
        self.tab.chrome.dark = dark;
        self.tab.chrome.load_progress = if self.tab.chrome.loading {
            toolbar::loading_bar_fraction(
                self.tab
                    .loading_started
                    .map(|started| started.elapsed())
                    .unwrap_or_default(),
            )
        } else {
            0.0
        };
        let card =
            toolbar::page_rect_with_find(size.width, size.height, scale, self.tab.find.is_some());
        let card_size = card.map(|card| (card.width, card.height));
        let mut full = self.tab.find.is_some()
            || self.tab.page.is_none()
            || self.context_menu.is_some()
            || site_info.is_some()
            || self.tab.page_source.is_some()
            || self.tab.elements.is_some();
        let page_size_changed = self.tab.page.as_ref().map(|(size, _)| *size) != card_size;
        if page_size_changed {
            let animation_clock = *self.tab.animation_clock.get_or_insert_with(Instant::now);
            // Painting never runs the page script: evaluation joins the JS
            // engine thread, and doing that inside this draw leaves `alert`
            // unable to finish. `about_to_wait` starts it after this frame.
            self.tab.page = card.and_then(|card| {
                let css_size = crate::content::css_viewport(card.width, card.height, page_scale);
                let media = crate::content::PageMedia {
                    prefers_dark: self.tab.chrome.dark,
                    device_pixel_ratio: page_scale as f32,
                };
                let layout_changed = self.tab.page_layout_stale
                    || self
                        .tab
                        .page_layout
                        .as_ref()
                        .map(|layout| (layout.css_size(), layout.media()))
                        != Some((css_size, media));
                if layout_changed {
                    self.tab.page_layout_stale = false;
                    let live = self
                        .tab
                        .live_document
                        .as_ref()
                        .filter(|(document, _)| *document == self.tab.document_id)
                        .map(|(_, dom)| dom);
                    // A scrolled field shows its value from the first
                    // visible character.
                    let scrolled = visible_control_text(&self.tab).and_then(|(node, text)| {
                        let mut dom = live?.clone();
                        dom.set_attribute(node, "value", &text).ok()?;
                        Some(dom)
                    });
                    let live_stylesheets = live.and(self.tab.live_stylesheets.as_deref());
                    let live = scrolled.as_ref().or(live);
                    let mut layout = crate::content::PageLayout::new_with_media(
                        self.tab.loaded_page.as_ref().expect("page was loaded"),
                        live,
                        live_stylesheets,
                        css_size,
                        media,
                        self.tab.selector_state,
                        animation_clock.elapsed(),
                    );
                    record_events(&self.tab.performance, layout.take_timeline());
                    self.tab.page_layout = Some(layout);
                }
                let layout = self.tab.page_layout.as_ref()?;
                if let Some(find) = &mut self.tab.find {
                    if layout_changed {
                        find.replace_runs(layout.find_text());
                    }
                    if self.tab.find_reveal || layout_changed {
                        if let Some(target) = find.scroll_target(layout.max_scroll()) {
                            self.tab.scroll_y = target;
                            self.tab.page_events.set_scroll_y(self.tab.scroll_y);
                        }
                        self.tab.find_reveal = false;
                    }
                }
                // A resize or reload can leave less to scroll than before.
                self.tab.scroll_y = self.tab.scroll_y.clamp(0.0, layout.max_scroll());
                self.tab.page_events.set_scroll_y(self.tab.scroll_y);
                layout.set_selection(self.tab.selection);
                let (page, paint) = TimelineEvent::measure(EventCategory::Paint, "Paint", || {
                    crate::content::render_page_with_find(
                        layout,
                        card.width,
                        card.height,
                        page_scale,
                        self.tab.scroll_y,
                        self.tab.find.as_ref(),
                        self.tab.chrome.dark,
                    )
                });
                record_events(&self.tab.performance, [paint]);
                let caret = self.tab.page_focus.text.as_ref().filter(|_| {
                    !self.tab.chrome.address_focused
                        && !self.tab.find.as_ref().is_some_and(|find| find.focused)
                        && self
                            .tab
                            .live_document
                            .as_ref()
                            .is_some_and(|(document, _)| *document == self.tab.document_id)
                });
                let scroll = self
                    .tab
                    .control_scroll
                    .filter(|(node, _)| caret.is_some_and(|state| state.node == *node))
                    .map_or(0, |(_, scroll)| scroll);
                page.map(|mut page| {
                    if let Some(state) = caret {
                        crate::content::draw_text_control_overlay(
                            &mut page,
                            layout,
                            &crate::content::scrolled_control_state(state, scroll),
                            page_scale,
                            self.tab.scroll_y,
                        );
                    }
                    ((card.width, card.height), page)
                })
            });
            full = true;
            if let Some(layout) = &self.tab.page_layout {
                let (width, height) = layout.css_size();
                self.tab
                    .page_events
                    .resize(webapis::ViewportSize { width, height });
            }
        }
        let key = (
            size.width,
            size.height,
            scale.to_bits(),
            self.tab.chrome.dark,
        );
        if self.frame_key != Some(key) {
            full = true;
        }
        // Hover, press, and focus only change the toolbar strip; repainting
        // just that strip keeps pointer feedback and window drags smooth.
        full |= !self.tab.suggestions.is_empty();
        if !self.tab.chrome.address_focused {
            self.tab.suggestions.clear();
            self.tab.suggestion_selected = None;
        }
        let composed = if full {
            toolbar::compose(
                size.width,
                size.height,
                scale,
                &self.tab.chrome,
                &address,
                self.tab.page.as_ref().map(|(_, page)| page),
                self.font.as_ref(),
            )
        } else {
            toolbar::compose_controls(
                size.width,
                size.height,
                scale,
                &self.tab.chrome,
                &address,
                self.font.as_ref(),
            )
        };
        let Some(mut composed) = composed else {
            return;
        };
        strip.draw(
            &mut composed,
            scale,
            self.tab.chrome.dark,
            self.tab.id,
            &strip_entries,
            self.font.as_ref(),
        );
        strip.draw_drag(&mut composed, scale, dark, self.tab_drag);
        if let Some(find) = &self.tab.find {
            find.draw(
                &mut composed,
                scale,
                self.tab.chrome.dark,
                self.font.as_ref(),
            );
        }
        if let Some(panel) = &mut self.tab.elements {
            sync_devtools_panel(
                panel,
                &self.tab.network_log,
                &self.tab.console,
                &self.tab.performance,
            );
            if let Some(layout) = &self.tab.page_layout {
                let selected = panel.selected_element();
                panel.set_element_details(selected.and_then(|node| layout.element_details(node)));
                let selected_box = selected.and_then(|node| layout.element_box_model(node));
                let selected_position = selected
                    .and_then(|node| layout.node_rect(node))
                    .map(|rect| [rect.x, rect.y]);
                panel.set_layout_info(selected_box, selected_position);
                if let (Some(node), Some(card)) = (panel.highlighted_element(), card)
                    && let Some(rect) = layout.node_rect(node)
                {
                    let page_scale = (scale * self.tab.page_zoom) as f32;
                    if let Some(path) = tiny_skia::Rect::from_xywh(
                        card.x as f32 + rect.x * page_scale,
                        card.y as f32 + (rect.y - self.tab.scroll_y) * page_scale,
                        rect.width.max(1.0) * page_scale,
                        rect.height.max(1.0) * page_scale,
                    )
                    .map(tiny_skia::PathBuilder::from_rect)
                    {
                        toolbar::stroke(
                            &mut composed,
                            &path,
                            toolbar::rgba(0x1a, 0x73, 0xe8, 220),
                            (2.0 * scale) as f32,
                            tiny_skia::Transform::identity(),
                        );
                    }
                }
            }
            panel.draw(
                &mut composed,
                scale,
                self.tab.chrome.dark,
                self.cursor,
                self.font.as_ref(),
                self.source_font.as_ref(),
            );
        }
        if let Some(source) = &mut self.tab.page_source {
            source.draw(
                &mut composed,
                scale,
                dark,
                self.source_font.as_ref().or(self.font.as_ref()),
            );
        }
        if let Some(menu) = self.context_menu {
            menu.draw(
                &mut composed,
                scale,
                self.tab.chrome.dark,
                menu.action_at(self.cursor),
                self.font.as_ref(),
            );
        }
        if let Some(popup) = site_info {
            popup.draw(
                &mut composed,
                scale,
                dark,
                self.cursor,
                self.font.as_ref(),
                site_info_url.as_deref().unwrap_or_default(),
            );
        }
        toolbar::draw_suggestions(
            &mut composed,
            scale as f32,
            &self.tab.chrome,
            &self.tab.suggestions,
            self.tab.suggestion_selected,
            self.font.as_ref(),
        );
        if full {
            self.frame
                .resize(size.width as usize * size.height as usize, 0);
            self.frame_key = Some(key);
        }
        // Softbuffer uses 0x00RRGGBB; the composed frame is fully opaque.
        for (target, source) in self.frame.iter_mut().zip(composed.pixels()) {
            *target = (u32::from(source.red()) << 16)
                | (u32::from(source.green()) << 8)
                | u32::from(source.blue());
        }
        surface
            .resize(width, height)
            .expect("failed to resize window surface");
        let mut buffer = surface.buffer_mut().expect("failed to get window buffer");
        buffer.copy_from_slice(&self.frame);
        buffer.present().expect("failed to present window buffer");
        log::trace!(
            "frame presented: {}x{} full={full} in {:?}",
            size.width,
            size.height,
            paint_started.elapsed()
        );
    }

    fn cursor_moved(&mut self, x: f64, y: f64) {
        if self.move_tab_pointer(Some((x, y))) {
            return;
        }
        let Some(window) = &self.window else {
            return;
        };
        if let Some(panel) = &mut self.tab.elements {
            let dragged = panel.drag_to(x, y);
            if let Some(icon) = panel.resize_cursor(Some((x, y))) {
                window.set_cursor(icon);
                self.cursor = Some((x, y));
                self.tab.chrome.hovered = None;
                if dragged {
                    self.redraw();
                }
                return;
            }
            window.set_cursor(CursorIcon::Default);
        }
        let scale = window.scale_factor();
        let width = window.inner_size().to_logical::<f64>(scale).width;
        // Leaving the inspector must repaint it once to clear row and
        // close-button hover feedback.
        let left_elements = self
            .tab
            .elements
            .as_ref()
            .is_some_and(|panel| panel.contains(self.cursor) && !panel.contains(Some((x, y))));
        let strip = self.strip();
        let tab_hover_changed = strip.action_at(self.cursor) != strip.action_at(Some((x, y)));
        self.cursor = Some((x, y));
        let inspect_page = self
            .tab
            .elements
            .as_ref()
            .is_some_and(|panel| panel.page_inspection_active_at(self.cursor));
        let page_node = if inspect_page {
            self.page_node_at(x, y)
        } else {
            None
        };
        let mut inspector_changed = false;
        if let Some(panel) = &mut self.tab.elements {
            let old_highlight = panel.highlighted_element();
            panel.hover_tree_at(self.cursor);
            panel.set_page_hovered(page_node);
            inspector_changed = old_highlight != panel.highlighted_element();
        }
        if self.hover_update_after.is_none() {
            self.update_page_hover();
        }
        log::trace!("cursor moved: ({x:.0}, {y:.0})");
        if self.address_press.is_some()
            && let Some(offset) = self.address_offset_under_pointer()
        {
            self.drag_address_to(offset);
        }
        if left_elements || tab_hover_changed || inspector_changed {
            self.redraw();
        }
        if self.context_menu.is_some()
            || (self.site_info_open
                && self
                    .site_info_popup()
                    .is_some_and(|p| p.contains(self.cursor)))
            || self.tab.page_source.is_some()
            || self
                .tab
                .elements
                .as_ref()
                .is_some_and(|panel| panel.contains(self.cursor))
        {
            self.set_hovered(None);
            self.redraw();
            return;
        }
        self.set_hovered(toolbar::hit_test(x, y, width));
        if self.page_press
            && let Some(point) = self.page_point(x, y)
            && let Some((anchor, _)) = self.tab.selection
        {
            self.tab.selection = Some((anchor, point));
            if let Some(layout) = &self.tab.page_layout {
                layout.set_selection(self.tab.selection);
            }
            self.tab.page = None;
            self.frame_key = None;
            self.redraw();
        }
        self.update_page_cursor();
    }

    /// Sets the page's `:hover` element to the one under the pointer and
    /// restyles the page when it changed.
    fn update_page_hover(&mut self) {
        let hovered_page_node = self.cursor.and_then(|(x, y)| {
            self.pointer_is_on_page(x, y)
                .then(|| self.page_node_at(x, y))
                .flatten()
        });
        if self.tab.selector_state.hovered != hovered_page_node {
            self.tab.selector_state.hovered = hovered_page_node;
            self.invalidate_page_style();
        }
    }

    /// Recomputes `:hover` once scrolling has settled; see
    /// [`SCROLL_HOVER_DELAY`].
    fn settle_scroll_hover(&mut self, now: Instant) {
        if self.hover_update_after.is_some_and(|due| now >= due) {
            self.hover_update_after = None;
            self.update_page_hover();
        }
    }

    fn pressed(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        if let Some(control) = self.tab.chrome.hovered {
            if control == Control::Address {
                if let Some(offset) = self.address_offset_under_pointer() {
                    let now = Instant::now();
                    let double = self.cursor.is_some_and(|(x, y)| {
                        self.last_address_click
                            .is_some_and(|(at, (last_x, last_y))| {
                                now.duration_since(at) < DOUBLE_CLICK
                                    && (x - last_x).abs() <= DOUBLE_CLICK_SLOP
                                    && (y - last_y).abs() <= DOUBLE_CLICK_SLOP
                            })
                    });
                    // A third click starts over rather than counting as
                    // another double-click.
                    self.last_address_click = if double {
                        None
                    } else {
                        self.cursor.map(|cursor| (now, cursor))
                    };
                    self.press_address(offset, double);
                }
            } else if control != Control::SiteInfo {
                self.tab.chrome.address_focused = false;
            }
            self.tab.chrome.pressed = Some(control);
            self.redraw();
        } else if self.cursor.is_some_and(|(_, y)| y < toolbar::PAGE_TOP) {
            let cursor_control = self.cursor.and_then(|(x, y)| {
                let width = window
                    .inner_size()
                    .to_logical::<f64>(window.scale_factor())
                    .width;
                toolbar::hit_test(x, y, width)
            });
            // Disabled controls still occupy toolbar space. Do not let a
            // click on Back or Forward fall through to dragging or zooming.
            if cursor_control.is_some() {
                return;
            }
            let now = Instant::now();
            let double = self
                .last_toolbar_click
                .is_some_and(|last| now - last < DOUBLE_CLICK);
            if double {
                self.last_toolbar_click = None;
                window.set_maximized(!window.is_maximized());
            } else {
                self.last_toolbar_click = Some(now);
                // Empty toolbar space moves the window, like a titlebar;
                // the system's own titlebar and frame keep working too.
                if let Err(error) = window.drag_window() {
                    log::debug!("window drag could not start: {error}");
                }
            }
        } else if self
            .cursor
            .is_some_and(|(x, y)| self.pointer_is_on_page(x, y))
        {
            self.page_press = true;
            self.tab.selection = self
                .cursor
                .and_then(|(x, y)| self.page_point(x, y))
                .map(|p| (p, p));
            if let Some(layout) = &self.tab.page_layout {
                layout.set_selection(self.tab.selection);
            }
            let target = self.cursor.and_then(|(x, y)| self.page_node_at(x, y));
            // Keys go to the page after a press on it, not the address bar.
            if self.tab.chrome.address_focused {
                self.tab.chrome.address_focused = false;
                self.frame_key = None;
            }
            self.tab.page_events.pointer_down(target);
            self.tab.selector_state.active = target;
            self.tab.selector_state.focused = target.filter(|node| {
                self.tab
                    .page_layout
                    .as_ref()
                    .is_some_and(|layout| layout.is_focusable(*node))
            });
            self.tab.selector_state.keyboard_focus = false;
            self.invalidate_page_style();
        }
    }

    /// Discards the page frame and marks the layout for restyling after an
    /// interaction selector changes.
    fn invalidate_page_style(&mut self) {
        self.tab.page = None;
        // Keep the old layout for scrolling and hit testing until `paint`
        // restyles; see `TabState::page_layout_stale`.
        self.tab.page_layout_stale = true;
        self.frame_key = None;
        self.redraw();
    }

    /// Converts a window point to document CSS pixels, including zoom and scroll.
    fn page_point(&self, x: f64, y: f64) -> Option<(f32, f32)> {
        if !self.pointer_is_on_page(x, y) {
            return None;
        }
        let window = self.window.as_ref()?;
        let size = window.inner_size();
        let scale = window.scale_factor();
        let card =
            toolbar::page_rect_with_find(size.width, size.height, scale, self.tab.find.is_some())?;
        let page_scale = scale * self.tab.page_zoom;
        Some((
            ((x * scale - card.x as f64) / page_scale) as f32,
            ((y * scale - card.y as f64) / page_scale) as f32 + self.tab.scroll_y,
        ))
    }

    fn update_page_cursor(&self) {
        let Some(window) = &self.window else {
            return;
        };
        let overlay = self.context_menu.is_some()
            || self.tab.page_source.is_some()
            || self
                .tab
                .elements
                .as_ref()
                .is_some_and(|panel| panel.contains(self.cursor));
        let keyword = self
            .cursor
            .filter(|_| !overlay)
            .and_then(|(x, y)| self.page_point(x, y))
            .and_then(|(x, y)| {
                self.tab
                    .page_layout
                    .as_ref()
                    .map(|layout| layout.cursor_at(x, y))
            })
            .unwrap_or(if self.tab.chrome.hovered == Some(Control::Address) {
                "text"
            } else {
                "default"
            });
        window.set_cursor_visible(keyword != "none");
        window.set_cursor(css_cursor_icon(keyword));
    }

    /// Returns the page node under a logical-pixel window point, matching the
    /// geometry and scroll position `paint` used to render the page card.
    fn page_node_at(&self, x: f64, y: f64) -> Option<html::NodeID> {
        let window = self.window.as_ref()?;
        let layout = self.tab.page_layout.as_ref()?;
        let size = window.inner_size();
        let scale = window.scale_factor();
        let card =
            toolbar::page_rect_with_find(size.width, size.height, scale, self.tab.find.is_some())?;
        let page_scale = scale * self.tab.page_zoom;
        layout.hit_test(
            ((x * scale - card.x as f64) / page_scale) as f32,
            ((y * scale - card.y as f64) / page_scale) as f32,
            self.tab.scroll_y,
        )
    }

    /// Whether `(x, y)` is over the document rather than the toolbar.
    ///
    /// Coordinates are logical pixels. A point on a toolbar control, including
    /// a disabled one, is not part of the page.
    fn pointer_is_on_page(&self, x: f64, y: f64) -> bool {
        if self.site_info_open
            && self
                .site_info_popup()
                .is_some_and(|p| p.contains(Some((x, y))))
        {
            return false;
        }
        let Some(window) = &self.window else {
            return false;
        };
        let width = window
            .inner_size()
            .to_logical::<f64>(window.scale_factor())
            .width;
        y >= toolbar::PAGE_TOP
            + if self.tab.find.is_some() {
                crate::find_in_page::HEIGHT as f64
            } else {
                0.0
            }
            && toolbar::hit_test(x, y, width).is_none()
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            let attributes = (self.platform.configure_window)(
                Window::default_attributes()
                    .with_title("BYUI Browser")
                    .with_inner_size(LogicalSize::new(1120.0, 720.0))
                    .with_min_inner_size(LogicalSize::new(420.0, 280.0)),
            );
            let window = Rc::new(
                event_loop
                    .create_window(attributes)
                    .unwrap_or_else(|error| {
                        log::error!("failed to create window: {error}");
                        panic!("failed to create window: {error}")
                    }),
            );
            (self.platform.window_created)(&window);
            log::info!(
                "window created: {}x{} physical pixels, scale factor {}",
                window.inner_size().width,
                window.inner_size().height,
                window.scale_factor()
            );
            let context = softbuffer::Context::new(window.clone()).unwrap_or_else(|error| {
                log::error!("failed to create drawing context: {error}");
                panic!("failed to create drawing context: {error}")
            });
            self.surface = Some(
                softbuffer::Surface::new(&context, window.clone()).unwrap_or_else(|error| {
                    log::error!("failed to create window surface: {error}");
                    panic!("failed to create window surface: {error}")
                }),
            );
            self.font = toolbar::load_ui_font((self.platform.ui_font_files)());
            self.source_font = crate::page_source::load_font();
            let theme = window.theme();
            self.window = Some(window);
            self.set_system_appearance(theme);
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if self
            .devtools_window
            .as_ref()
            .is_some_and(|window| window.id() == window_id)
        {
            match event {
                WindowEvent::CloseRequested => self.close_devtools_window(),
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed =>
                {
                    if self.tab.console_input.focused {
                        self.key_input(event);
                        return;
                    }
                    if self.storage_key(DevtoolsView::Window, &event.logical_key.as_ref()) {
                        return;
                    }
                    match event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            if let Some(panel) = &mut self.tab.devtools_panel
                                && panel.dismiss_menu()
                            {
                                if let Some(window) = &self.devtools_window {
                                    window.request_redraw();
                                }
                            } else {
                                self.close_devtools_window();
                            }
                        }
                        Key::Named(NamedKey::Delete) => {
                            let tab = self.tab.devtools_panel.as_ref().map(ElementsPanel::tab);
                            match tab {
                                // Clear: the selected row, else the selected
                                // origin or category.
                                Some(DockTab::Storage) => {
                                    if let Some(intent) =
                                        self.tab.devtools_panel.as_ref().and_then(|panel| {
                                            panel.storage.clear_or_delete_intent()
                                        })
                                    {
                                        self.perform_storage_intent(intent, None);
                                    }
                                }
                                Some(DockTab::Network) => self.tab.network_log.clear(),
                                Some(DockTab::Performance) => self.clear_performance(),
                                Some(DockTab::Console) => {
                                    if let Ok(mut console) = self.tab.console.lock() {
                                        console.clear();
                                    }
                                }
                                _ => {}
                            }
                            if let Some(panel) = &mut self.tab.devtools_panel {
                                panel.clear_active();
                            }
                            if let Some(window) = &self.devtools_window {
                                window.request_redraw();
                            }
                        }
                        Key::Named(key) => {
                            if let Some(panel) = &mut self.tab.devtools_panel {
                                panel.key(&key);
                            }
                            if let Some(window) = &self.devtools_window {
                                window.request_redraw();
                            }
                        }
                        _ => {}
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    if let Some(window) = &self.devtools_window {
                        let position = position.to_logical::<f64>(window.scale_factor());
                        self.devtools_cursor = Some((position.x, position.y));
                        window.request_redraw();
                    }
                }
                WindowEvent::CursorLeft { .. } => {
                    self.devtools_cursor = None;
                    if let Some(window) = &self.devtools_window {
                        window.request_redraw();
                    }
                }
                WindowEvent::MouseInput {
                    state: ElementState::Released,
                    button: MouseButton::Left,
                    ..
                } => {
                    if let (Some(panel), Some(cursor)) =
                        (&mut self.tab.devtools_panel, self.devtools_cursor)
                    {
                        let changed = match panel.tab_at(Some(cursor)) {
                            Some(tab) => {
                                self.last_elements_click = None;
                                panel.set_tab(tab);
                                if tab == DockTab::Storage {
                                    self.refresh_storage();
                                }
                                true
                            }
                            None if panel.tab() == DockTab::Storage => {
                                self.storage_click(DevtoolsView::Window, Some(cursor))
                            }
                            None => {
                                let node = panel.tree_row_node_at(Some(cursor));
                                let now = Instant::now();
                                let double = node.is_some_and(|node| {
                                    self.last_elements_click.is_some_and(|(last, last_node)| {
                                        last_node == node && now.duration_since(last) < DOUBLE_CLICK
                                    })
                                });
                                self.last_elements_click = node.map(|node| (now, node));
                                if double {
                                    self.last_elements_click = None;
                                    panel.double_click(Some(cursor))
                                } else {
                                    panel.click(Some(cursor))
                                }
                            }
                        };
                        if let Some(panel) = &mut self.tab.devtools_panel {
                            self.tab.console_input.focused = panel.tab() == DockTab::Console;
                            panel.set_console_prompt(self.tab.console_input.text().to_owned());
                        }
                        if changed && let Some(window) = &self.devtools_window {
                            window.request_redraw();
                        }
                    }
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Right,
                    ..
                } => {
                    if let Some(panel) = &mut self.tab.devtools_panel
                        && panel.context_click(self.devtools_cursor)
                        && let Some(window) = &self.devtools_window
                    {
                        window.request_redraw();
                    }
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let rows = match delta {
                        MouseScrollDelta::LineDelta(_, y) => -f64::from(y) * 3.0,
                        MouseScrollDelta::PixelDelta(position) => {
                            let scale = self
                                .devtools_window
                                .as_ref()
                                .map_or(1.0, |window| window.scale_factor());
                            -position.y / (18.0 * scale)
                        }
                    };
                    if let (Some(panel), Some(cursor)) =
                        (&mut self.tab.devtools_panel, self.devtools_cursor)
                        && panel.contains(Some(cursor))
                    {
                        panel.wheel(Some(cursor), rows);
                        if let Some(window) = &self.devtools_window {
                            window.request_redraw();
                        }
                    }
                }
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    if let Some(window) = &self.devtools_window {
                        window.request_redraw();
                    }
                }
                WindowEvent::ThemeChanged(_) | WindowEvent::RedrawRequested => {
                    self.paint_devtools();
                }
                _ => {}
            }
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                log::info!("window closed, exiting");
                event_loop.exit()
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => {
                log::trace!("key event: {:?}", event.state);
                if event.state == ElementState::Pressed && self.tab_drag_escape(&event.logical_key)
                {
                    return;
                }
                if self.tab.console_input.focused && event.state == ElementState::Pressed {
                    self.key_input(event);
                    return;
                }
                // The docked Storage tab's filter, editor, or focused table
                // keeps the keys it uses from the page and the browser.
                let key = event.logical_key.as_ref();
                match event.state {
                    ElementState::Pressed if self.storage_key(DevtoolsView::Dock, &key) => {
                        return;
                    }
                    ElementState::Released
                        if self.storage_captures_key(DevtoolsView::Dock, &key) =>
                    {
                        return;
                    }
                    _ => {}
                }
                if event.state == ElementState::Released {
                    let modifiers = self.modifiers;
                    let page_has_focus = !self.tab.chrome.address_focused
                        && !self.tab.find.as_ref().is_some_and(|find| find.focused)
                        && self.tab.page_source.is_none();
                    if page_has_focus {
                        self.tab.page_events.keyup(
                            Self::page_key_name(&event.logical_key.as_ref()),
                            Self::page_key_code(&event),
                            0,
                            modifiers.control_key(),
                            modifiers.shift_key(),
                            modifiers.alt_key(),
                            modifiers.super_key(),
                            event.repeat,
                        );
                    }
                }
                if event.state == ElementState::Pressed && self.page_has_keyboard_focus() {
                    let outcome = self.tab.page_events.key(browser::KeyInput {
                        key: Self::page_key_name(&event.logical_key.as_ref()),
                        code: Self::page_key_code(&event),
                        text: event.text.as_ref().map(ToString::to_string),
                        location: 0,
                        modifiers: self.page_modifiers(),
                        repeat: event.repeat,
                    });
                    // The session published the new caret before answering.
                    let focus = self.tab.page_events.focus();
                    self.apply_page_focus(focus);
                    if !outcome.allowed || outcome.handled {
                        return;
                    }
                }
                if event.state == ElementState::Pressed
                    && (self.site_info_escape(&event.logical_key)
                        || self.tab_shortcut(&event.logical_key))
                {
                    return;
                }
                if event.state == ElementState::Pressed && !self.tab.selector_state.keyboard_focus {
                    self.tab.selector_state.keyboard_focus = true;
                    if self.tab.selector_state.focused.is_some() {
                        self.invalidate_page_style();
                    }
                }
                if event.state == ElementState::Pressed && self.find_key(&event.logical_key) {
                    return;
                }
                // Address editing and the context menu share one key event.
                if event.state == ElementState::Pressed {
                    self.key_pressed(&event.logical_key);
                }
                self.key_input(event);
            }
            WindowEvent::ThemeChanged(theme) => self.set_system_appearance(Some(theme)),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.cancel_tab_drag();
                self.sync_platform_window();
                if log::log_enabled!(log::Level::Debug) {
                    match &event {
                        WindowEvent::Resized(size) => {
                            log::trace!("resized: {}x{}", size.width, size.height)
                        }
                        WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                            log::trace!("scale factor changed: {scale_factor}")
                        }
                        _ => {}
                    }
                }
                if matches!(event, WindowEvent::ScaleFactorChanged { .. })
                    && let Some(window) = &self.window
                {
                    self.tab
                        .page_events
                        .set_device_pixel_ratio(window.scale_factor() * self.tab.page_zoom);
                }
                self.dismiss_context_menu();
                if self.site_info_open && self.site_info_popup().is_none() {
                    self.dismiss_site_info();
                }
                self.resize_elements();
                self.reveal_active_tab();
                self.refresh_hover();
                self.redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let Some(window) = &self.window else {
                    return;
                };
                let position = position.to_logical::<f64>(window.scale_factor());
                self.cursor_moved(position.x, position.y);
            }
            WindowEvent::CursorLeft { .. } => {
                self.cancel_tab_drag();
                self.cursor = None;
                self.redraw();
                self.page_press = false;
                self.set_hovered(None);
                if self.tab.selector_state.hovered.take().is_some() {
                    self.invalidate_page_style();
                }
                if self.context_menu.is_some() {
                    self.redraw();
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => self.left_mouse_input(state),
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Middle,
                ..
            } => self.middle_mouse_input(state),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } => {
                if let Some(window) = &self.window {
                    let size = window.inner_size();
                    let scale = window.scale_factor();
                    if self.site_info_open
                        && self
                            .site_info_popup()
                            .is_some_and(|p| p.contains(self.cursor))
                    {
                        return;
                    }
                    self.dismiss_site_info();
                    self.open_context_menu(size.width, size.height, scale);
                }
            }
            WindowEvent::Focused(false) => {
                self.cancel_tab_drag();
                if let Some(panel) = &mut self.tab.elements {
                    panel.dock_mouse(None, false);
                }
                self.dismiss_context_menu();
                self.dismiss_site_info();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let scale = self
                    .window
                    .as_ref()
                    .map_or(1.0, |window| window.scale_factor());
                // Panels scroll by text rows; the page scrolls by CSS pixels.
                let (rows, page_pixels) = match delta {
                    MouseScrollDelta::LineDelta(_, y) => {
                        (-f64::from(y) * 3.0, -y * 3.0 * WHEEL_LINE_SCROLL)
                    }
                    MouseScrollDelta::PixelDelta(position) => {
                        log::trace!("scroll: {:.1} px", position.y);
                        (-position.y / (18.0 * scale), (-position.y / scale) as f32)
                    }
                };
                if let (Some(source), Some(window)) = (&mut self.tab.page_source, &self.window) {
                    let size = window.inner_size().to_logical::<f64>(window.scale_factor());
                    source.wheel(rows, size.width, size.height);
                    self.redraw();
                } else if let Some(panel) = &mut self.tab.elements
                    && panel.contains(self.cursor)
                {
                    panel.wheel(self.cursor, rows);
                    self.redraw();
                } else if self
                    .cursor
                    .is_some_and(|(x, y)| self.pointer_is_on_page(x, y))
                {
                    self.scroll_page_by(page_pixels);
                }
            }
            WindowEvent::RedrawRequested => self.paint(),
            _ => {}
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::OpenDevtools { tab, document } => {
                if self
                    .tab_state(tab)
                    .is_some_and(|state| state.document_id == document)
                {
                    self.switch_tab(tab);
                    self.toggle_elements();
                }
            }
            event => self.handle_user_event(event),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.exit_requested {
            event_loop.exit();
            return;
        }
        self.sync_platform_window();
        self.tabs.update_url(self.tab.id, &self.tab.address);
        self.poll_reloads();
        if let Some(window) = &self.window {
            self.alerts.present(window, self.tab.id);
        }
        self.settle_scroll_hover(Instant::now());
        let animation_frame = self.pump_animations();
        let loading_frame = self.pump_loading_bar_at(Instant::now());
        let tab_frame = self.pump_tab_motion_at(Instant::now());
        event_loop.set_control_flow(
            match self
                .wakeup_deadline(Instant::now(), animation_frame)
                .into_iter()
                .chain(loading_frame)
                .chain(tab_frame)
                .min()
            {
                Some(deadline) => ControlFlow::WaitUntil(deadline),
                None => ControlFlow::Wait,
            },
        );

        self.evaluate_pending_scripts();
        self.answer_mcp_waiters();
    }
}

impl App {
    /// Hands the shown document to its page session once a frame is on
    /// screen, so its scripts run.
    fn evaluate_pending_scripts(&mut self) {
        // `frame_key` is set only after a frame has been presented, so the
        // window is on screen before the page script can request an alert.
        if self.tab.scripts_evaluated || self.frame_key.is_none() {
            return;
        }
        let Some(page) = self.tab.loaded_page.clone() else {
            return;
        };
        self.tab.scripts_evaluated = true;
        log::debug!("evaluating page scripts for {}", page.url);
        // Leave this thread in the event loop. The script runs on the page
        // session thread and asks the loop to present an alert; joining that
        // thread here would deadlock. The session stays alive so a later
        // click can run element and `document` listeners.
        self.tab.document_id += 1;
        let tab = self.tab.id;
        let document = self.tab.document_id;
        self.alerts.set_document(tab, document);
        let alerts = self.alerts.sink(tab, document);
        let device_pixel_ratio = self.window.as_ref().map_or(self.tab.page_zoom, |window| {
            window.scale_factor() * self.tab.page_zoom
        });
        let viewport = self.tab.page_layout.as_ref().map(|layout| {
            let (width, height) = layout.css_size();
            webapis::ViewportSize { width, height }
        });
        let proxy = self.proxy.clone();
        let navigate = Arc::new(move |url, behavior| {
            if let Some(proxy) = &proxy {
                let _ = proxy.send_event(UserEvent::LocationNavigate {
                    tab,
                    document,
                    url,
                    behavior,
                });
            }
        });
        let proxy = self.proxy.clone();
        self.tab.page_events.watch_focus(Arc::new(move |focus| {
            if let Some(proxy) = &proxy {
                let _ = proxy.send_event(UserEvent::FocusChanged {
                    tab,
                    document,
                    focus: Box::new(focus),
                });
            }
        }));
        let proxy = self.proxy.clone();
        self.tab
            .page_events
            .watch_dom(Arc::new(move |dom, stylesheets| {
                if let Some(proxy) = &proxy {
                    let _ = proxy.send_event(UserEvent::DomChanged {
                        tab,
                        document,
                        dom: Box::new(dom),
                        stylesheets,
                    });
                }
            }));
        let fetch_proxy = self.proxy.clone();
        let fetch_observer: Option<webapis::FetchObserver> = fetch_proxy.map(|proxy| {
            Arc::new(move |record| {
                let _ = proxy.send_event(UserEvent::FetchRequestCompleted {
                    tab,
                    document,
                    record,
                });
            }) as webapis::FetchObserver
        });
        self.tab.page_events.load_with_viewport_and_fetch_observer(
            &page,
            Arc::new(crate::content::DevtoolsConsole(Arc::clone(
                &self.tab.console,
            ))),
            alerts,
            self.runtime.clone(),
            device_pixel_ratio,
            viewport,
            navigate,
            Some(Arc::clone(&self.tab.performance)),
            fetch_observer,
        );
        // Storage left open across navigation reads the new page's session,
        // whose scripts are queued ahead of the read.
        self.refresh_storage();
        // A dock left on Compatibility across navigation audits the new
        // page now that its scripts are queued ahead of the audit.
        if self.tab.elements.as_ref().is_some_and(|panel| {
            panel.tab() == DockTab::Compatibility && *panel.compat.state() == CompatState::Idle
        }) {
            self.start_audit();
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.tab.page_events.unload();
        for tab in self.inactive.values() {
            tab.page_events.unload();
        }
        self.alerts.shutdown();
    }
}

/// The focused single-line field of `tab` and the part of its value it
/// shows while scrolled horizontally; `None` when it is not scrolled.
fn visible_control_text(tab: &TabState) -> Option<(html::NodeID, String)> {
    let (node, scroll) = tab.control_scroll?;
    let state = tab
        .page_focus
        .text
        .as_ref()
        .filter(|state| state.node == node)?;
    let scroll = scroll.min(state.selection.start);
    Some((node, state.value.get(scroll..)?.to_owned()))
}

/// Adds `events` to the Performance timeline `log`. A free function so
/// closures that already borrow other `App` fields can record.
fn record_events(log: &Mutex<PerformanceLog>, events: impl IntoIterator<Item = TimelineEvent>) {
    if let Ok(mut log) = log.lock() {
        log.extend(events);
    }
}

/// Splits each completed Fetch request into the engine phases that can explain
/// a slow Network bar. Events without a paired endpoint are intentionally not
/// shown: an unfinished request has no meaningful duration yet.
fn network_phase_timeline(events: &[NetworkEvent]) -> Vec<TimelineEvent> {
    #[derive(Default)]
    struct Starts {
        url: String,
        request: Option<Instant>,
        cache: Option<Instant>,
        preflight: Option<Instant>,
        queue: Option<Instant>,
        transport: Option<Instant>,
        headers: Option<Instant>,
        finalized: Option<Instant>,
    }

    let mut ordered = events.to_vec();
    ordered.sort_by_key(|event| event.at);
    let mut starts: HashMap<u64, Starts> = HashMap::new();
    let mut timeline = Vec::new();
    for event in ordered {
        let state = starts.entry(event.request_id).or_default();
        state.url = event.url.clone();
        match event.phase {
            NetworkPhase::Started => state.request = Some(event.at),
            NetworkPhase::Prepared => {
                record_network_phase(
                    &mut timeline,
                    "Prepare",
                    state.request,
                    event.at,
                    &state.url,
                );
            }
            NetworkPhase::CacheLookup => state.cache = Some(event.at),
            NetworkPhase::CacheHit | NetworkPhase::CacheMiss => {
                record_network_phase(
                    &mut timeline,
                    "Cache lookup",
                    state.cache,
                    event.at,
                    &state.url,
                );
            }
            NetworkPhase::PreflightStarted => state.preflight = Some(event.at),
            NetworkPhase::PreflightCompleted => {
                record_network_phase(
                    &mut timeline,
                    "CORS preflight",
                    state.preflight,
                    event.at,
                    &state.url,
                );
            }
            NetworkPhase::QueueStarted => state.queue = Some(event.at),
            NetworkPhase::QueueAdmitted => {
                record_network_phase(&mut timeline, "Queue", state.queue, event.at, &state.url);
            }
            NetworkPhase::TransportStarted => state.transport = Some(event.at),
            NetworkPhase::ResponseHeaders => {
                record_network_phase(
                    &mut timeline,
                    "Transport",
                    state.transport,
                    event.at,
                    &state.url,
                );
                state.headers = Some(event.at);
            }
            NetworkPhase::ResponseFinalized => {
                record_network_phase(
                    &mut timeline,
                    "Response policy",
                    state.headers.or(state.cache),
                    event.at,
                    &state.url,
                );
                state.finalized = Some(event.at);
            }
            NetworkPhase::Completed | NetworkPhase::Failed | NetworkPhase::Aborted => {
                let label = match event.phase {
                    NetworkPhase::Completed => "Deliver response",
                    NetworkPhase::Failed => "Request failure",
                    NetworkPhase::Aborted => "Request abort",
                    _ => unreachable!(),
                };
                record_network_phase(
                    &mut timeline,
                    label,
                    state.finalized.or(state.headers).or(state.request),
                    event.at,
                    &state.url,
                );
            }
            NetworkPhase::PreflightCacheHit
            | NetworkPhase::PreflightCacheMiss
            | NetworkPhase::Redirect => {}
        }
    }
    timeline
}

/// Appends one labelled Network segment when both lifecycle boundaries exist.
fn record_network_phase(
    timeline: &mut Vec<TimelineEvent>,
    phase: &str,
    start: Option<Instant>,
    end: Instant,
    url: &str,
) {
    let Some(start) = start else {
        return;
    };
    timeline.push(TimelineEvent::new(
        EventCategory::Network,
        format!("{phase} {url}"),
        start,
        end.saturating_duration_since(start),
    ));
}

/// Infers the current resource class from a completed redacted request URL.
fn resource_type_for_url(url: &str) -> devtools::network::ResourceType {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    if path.ends_with(".css") {
        devtools::network::ResourceType::Stylesheet
    } else if path.ends_with(".js") || path.ends_with(".mjs") {
        devtools::network::ResourceType::Script
    } else if matches!(
        path.rsplit('.').next(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico")
    ) {
        devtools::network::ResourceType::Image
    } else {
        devtools::network::ResourceType::Other
    }
}

/// Copies the session's Network, Console, and Performance data into a
/// DevTools `panel` so it shows the latest entries.
fn sync_devtools_panel(
    panel: &mut ElementsPanel,
    network: &devtools::network::NetworkLog,
    console: &Mutex<devtools::Console>,
    performance: &Mutex<PerformanceLog>,
) {
    panel.set_network(network.clone());
    if let Ok(console) = console.lock() {
        panel.set_console(console.clone());
    }
    if let Ok(performance) = performance.lock() {
        panel.set_performance(performance.clone());
    }
}

/// Opens the browser window described by `platform` and runs it until the
/// user closes it.
///
/// Reads the logging options (`--log-level`, `-v`, `-q`, `--log-file`,
/// `--no-log-file`; see [`common::logging::USAGE`]) from the process's
/// command line before anything else, and prints usage and exits for `-h` /
/// `--help`. Unless told otherwise, the log is also written to
/// [`browser::default_log_file`]. Other arguments are reported as ignored;
/// the shell takes no others yet.
pub fn run(platform: Platform) -> Result<(), EventLoopError> {
    let default_log = browser::default_log_file().ok();
    let command_line =
        common::logging::init_from_command_line_with_default_file(default_log.clone());
    if command_line.help_requested {
        println!(
            "Usage: {} [options]\n\n{}\n\n{}\n\n{}",
            env!("CARGO_PKG_NAME"),
            crate::mcp_bridge::USAGE,
            common::logging::USAGE,
            browser::log_file_help(default_log.as_deref())
        );
        return Ok(());
    }
    let mut mcp = false;
    for argument in &command_line.remaining {
        if argument == crate::mcp_bridge::FLAG {
            mcp = true;
        } else {
            log::warn!("ignoring unrecognized argument `{argument}`");
        }
    }
    log::info!(
        "starting BYUI Browser {} on {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    );
    crate::content::load_page_font((platform.page_font_files)());
    crate::page_fonts::load_page_font_faces((platform.page_font_faces)());
    log::debug!("creating event loop");
    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = App::new(platform);
    app.alerts.set_proxy(event_loop.create_proxy());
    app.proxy = Some(event_loop.create_proxy());
    if mcp {
        crate::mcp_bridge::spawn(event_loop.create_proxy());
    }
    let result = event_loop.run_app(&mut app);
    log::info!("event loop exited");
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_diagnostics_are_split_into_bottleneck_phases() {
        let origin = Instant::now();
        let event = |phase, millis| NetworkEvent {
            request_id: 7,
            phase,
            at: origin + Duration::from_millis(millis),
            url: "https://example.test/app.js".into(),
            status: (millis >= 9).then_some(200),
            from_cache: false,
            redirect_count: 0,
            redirect_target: None,
            method: None,
            request_headers: Vec::new(),
            response_headers: Vec::new(),
        };
        let timeline = network_phase_timeline(&[
            event(NetworkPhase::Started, 0),
            event(NetworkPhase::Prepared, 2),
            event(NetworkPhase::CacheLookup, 2),
            event(NetworkPhase::CacheMiss, 3),
            event(NetworkPhase::QueueStarted, 3),
            event(NetworkPhase::QueueAdmitted, 8),
            event(NetworkPhase::TransportStarted, 8),
            event(NetworkPhase::ResponseHeaders, 18),
            event(NetworkPhase::ResponseFinalized, 20),
            event(NetworkPhase::Completed, 21),
        ]);
        let phases: Vec<_> = timeline.iter().map(|event| event.label.as_str()).collect();
        assert_eq!(
            phases,
            [
                "Prepare https://example.test/app.js",
                "Cache lookup https://example.test/app.js",
                "Queue https://example.test/app.js",
                "Transport https://example.test/app.js",
                "Response policy https://example.test/app.js",
                "Deliver response https://example.test/app.js",
            ]
        );
        assert_eq!(timeline[2].duration, Duration::from_millis(5));
        assert_eq!(timeline[3].duration, Duration::from_millis(10));
    }

    fn app() -> App {
        App::with_runtime(
            Platform {
                configure_window: |attributes| attributes,
                window_created: |_| {},
                window_changed: |_| false,
                ui_font_files: Vec::new,
                page_font_files: Vec::new,
                page_font_faces: Vec::new,
                window_controls_inset: 0.0,
            },
            browser::BrowserRuntime::in_memory(),
            None,
        )
    }

    /// Mirrors the event loop's consumed-key check before page-key handling.
    fn type_find_with_named_spaces(app: &mut App, text: &str) {
        for c in text.chars() {
            let key = if c == ' ' {
                Key::Named(NamedKey::Space)
            } else {
                Key::Character(c.to_string().into())
            };
            if !app.find_key(&key) {
                app.key_pressed(&key);
                panic!("Find did not consume {key:?}");
            }
        }
    }

    #[test]
    fn find_named_space_types_phrases_with_real_counts_and_highlight_ranges() {
        let page=browser::Page {url:"byui://test".into(),
            html:"<body><p>Start Welcome <span>to</span> BYUI <b>Browser</b> end</p><button>Click <span>Me</span></button></body>".into(),
            stylesheets:vec!["body {height:2000px}".into()],scripts:vec![], resources: Default::default() };
        for query in [
            "Welcome to",
            "BYUI Browser",
            "Click Me",
            "Welcome  to",
            " Welcome  to ",
        ] {
            let mut app = app();
            app.page_loaded("byui://test", page.clone());
            app.open_find();
            let layout = crate::content::PageLayout::new(&page, 600, 150);
            assert!(layout.max_scroll() > 100.0);
            app.tab
                .find
                .as_mut()
                .unwrap()
                .replace_runs(layout.find_text());
            app.tab.page_layout = Some(layout);
            app.tab.scroll_y = 100.0;
            let history = app.tab.browser_state.clone();
            let address = app.tab.address.clone();
            type_find_with_named_spaces(&mut app, query);
            let find = app.tab.find.as_ref().unwrap();
            assert_eq!(find.query, query);
            assert_eq!(find.count(), "1/1", "{query}");
            assert!(
                find.highlight_ranges(false).len() >= 2,
                "phrase crosses fragments: {query}"
            );
            assert_eq!(
                app.tab.scroll_y, 100.0,
                "Space must not invoke page scrolling"
            );
            assert_eq!(app.tab.address, address);
            assert_eq!(app.tab.browser_state, history);
        }
    }

    #[test]
    fn find_spaces_preserve_editing_and_shift_space_does_not_page_scroll() {
        let mut app = app();
        app.open_find();
        type_find_with_named_spaces(&mut app, "  Welcome  to  ");
        assert_eq!(app.tab.find.as_ref().unwrap().query, "  Welcome  to  ");
        assert!(app.find_key(&Key::Named(NamedKey::Backspace)));
        assert_eq!(app.tab.find.as_ref().unwrap().query, "  Welcome  to ");
        app.find_key(&Key::Named(NamedKey::Home));
        app.find_key(&Key::Named(NamedKey::Delete));
        assert_eq!(app.tab.find.as_ref().unwrap().query, " Welcome  to ");
        app.find_key(&Key::Named(NamedKey::End));
        app.modifiers = ModifiersState::SHIFT;
        assert!(app.find_key(&Key::Named(NamedKey::Space)));
        assert_eq!(app.tab.find.as_ref().unwrap().query, " Welcome  to  ");
        app.modifiers = ModifiersState::empty();
        assert!(app.find_key(&Key::Character(" ".into())));
        assert_eq!(app.tab.find.as_ref().unwrap().query, " Welcome  to   ");
        app.tab.find.as_mut().unwrap().select_all();
        type_find_with_named_spaces(&mut app, "   ");
        assert_eq!(app.tab.find.as_ref().unwrap().count(), "0/0");
        assert!(
            app.tab
                .find
                .as_ref()
                .unwrap()
                .highlight_ranges(false)
                .is_empty()
        );
        app.begin_address_edit();
        assert!(
            !app.find_key(&Key::Named(NamedKey::Space)),
            "Find must not intercept address input"
        );
    }

    #[test]
    fn find_shortcut_and_focus_keep_query_separate_from_address() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let history = app.tab.browser_state.clone();
        let address = app.tab.address.clone();
        app.modifiers = ModifiersState::CONTROL;
        assert!(app.find_key(&Key::Character("f".into())));
        assert!(app.tab.chrome.find_open);
        assert!(!app.tab.chrome.address_focused);
        app.modifiers = ModifiersState::empty();
        assert!(app.find_key(&Key::Character("Welcome".into())));
        assert_eq!(app.tab.find.as_ref().unwrap().query, "Welcome");
        assert_eq!(app.tab.address, address);
        assert_eq!(app.tab.browser_state, history);
        app.begin_address_edit();
        assert!(!app.tab.find.as_ref().unwrap().focused);
        assert!(!app.find_key(&Key::Character("x".into())));
        #[cfg(target_os = "macos")]
        {
            app.modifiers = ModifiersState::SUPER;
            assert!(app.find_key(&Key::Character("f".into())));
        }
    }

    #[test]
    fn find_enter_shift_enter_escape_and_close_button() {
        let mut app = app();
        app.open_find();
        let page = browser::welcome_page();
        let layout = crate::content::PageLayout::new(&page, 600, 200);
        let find = app.tab.find.as_mut().unwrap();
        find.replace_runs(layout.find_text());
        find.insert("o");
        let initial = find.count();
        app.find_key(&Key::Named(NamedKey::Enter));
        assert_ne!(app.tab.find.as_ref().unwrap().count(), initial);
        app.modifiers = ModifiersState::SHIFT;
        app.find_key(&Key::Named(NamedKey::Enter));
        assert_eq!(app.tab.find.as_ref().unwrap().count(), initial);
        app.modifiers = ModifiersState::empty();
        assert!(app.find_key(&Key::Named(NamedKey::Escape)));
        assert!(app.tab.find.is_none());
        app.open_find();
        let rect = FindInPage::regions(420.0)
            .into_iter()
            .find(|(a, _)| *a == FindAction::Close)
            .unwrap()
            .1;
        app.cursor = Some(((rect.x() + 1.0) as f64, (rect.y() + 1.0) as f64));
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert!(app.tab.find.is_none());
        assert!(!app.tab.chrome.find_open);
    }

    #[test]
    fn find_remains_independent_of_panels_navigation_and_zoom() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.open_find();
        app.tab.find.as_mut().unwrap().insert("welcome");
        app.show_elements();
        assert!(!app.tab.find.as_ref().unwrap().focused);
        app.key_pressed(&Key::Named(NamedKey::Escape));
        assert!(app.tab.elements.is_none());
        app.show_page_source();
        assert!(app.tab.page_source.is_some());
        assert!(app.tab.find.is_some());
        app.close_page_source();
        app.page_loaded("byui://welcome", browser::welcome_page());
        assert!(app.tab.find_reveal);
        assert!(app.tab.page_layout.is_none());
        assert_eq!(app.tab.find.as_ref().unwrap().query, "welcome");
        app.set_page_zoom(1.25);
        assert!(app.tab.find_reveal);
        assert!(app.tab.find.is_some());
        let history = app.tab.browser_state.clone();
        app.refresh = None;
        app.activate(Control::Reload);
        assert_eq!(app.tab.browser_state, history);
        assert!(app.tab.find.is_some());
    }

    #[test]
    fn address_load_bar_animates_only_while_the_active_tab_is_loading() {
        let mut app = app();
        let now = Instant::now();
        let id = app.begin_loading();
        let loading_tab = app.tab.id;
        app.tab.loading_started = Some(now);
        app.tab.loading_bar_frame = Some(now + ANIMATION_FRAME_INTERVAL);
        assert_eq!(
            app.pump_loading_bar_at(now),
            Some(now + ANIMATION_FRAME_INTERVAL)
        );
        let next = app
            .pump_loading_bar_at(now + ANIMATION_FRAME_INTERVAL)
            .expect("another frame");
        assert_eq!(next, now + 2 * ANIMATION_FRAME_INTERVAL);
        app.new_tab();
        assert_eq!(app.pump_loading_bar_at(now), None);
        assert_eq!(app.wakeup_deadline(now, None), None);
        app.switch_tab(loading_tab);
        assert!(app.tab.chrome.loading);
        assert_eq!(
            app.wakeup_deadline(now, None),
            Some(now + 2 * ANIMATION_FRAME_INTERVAL)
        );
        app.finish_loading(id);
        assert!(!app.tab.chrome.loading);
        assert!(app.tab.loading_started.is_none());
        assert_eq!(app.pump_loading_bar_at(now), None);
        assert_eq!(app.wakeup_deadline(now, None), None);
    }

    #[test]
    fn loading_completions_only_clear_the_latest_operation() {
        let mut app = app();
        let old = app.begin_loading();
        let current = app.begin_loading();
        app.finish_loading(old);
        assert!(app.tab.chrome.loading);
        app.finish_loading(current);
        assert!(!app.tab.chrome.loading);
    }

    #[test]
    fn navigation_success_failure_and_stale_completion_update_loading_safely() {
        let mut app = app();
        for failed in [false, true] {
            app.tab.navigation_id += 1;
            let id = app.tab.navigation_id;
            let loading = app.begin_loading();
            app.tab.navigation_loading = Some((id, loading));
            app.navigation_finished(
                id - 1,
                navigation("old", Ok(browser::welcome_page())),
                NavigationBehavior::Auto,
            );
            assert!(app.tab.chrome.loading);
            let result = if failed {
                Err(browser::LoadError::Status {
                    status: 500,
                    status_text: "Error".into(),
                })
            } else {
                Ok(browser::welcome_page())
            };
            app.navigation_finished(
                id,
                navigation("byui://welcome", result),
                NavigationBehavior::Auto,
            );
            assert!(!app.tab.chrome.loading);
        }
    }

    #[test]
    fn reload_completion_preserves_newer_navigation_and_history() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let history = app.tab.browser_state.clone();
        let id = app.begin_loading();
        let done = Rc::new(std::cell::Cell::new(false));
        let probe = done.clone();
        app.tab.reload_completion = Some((id, Box::new(move || probe.get())));
        app.poll_reload();
        assert!(app.tab.chrome.loading);
        let newer = app.begin_loading();
        done.set(true);
        app.poll_reload();
        assert!(app.tab.chrome.loading);
        assert!(app.tab.reload_completion.is_none());
        app.finish_loading(newer);
        assert!(!app.tab.chrome.loading);
        assert_eq!(app.tab.browser_state, history);
    }

    #[test]
    fn real_reload_success_and_failure_clear_loading_without_changing_history() {
        let mut app = app();
        for url in ["byui://welcome", "unsupported://invalid"] {
            app.tab.browser_state.record_visit(url);
            let history = app.tab.browser_state.clone();
            let page = app.tab.loaded_page.clone();
            app.activate(Control::Reload);
            assert!(app.tab.chrome.loading);
            let deadline = Instant::now() + Duration::from_secs(5);
            while app.tab.chrome.loading {
                assert!(
                    Instant::now() < deadline,
                    "Reload completion was not observed"
                );
                app.poll_reload();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(app.tab.reload_completion.is_none());
            assert_eq!(app.tab.browser_state, history);
            assert_eq!(app.tab.loaded_page, page);
        }
    }

    #[test]
    fn navigation_completion_does_not_clear_a_newer_reload_indicator() {
        let mut app = app();
        let navigation_loading = app.begin_loading();
        app.tab.navigation_id = 1;
        app.tab.navigation_loading = Some((1, navigation_loading));
        let reload_loading = app.begin_loading();
        app.navigation_finished(
            1,
            navigation("byui://welcome", Ok(browser::welcome_page())),
            NavigationBehavior::Auto,
        );
        assert!(app.tab.chrome.loading);
        app.finish_loading(reload_loading);
        assert!(!app.tab.chrome.loading);
    }

    #[test]
    fn missing_loader_or_reload_url_never_leaves_loading_active() {
        let mut app = app();
        app.loader = None;
        app.start_navigation("https://example.com");
        assert!(!app.tab.chrome.loading);
        app.activate(Control::Reload);
        assert!(!app.tab.chrome.loading);
        app.begin_loading();
        app.tab.address = "byui://welcome".into();
        app.submit_address();
        assert!(!app.tab.chrome.loading);
    }

    #[test]
    fn devtools_stay_open_across_navigation_and_show_the_new_page() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.show_elements();
        app.select_dock_tab(DockTab::Compatibility);
        assert!(matches!(
            app.tab.elements.as_ref().unwrap().compat.state(),
            CompatState::Ready(_)
        ));
        if let Ok(mut console) = app.tab.console.lock() {
            console.log(devtools::Level::Log, "from the old page");
        }
        let audit_before = app.tab.audit_id;

        let next = browser::Page {
            url: "byui://test/next".into(),
            html: "<html><body><article><h1>Next</h1></article></body></html>".into(),
            stylesheets: Vec::new(),
            scripts: Vec::new(),
            resources: Default::default(),
        };
        app.page_loaded("byui://test/next", next);
        let panel = app.tab.elements.as_ref().expect("the dock stays open");
        assert_eq!(panel.tab(), DockTab::Compatibility, "the tab is kept");
        assert_eq!(
            *panel.compat.state(),
            CompatState::Idle,
            "the old page's audit is not shown for the new page"
        );
        assert!(
            app.tab.audit_id > audit_before,
            "a running audit is discarded"
        );
        assert!(app.tab.console.lock().unwrap().entries().is_empty());
        app.select_dock_tab(DockTab::Elements);
        let mut frame = tiny_skia::Pixmap::new(800, 600).unwrap();
        let panel = app.tab.elements.as_mut().unwrap();
        panel.draw(&mut frame, 1.0, false, None, None, None);
        assert!(
            panel.shows_element("article"),
            "Elements shows the new tree"
        );
        assert_eq!(
            app.tab.browser_state.current_url(),
            Some("byui://test/next")
        );

        // A failed load keeps DevTools open too, on the error page.
        app.tab.navigation_id += 1;
        let id = app.tab.navigation_id;
        app.navigation_finished(
            id,
            navigation(
                "https://missing.test/",
                Err(browser::LoadError::Status {
                    status: 404,
                    status_text: "Not Found".into(),
                }),
            ),
            NavigationBehavior::Auto,
        );
        let panel = app.tab.elements.as_ref().expect("the dock stays open");
        assert!(!panel.shows_element("article"));
    }

    #[test]
    fn inspect_and_source_are_separate_actions_with_independent_interfaces() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let before = app.tab.browser_state.clone();
        let page = app.tab.loaded_page.clone();
        app.refresh = None;
        app.tab.scripts_evaluated = true;
        app.cursor = Some((100.0, 100.0));
        app.open_context_menu(800, 600, 1.0);
        app.cursor = Some(app.context_menu.unwrap().item_center(4));
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert!(app.tab.elements.is_some());
        assert!(app.tab.page_source.is_none());
        app.tab.elements.as_mut().unwrap().resize(800.0, 600.0);
        app.cursor = Some((100.0, 100.0));
        app.open_context_menu(800, 600, 1.0);
        app.cursor = Some(app.context_menu.unwrap().item_center(3));
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert!(app.tab.page_source.is_some());
        assert!(app.tab.elements.is_some());
        app.key_pressed(&Key::Named(NamedKey::Escape));
        assert!(app.tab.page_source.is_none());
        assert!(
            app.tab.elements.is_some(),
            "closing source must not close inspector"
        );
        app.show_page_source();
        app.close_elements();
        assert!(
            app.tab.page_source.is_some(),
            "closing inspector must not close source"
        );
        app.key_pressed(&Key::Named(NamedKey::Escape));
        assert!(app.tab.page_source.is_none());
        assert_eq!(app.tab.browser_state, before);
        assert_eq!(app.tab.loaded_page, page);
        assert!(app.tab.scripts_evaluated);
    }

    #[test]
    fn audit_compatibility_opens_the_dock_on_its_tab_with_a_report() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.tab.scripts_evaluated = true;
        app.cursor = Some((100.0, 100.0));
        app.open_context_menu(800, 600, 1.0);
        app.cursor = Some(app.context_menu.unwrap().item_center(5));
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        let panel = app.tab.elements.as_ref().expect("the dock opens");
        assert_eq!(panel.tab(), DockTab::Compatibility);
        // Without an event loop the audit runs inline.
        let CompatState::Ready(report) = panel.compat.state() else {
            panic!("audit should have finished: {:?}", panel.compat.state());
        };
        assert!(report.features_checked > 0);
        assert!(app.tab.page_source.is_none());
    }

    #[test]
    fn narrow_dock_selector_switches_tabs_and_runs_compatibility_audit() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.show_elements();
        app.tab.elements.as_mut().unwrap().resize(360.0, 600.0);
        app.cursor = Some(
            app.tab
                .elements
                .as_ref()
                .unwrap()
                .tab_center(DockTab::Elements),
        );
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        app.cursor = Some(
            app.tab
                .elements
                .as_ref()
                .unwrap()
                .tab_choice_center(DockTab::Compatibility),
        );
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        let panel = app.tab.elements.as_ref().unwrap();
        assert_eq!(panel.tab(), DockTab::Compatibility);
        assert!(matches!(panel.compat.state(), CompatState::Ready(_)));
        assert!(!app.page_press);
    }

    #[test]
    fn dock_tabs_switch_on_click_and_audit_only_once() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.show_elements();
        let panel = app.tab.elements.as_mut().unwrap();
        panel.resize(800.0, 600.0);
        assert_eq!(panel.tab(), DockTab::Elements);
        assert_eq!(*panel.compat.state(), CompatState::Idle);
        // The second header tab starts after the 84px Elements tab.
        app.cursor = Some(
            app.tab
                .elements
                .as_ref()
                .unwrap()
                .tab_center(DockTab::Compatibility),
        );
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert!(
            app.tab.elements.is_some(),
            "tab clicks never close the dock"
        );
        assert_eq!(
            app.tab.elements.as_ref().unwrap().tab(),
            DockTab::Compatibility
        );
        let first = app.tab.audit_id;
        app.cursor = Some(
            app.tab
                .elements
                .as_ref()
                .unwrap()
                .tab_center(DockTab::Elements),
        );
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert_eq!(app.tab.elements.as_ref().unwrap().tab(), DockTab::Elements);
        app.select_dock_tab(DockTab::Compatibility);
        assert_eq!(app.tab.audit_id, first, "a finished audit is reused");
        app.key_pressed(&Key::Named(NamedKey::Escape));
        assert!(app.tab.elements.is_none());
    }

    #[test]
    fn stale_audit_results_are_dropped() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.show_compatibility();
        let id = app.tab.audit_id;
        let report = devtools::compat::AuditReport::default();
        app.close_elements();
        app.show_elements();
        app.audit_finished(id, report);
        assert_eq!(
            *app.tab.elements.as_ref().unwrap().compat.state(),
            CompatState::Idle
        );
    }

    #[test]
    fn compatibility_without_a_page_explains_itself() {
        let mut app = app();
        app.show_compatibility();
        assert_eq!(
            *app.tab.elements.as_ref().unwrap().compat.state(),
            CompatState::Unavailable("No loaded page to audit")
        );
    }

    #[test]
    fn inspector_close_button_and_escape_clear_panel_without_page_clicks() {
        let mut app = app();
        for escape in [false, true] {
            app.show_elements();
            app.tab.elements.as_mut().unwrap().resize(800.0, 600.0);
            app.frame_key = Some((800, 600, 1.0_f64.to_bits(), false));
            app.tab.scripts_evaluated = true;
            if escape {
                app.key_pressed(&Key::Named(NamedKey::Escape));
            } else {
                app.cursor = Some(app.tab.elements.as_ref().unwrap().close_center());
                app.left_mouse_input(ElementState::Pressed);
                assert!(app.tab.elements.is_some());
                app.left_mouse_input(ElementState::Released);
            }
            assert!(app.tab.elements.is_none());
            assert!(app.frame_key.is_none());
            assert!(!app.page_press);
            assert!(app.tab.scripts_evaluated);
        }
    }

    #[test]
    fn source_and_inspector_handle_unavailable_html_without_crashing() {
        let mut app = app();
        app.show_page_source();
        assert!(app.tab.page_source.is_none());
        app.show_elements();
        assert!(app.tab.elements.is_some());
        assert!(app.tab.loaded_page.is_none());
        app.key_pressed(&Key::Named(NamedKey::Escape));
        assert!(app.tab.elements.is_none());
    }

    #[test]
    fn devtools_shortcut_toggles_the_inspector_dock() {
        let mut app = app();
        app.modifiers = ModifiersState::CONTROL | ModifiersState::SHIFT;

        app.key_pressed(&Key::Character("h".into()));
        assert!(app.tab.elements.is_some());

        app.key_pressed(&Key::Character("h".into()));
        assert!(app.tab.elements.is_none());
    }

    #[test]
    fn view_page_source_shows_loaded_html_without_fetching_executing_or_changing_history() {
        let mut app = app();
        let page = browser::Page {
            url: String::new(),
            html: "<h1>Already loaded</h1>\n<script>not executed</script>".into(),
            stylesheets: Vec::new(),
            scripts: Vec::new(),
            resources: Default::default(),
        };
        app.page_loaded("byui://source-fixture", page.clone());
        let before = app.tab.browser_state.clone();
        // Inspect must work even with the Refresh/network client unavailable.
        app.refresh = None;
        app.tab.scripts_evaluated = true;
        app.cursor = Some((100.0, 100.0));
        app.open_context_menu(800, 600, 1.0);
        app.cursor = Some(app.context_menu.unwrap().item_center(3));
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert!(app.context_menu.is_none());
        assert_eq!(app.tab.page_source.as_ref().unwrap().html, page.html);
        assert!(app.tab.scripts_evaluated);
        assert_eq!(app.tab.browser_state, before);
        assert_eq!(app.tab.loaded_page, Some(page));
        app.frame_key = Some((800, 600, 1.0_f64.to_bits(), false));
        app.key_pressed(&Key::Named(NamedKey::Escape));
        assert!(app.tab.page_source.is_none());
        assert!(app.frame_key.is_none());
        assert!(app.tab.scripts_evaluated);
        assert_eq!(app.tab.browser_state, before);
    }

    #[test]
    fn source_close_button_requires_matching_press_and_release_and_preserves_state() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let before = app.tab.browser_state.clone();
        app.show_page_source();
        app.tab.page_source.as_mut().unwrap().resize(800.0, 600.0);
        app.tab.scripts_evaluated = true;
        app.frame_key = Some((800, 600, 1.0_f64.to_bits(), false));
        app.cursor = Some((730.0, toolbar::PAGE_TOP + 28.0));
        app.left_mouse_input(ElementState::Pressed);
        app.cursor = Some((400.0, 200.0));
        app.left_mouse_input(ElementState::Released);
        assert!(app.tab.page_source.is_some());
        app.cursor = Some((730.0, toolbar::PAGE_TOP + 28.0));
        app.left_mouse_input(ElementState::Pressed);
        assert!(app.tab.page_source.is_some());
        app.left_mouse_input(ElementState::Released);
        assert!(app.tab.page_source.is_none());
        assert!(app.frame_key.is_none());
        assert!(app.tab.scripts_evaluated);
        assert_eq!(app.tab.browser_state, before);
    }

    #[test]
    fn source_viewer_handles_missing_document_and_toolbar_dismissal() {
        let mut app = app();
        app.show_page_source();
        assert!(app.tab.page_source.is_none());
        app.ensure_welcome_loaded();
        app.show_page_source();
        app.tab.scripts_evaluated = true;
        app.cursor = Some((162.0, crate::tab_strip::HEIGHT + 26.0));
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert!(app.tab.page_source.is_none());
        assert!(app.tab.scripts_evaluated);
    }

    #[test]
    fn disabled_back_forward_do_nothing_even_after_multiple_recorded_visits() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.tab.browser_state.record_visit("https://a.example/");
        app.tab.browser_state.record_visit("https://b.example/");
        let before = app.tab.browser_state.clone();
        let page = app.tab.loaded_page.clone();
        app.tab.scripts_evaluated = true;
        app.cursor = Some((100.0, 100.0));
        app.open_context_menu(800, 600, 1.0);
        for row in [0, 1] {
            app.cursor = Some(app.context_menu.unwrap().item_center(row));
            app.left_mouse_input(ElementState::Pressed);
            app.left_mouse_input(ElementState::Released);
            assert!(app.context_menu.is_some());
            assert_eq!(app.tab.browser_state, before);
            assert_eq!(app.tab.loaded_page, page);
            assert!(app.tab.scripts_evaluated);
            assert!(app.tab.page_source.is_none());
        }
        app.key_pressed(&Key::Named(NamedKey::Escape));
        assert!(app.context_menu.is_none());
        assert_eq!(app.tab.browser_state, before);
    }

    #[test]
    fn context_menu_opens_only_over_page_content_at_each_scale() {
        let mut app = app();
        for scale in [1.0, 2.0] {
            for (point, opens) in [
                ((100.0, 100.0), true),
                ((20.0, 20.0), false),
                ((1.0, 100.0), false),
            ] {
                app.cursor = Some(point);
                app.open_context_menu((800.0 * scale) as u32, (600.0 * scale) as u32, scale);
                assert_eq!(app.context_menu.is_some(), opens);
                assert!(app.tab.browser_state.visited_urls().is_empty());
            }
        }
    }

    #[test]
    fn context_reload_uses_existing_action_and_preserves_history() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let before = app.tab.browser_state.clone();
        let document = app.tab.loaded_page.clone();
        app.cursor = Some((100.0, 100.0));
        app.open_context_menu(800, 600, 1.0);
        app.cursor = Some(app.context_menu.unwrap().item_center(2));
        app.tab.scripts_evaluated = true;
        app.left_mouse_input(ElementState::Pressed);
        assert!(app.context_menu.is_some());
        assert!(app.tab.scripts_evaluated);
        app.left_mouse_input(ElementState::Released);
        assert!(app.context_menu.is_none());
        assert!(!app.tab.scripts_evaluated);
        assert!(app.tab.page.is_none());
        assert_eq!(app.tab.loaded_page, document);
        assert_eq!(app.tab.browser_state, before);
    }

    #[test]
    fn outside_click_and_escape_clear_popup_without_reloading_or_recording_visits() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let before = app.tab.browser_state.clone();
        for escape in [false, true] {
            app.cursor = Some((100.0, 100.0));
            app.open_context_menu(800, 600, 1.0);
            // Simulate a frame presented with the menu on it.
            app.frame_key = Some((800, 600, 1.0_f64.to_bits(), false));
            app.tab.scripts_evaluated = true;
            if escape {
                app.key_pressed(&Key::Named(NamedKey::Escape));
            } else {
                app.cursor = Some((50.0, 26.0));
                app.left_mouse_input(ElementState::Pressed);
                app.left_mouse_input(ElementState::Released);
            }
            assert!(app.context_menu.is_none());
            assert!(
                app.frame_key.is_none(),
                "dismissal must restore the whole frame"
            );
            assert!(app.tab.scripts_evaluated, "dismissal must not run Reload");
            assert_eq!(app.tab.browser_state, before);
        }
    }

    #[test]
    fn releasing_outside_a_pressed_menu_item_cancels_reload() {
        let mut app = app();
        app.cursor = Some((100.0, 100.0));
        app.open_context_menu(800, 600, 1.0);
        app.cursor = Some(app.context_menu.unwrap().item_center(2));
        app.left_mouse_input(ElementState::Pressed);
        app.cursor = Some((300.0, 300.0));
        app.tab.scripts_evaluated = true;
        app.left_mouse_input(ElementState::Released);
        assert!(app.context_menu.is_none());
        assert!(app.tab.scripts_evaluated);
    }

    #[test]
    fn welcome_is_recorded_only_after_loading() {
        let mut app = app();
        assert!(app.tab.loaded_page.is_none());
        assert!(app.tab.browser_state.visited_urls().is_empty());

        app.ensure_welcome_loaded();

        assert!(app.tab.loaded_page.is_some());
        assert_eq!(app.tab.browser_state.current_url(), Some("byui://welcome"));
        assert_eq!(app.tab.browser_state.visited_urls(), &["byui://welcome"]);
    }

    #[test]
    fn mcp_waiters_are_answered_once_the_tab_is_idle() {
        use crate::mcp_bridge::McpRequest;
        let mut app = app();
        app.ensure_welcome_loaded();
        let (sender, receiver) = std::sync::mpsc::channel();
        app.handle_user_event(UserEvent::Mcp(McpRequest::WhenIdle(sender)));

        // No frame has been presented, so the page's scripts have not started.
        app.answer_mcp_waiters();
        assert!(receiver.try_recv().is_err());
        app.tab.scripts_evaluated = true;
        app.tab.chrome.loading = true;
        app.answer_mcp_waiters();
        assert!(receiver.try_recv().is_err(), "a load is still in flight");

        app.tab.chrome.loading = false;
        app.answer_mcp_waiters();
        let active = receiver.try_recv().expect("an idle tab answers");
        assert_eq!(active.tab, app.tab.id);
        assert_eq!(active.document_id, app.tab.document_id);
        assert_eq!(active.url, app.tab.loaded_page.as_ref().unwrap().url);
        assert!(!active.failed);
        assert!(app.mcp_waiters.is_empty());
    }

    #[test]
    fn mcp_requests_act_like_the_toolbar() {
        use crate::mcp_bridge::McpRequest;
        let mut app = app();
        app.ensure_welcome_loaded();

        let (sender, receiver) = std::sync::mpsc::channel();
        app.handle_user_event(UserEvent::Mcp(McpRequest::Back(sender)));
        assert!(!receiver.recv().unwrap(), "no earlier page");
        let (sender, receiver) = std::sync::mpsc::channel();
        app.handle_user_event(UserEvent::Mcp(McpRequest::Forward(sender)));
        assert!(!receiver.recv().unwrap(), "no later page");

        app.tab.address = "typed text".into();
        app.handle_user_event(UserEvent::Mcp(McpRequest::Navigate(
            "byui://welcome".into(),
        )));
        assert_eq!(app.tab.address, "byui://welcome");
        assert_eq!(app.tab.browser_state.current_url(), Some("byui://welcome"));

        assert!(!app.exit_requested);
        app.handle_user_event(UserEvent::Mcp(McpRequest::Closed));
        assert!(
            app.exit_requested,
            "the client that started the browser left"
        );
    }

    #[test]
    fn repaint_resize_and_reload_do_not_record_visits() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let original = app.tab.loaded_page.clone();

        // Exercise the same load guard and renderer used by paint, including
        // an empty content area, changed dimensions, and a changed scale.
        // A silent sink stays off the native dialog if the page script calls
        // `alert`.
        for (width, height, scale) in [(0, 0, 1.0), (160, 120, 1.0), (320, 240, 2.0)] {
            app.ensure_welcome_loaded();
            let layout = crate::content::PageLayout::for_device(
                app.tab.loaded_page.as_ref().unwrap(),
                width,
                height,
                scale,
            );
            let rendered =
                crate::content::render_page(&layout, width, height, scale, app.tab.scroll_y);
            assert_eq!(rendered.is_some(), width > 0 && height > 0);
            app.tab.page = rendered.map(|page| ((width, height), page));
            app.tab.scripts_evaluated = true;
            app.activate(Control::Reload);
            assert!(!app.tab.scripts_evaluated);
            assert!(app.tab.page.is_none());
            app.ensure_welcome_loaded();
        }

        assert_eq!(app.tab.loaded_page, original);
        assert_eq!(app.tab.browser_state.current_url(), Some("byui://welcome"));
        assert_eq!(app.tab.browser_state.visited_urls(), &["byui://welcome"]);
    }

    #[test]
    fn hover_restyle_keeps_the_layout_so_scrolling_still_works() {
        let mut app = app();
        let page = browser::Page {
            url: String::from("byui://long"),
            html: "<body><div></div></body>".into(),
            stylesheets: vec!["body { margin: 0 } div { height: 1000px }".into()],
            scripts: Vec::new(),
            resources: Default::default(),
        };
        app.page_loaded("byui://long", page.clone());
        app.tab.page_layout = Some(crate::content::PageLayout::new(&page, 160, 200));
        app.key_pressed(&Key::Named(NamedKey::ArrowDown));
        assert_eq!(app.tab.scroll_y, ARROW_SCROLL);

        // A pointer moving onto another element restyles for `:hover`. Until
        // the next paint redoes layout, scrolling must keep its position and
        // still respond instead of seeing an empty document.
        app.tab.selector_state.hovered = Some(html::NodeID::new(1));
        app.invalidate_page_style();
        assert!(app.tab.page_layout_stale);
        assert!(app.tab.page_layout.is_some());
        app.key_pressed(&Key::Named(NamedKey::ArrowDown));
        assert_eq!(app.tab.scroll_y, 2.0 * ARROW_SCROLL);
    }

    #[test]
    fn scrolling_defers_hover_restyles_until_it_settles() {
        let mut app = app();
        let page = browser::Page {
            url: String::from("byui://long"),
            html: "<body><div></div></body>".into(),
            stylesheets: vec!["body { margin: 0 } div { height: 1000px }".into()],
            scripts: Vec::new(),
            resources: Default::default(),
        };
        app.page_loaded("byui://long", page.clone());
        app.tab.page_layout = Some(crate::content::PageLayout::new(&page, 160, 200));
        let hovered = Some(html::NodeID::new(1));
        app.tab.selector_state.hovered = hovered;

        let before = Instant::now();
        app.key_pressed(&Key::Named(NamedKey::ArrowDown));
        let due = app.hover_update_after.expect("scrolling defers hover");
        assert!(due >= before + SCROLL_HOVER_DELAY);
        assert_eq!(app.wakeup_deadline(before, None), Some(due));

        // Mid-scroll, hover is left alone so frames stay cheap.
        app.settle_scroll_hover(due - Duration::from_millis(1));
        assert_eq!(app.tab.selector_state.hovered, hovered);
        assert!(!app.tab.page_layout_stale);

        // Once settled, hover follows the pointer again; here it is off the
        // page, so the old hover ends and the page is restyled.
        app.settle_scroll_hover(due);
        assert_eq!(app.hover_update_after, None);
        assert_eq!(app.tab.selector_state.hovered, None);
        assert!(app.tab.page_layout_stale);
    }

    #[test]
    fn keys_scroll_the_page_within_the_document_and_navigation_resets_it() {
        let mut app = app();
        let page = browser::Page {
            url: String::from("byui://long"),
            html: "<body><div></div></body>".into(),
            stylesheets: vec!["body { margin: 0 } div { height: 1000px }".into()],
            scripts: Vec::new(),
            resources: Default::default(),
        };
        app.page_loaded("byui://long", page.clone());
        app.tab.page_layout = Some(crate::content::PageLayout::new(&page, 160, 200));
        let max_scroll = 1000.0 - 200.0;

        app.key_pressed(&Key::Named(NamedKey::ArrowUp));
        assert_eq!(app.tab.scroll_y, 0.0, "the top is a hard stop");
        app.key_pressed(&Key::Named(NamedKey::ArrowDown));
        assert_eq!(app.tab.scroll_y, ARROW_SCROLL);
        app.key_pressed(&Key::Named(NamedKey::PageDown));
        assert_eq!(app.tab.scroll_y, ARROW_SCROLL + 200.0 - PAGE_SCROLL_OVERLAP);
        app.key_pressed(&Key::Named(NamedKey::End));
        assert_eq!(app.tab.scroll_y, max_scroll);
        app.key_pressed(&Key::Named(NamedKey::Space));
        assert_eq!(app.tab.scroll_y, max_scroll, "the bottom is a hard stop");
        app.key_pressed(&Key::Named(NamedKey::Home));
        assert_eq!(app.tab.scroll_y, 0.0);

        // Typing in the address field must not scroll the page.
        app.key_pressed(&Key::Named(NamedKey::End));
        app.begin_address_edit();
        app.key_pressed(&Key::Named(NamedKey::Home));
        assert_eq!(app.tab.scroll_y, max_scroll);
        app.cancel_address_edit();

        app.page_loaded("byui://long", page);
        assert_eq!(app.tab.scroll_y, 0.0);
        assert!(app.tab.page_layout.is_none());
    }

    #[test]
    fn successful_page_completions_record_repeated_visits() {
        let mut app = app();
        app.ensure_welcome_loaded();
        // A distinct successful visit to the same page is retained; unlike
        // Reload it explicitly passes through the page-completion boundary.
        app.page_loaded("byui://welcome", browser::welcome_page());
        assert_eq!(app.tab.browser_state.current_url(), Some("byui://welcome"));
        assert_eq!(
            app.tab.browser_state.visited_urls(),
            &["byui://welcome", "byui://welcome"]
        );
    }

    #[test]
    fn address_edit_can_be_cancelled_without_changing_the_page() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.begin_address_edit();
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((0, 14))
        );
        app.tab.address.push_str("-draft");

        app.cancel_address_edit();

        assert_eq!(app.tab.address, "byui://welcome");
        assert_eq!(app.tab.chrome.address_selection(&app.tab.address), None);
        assert!(!app.tab.chrome.address_focused);
        assert_eq!(app.tab.browser_state.visited_urls(), &["byui://welcome"]);
    }

    #[test]
    fn pasted_text_replaces_a_selected_address_on_one_line() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.begin_address_edit();

        app.insert_address_text("example.com/\r\npath\t");
        assert_eq!(app.tab.address, "example.com/path");
        assert_eq!(app.tab.chrome.address_selection(&app.tab.address), None);

        app.insert_address_text("?q=1");
        assert_eq!(app.tab.address, "example.com/path?q=1");
    }

    #[test]
    fn address_word_arrows_collapse_selection_then_move_between_url_components() {
        let mut app = app();
        app.begin_address_edit();
        app.insert_address_text("https://example.com/path");
        let word_modifier = if cfg!(target_os = "macos") {
            ModifiersState::ALT
        } else {
            ModifiersState::CONTROL
        };
        app.select_all_address();
        app.modifiers = word_modifier;
        app.key_down(Key::Named(NamedKey::ArrowLeft));
        assert_eq!(app.tab.chrome.address_caret, 0);
        assert_eq!(app.tab.chrome.address_selection(&app.tab.address), None);

        app.key_down(Key::Named(NamedKey::ArrowRight));
        assert_eq!(&app.tab.address[..app.address_caret()], "https");
        app.key_down(Key::Named(NamedKey::ArrowRight));
        assert_eq!(&app.tab.address[..app.address_caret()], "https://example");
        app.key_down(Key::Named(NamedKey::ArrowLeft));
        assert_eq!(app.address_caret(), 8);

        app.modifiers |= ModifiersState::SHIFT;
        app.key_down(Key::Named(NamedKey::ArrowRight));
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((8, 15))
        );
        app.modifiers = word_modifier;
        app.key_down(Key::Named(NamedKey::ArrowRight));
        assert_eq!(app.address_caret(), 15);
        assert_eq!(app.tab.chrome.address_selection(&app.tab.address), None);
    }

    #[test]
    fn address_word_shortcuts_and_shift_selection() {
        let mut app = app();
        app.begin_address_edit();
        app.insert_address_text("https://example.com/été");
        app.modifiers = if cfg!(target_os = "macos") {
            ModifiersState::ALT
        } else {
            ModifiersState::CONTROL
        };
        app.key_down(Key::Named(NamedKey::Backspace));
        assert_eq!(app.tab.address, "https://example.com/");
        app.modifiers = ModifiersState::SHIFT;
        app.key_down(Key::Named(NamedKey::Home));
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((0, app.tab.address.len()))
        );
        app.insert_address_text("replacement");
        assert_eq!(app.tab.address, "replacement");
    }

    #[test]
    fn address_suggestions_select_history_and_dismiss_without_losing_input() {
        let mut app = app();
        app.tab.browser_state.record_visit("byui://welcome");
        app.tab.browser_state.record_visit("byui://welcome");
        app.begin_address_edit();
        app.insert_address_text("welcome");
        assert_eq!(app.tab.suggestions.len(), 2);
        app.key_down(Key::Named(NamedKey::ArrowDown));
        assert_eq!(app.tab.suggestion_selected, Some(0));
        app.key_down(Key::Named(NamedKey::Escape));
        assert!(app.tab.suggestions.is_empty());
        assert_eq!(app.tab.address, "welcome");
        app.refresh_address_suggestions();
        app.key_down(Key::Named(NamedKey::ArrowDown));
        app.key_down(Key::Named(NamedKey::Enter));
        assert_eq!(app.tab.address, "byui://welcome");
        assert!(!app.tab.chrome.address_focused);
    }

    #[test]
    fn address_completion_switches_to_existing_tab() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let original = app.tab.id;
        app.new_tab();
        app.insert_address_text("welcome");
        assert_eq!(app.tab.suggestions[0].2, Some(original));
        app.key_down(Key::Named(NamedKey::ArrowDown));
        app.key_down(Key::Named(NamedKey::Enter));
        assert_eq!(app.tab.id, original);
        assert!(app.tab.suggestions.is_empty());
    }

    #[test]
    fn url_word_boundaries_preserve_unicode_and_skip_symbols() {
        let text = "https://été.test/path";
        assert_eq!(&text[word_boundary(text, text.len(), false)..], "path");
        assert_eq!(&text[..word_boundary(text, 5, true)], "https://été");
        assert_eq!(word_boundary(text, 0, false), 0);
        assert_eq!(word_boundary(text, text.len(), true), text.len());
    }

    #[test]
    fn arrow_keys_collapse_the_selection_and_move_the_caret() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.begin_address_edit();

        app.move_address_caret(CaretMove::Left);
        assert_eq!(app.tab.chrome.address_selection(&app.tab.address), None);
        assert_eq!(app.tab.chrome.address_caret, 0);

        app.move_address_caret(CaretMove::Right);
        app.move_address_caret(CaretMove::Right);
        app.insert_address_text("X");
        assert_eq!(app.tab.address, "byXui://welcome");
        assert_eq!(app.tab.chrome.address_caret, 3);

        app.delete_address_text(false);
        app.delete_address_text(true);
        assert_eq!(app.tab.address, "byi://welcome");
        assert_eq!(app.tab.chrome.address_caret, 2);

        app.move_address_caret(CaretMove::End);
        app.move_address_caret(CaretMove::Right);
        assert_eq!(app.tab.chrome.address_caret, app.tab.address.len());
    }

    #[test]
    fn dragging_in_the_address_selects_part_of_it() {
        let mut app = app();
        app.ensure_welcome_loaded();

        // Press and drag across "ui://" in an unfocused field.
        app.press_address_at(2);
        assert!(app.tab.chrome.address_focused);
        app.drag_address_to(7);
        app.release_address();
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((2, 7))
        );

        // Typing replaces only the selection.
        app.insert_address_text("-");
        assert_eq!(app.tab.address, "by-welcome");
        assert_eq!(app.tab.chrome.address_caret, 3);

        // Dragging backwards selects the same way.
        app.press_address_at(10);
        app.drag_address_to(3);
        app.release_address();
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((3, 10))
        );
        app.delete_address_text(false);
        assert_eq!(app.tab.address, "by-");
    }

    #[test]
    fn clicking_the_address_selects_all_then_places_the_caret() {
        let mut app = app();
        app.ensure_welcome_loaded();

        // The first click into an unfocused field selects everything.
        app.press_address_at(4);
        app.release_address();
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((0, 14))
        );

        // A second click in the focused field places the caret.
        app.press_address_at(4);
        app.release_address();
        assert_eq!(app.tab.chrome.address_selection(&app.tab.address), None);
        assert_eq!(app.tab.chrome.address_caret, 4);
    }

    #[test]
    fn double_clicking_the_focused_address_selects_all_of_it() {
        let mut app = app();
        app.ensure_welcome_loaded();

        // Focus the field and place the caret with ordinary clicks.
        app.press_address_at(4);
        app.release_address();
        app.press_address_at(4);
        app.release_address();
        assert_eq!(app.tab.chrome.address_selection(&app.tab.address), None);

        // The second click of a double-click selects the whole address,
        // and a small pointer wobble before release does not shrink it.
        app.press_address(4, true);
        app.drag_address_to(6);
        app.release_address();
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((0, app.tab.address.len()))
        );
    }

    #[test]
    fn arrow_keys_collapse_a_partial_selection_to_its_edge() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.press_address_at(9);
        app.drag_address_to(2);
        app.release_address();

        app.move_address_caret(CaretMove::Right);
        assert_eq!(app.tab.chrome.address_caret, 9);
        assert_eq!(app.tab.chrome.address_selection(&app.tab.address), None);
    }

    #[test]
    fn caret_steps_over_multi_byte_characters() {
        let mut app = app();
        app.tab.address = "aé".to_owned();
        app.begin_address_edit();
        app.move_address_caret(CaretMove::Right);
        app.move_address_caret(CaretMove::Left);
        assert_eq!(app.tab.chrome.address_caret, 1);
        app.move_address_caret(CaretMove::Right);
        app.delete_address_text(false);
        assert_eq!(app.tab.address, "a");
    }

    #[test]
    fn supported_address_submission_uses_the_existing_loader_boundary() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.begin_address_edit();
        app.tab.address = "byui://welcome".to_owned();

        app.submit_address();

        assert_eq!(app.tab.address, "byui://welcome");
        assert!(!app.tab.chrome.address_focused);
        assert_eq!(
            app.tab.browser_state.visited_urls(),
            &["byui://welcome", "byui://welcome"]
        );
    }

    fn navigation(
        address: &str,
        result: Result<browser::Page, browser::LoadError>,
    ) -> browser::Navigation {
        browser::Navigation {
            address: address.to_owned(),
            result,
            timeline: Vec::new(),
            network_events: Vec::new(),
        }
    }

    #[test]
    fn other_addresses_load_in_the_background_and_keep_the_current_page() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let original_page = app.tab.loaded_page.clone();
        let before = app.tab.navigation_id;
        app.begin_address_edit();
        app.tab.address = " example.com ".to_owned();

        app.submit_address();

        // No loader thread result has arrived, so nothing is replaced yet.
        assert_eq!(app.tab.navigation_id, before + 1);
        assert_eq!(app.tab.address, "example.com");
        assert!(!app.tab.chrome.address_focused);
        assert_eq!(app.tab.loaded_page, original_page);
        assert_eq!(app.tab.browser_state.visited_urls(), &["byui://welcome"]);
    }

    #[test]
    fn finished_navigation_replaces_the_page_and_records_a_visit() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.tab.address = "example.com".to_owned();
        app.submit_address();
        let page = browser::Page {
            url: String::new(),
            html: "<p>Loaded</p>".into(),
            stylesheets: Vec::new(),
            scripts: Vec::new(),
            resources: Default::default(),
        };

        app.navigation_finished(
            app.tab.navigation_id,
            navigation("https://example.com/", Ok(page.clone())),
            NavigationBehavior::Auto,
        );

        assert_eq!(app.tab.loaded_page, Some(page));
        assert_eq!(app.tab.address, "https://example.com/");
        assert_eq!(
            app.tab.browser_state.visited_urls(),
            &["byui://welcome", "https://example.com/"]
        );
    }

    fn show_test_error(app: &mut App, address: &str) {
        app.navigation_finished(
            app.tab.navigation_id,
            navigation(
                address,
                Err(browser::LoadError::Status {
                    status: 503,
                    status_text: "Unavailable".into(),
                }),
            ),
            NavigationBehavior::Auto,
        );
    }

    #[test]
    fn retry_uses_saved_target_and_ignores_overlap_then_accepts_success() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let target = "https://failed.test/original";
        show_test_error(&mut app, target);
        app.tab.address = "https://editing.test/".into();
        let document = html::parse_raw_html(app.tab.loaded_page.as_ref().unwrap().html.clone());
        let button = document.get_element_by_id("browser-error-retry").unwrap();
        assert!(app.is_error_retry(Some(button)));
        assert!(!app.is_error_retry(None));
        let before = app.tab.navigation_id;
        app.retry_error();
        assert_eq!(app.tab.navigation_id, before + 1);
        assert_eq!(app.tab.failed_address.as_deref(), Some(target));
        // Model an outstanding loader task; a second click cannot start another.
        app.tab.navigation_loading = Some((app.tab.navigation_id, app.tab.loading_id));
        app.retry_error();
        assert_eq!(app.tab.navigation_id, before + 1);
        show_test_error(&mut app, target);
        assert!(app.tab.navigation_loading.is_none());
        assert!(app.tab.error_document);
        assert_eq!(app.tab.browser_state.visited_urls(), &["byui://welcome"]);
        app.retry_error();
        app.navigation_finished(
            app.tab.navigation_id,
            navigation(
                target,
                Ok(browser::Page {
                    url: target.into(),
                    html: "<body>Recovered</body>".into(),
                    stylesheets: vec![],
                    scripts: vec![],
                    resources: Default::default(),
                }),
            ),
            NavigationBehavior::Auto,
        );
        assert!(!app.tab.error_document);
        assert!(app.tab.failed_address.is_none());
        assert_eq!(app.tab.browser_state.current_url(), Some(target));
        assert!(!app.is_error_retry(Some(button)));
    }

    #[test]
    fn back_from_error_restores_current_successful_entry_then_forward_still_works() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.page_loaded("https://working.test/", browser::welcome_page());
        let history = app.tab.browser_state.clone();
        show_test_error(&mut app, "https://failed.test/");
        app.sync_navigation_controls();
        assert!(app.tab.chrome.can_go_back);
        assert!(app.history_target(Control::Back).is_some());
        assert_eq!(app.tab.browser_state, history);
        app.navigation_finished(
            app.tab.navigation_id,
            navigation("https://working.test/", Ok(browser::welcome_page())),
            NavigationBehavior::History,
        );
        assert!(!app.tab.error_document);
        assert_eq!(app.tab.browser_state, history);
        assert!(app.history_target(Control::Back).is_some());
        assert_eq!(app.tab.browser_state.current_url(), Some("byui://welcome"));
        app.navigation_finished(
            app.tab.navigation_id,
            navigation("byui://welcome", Ok(browser::welcome_page())),
            NavigationBehavior::History,
        );
        assert!(app.history_target(Control::Forward).is_some());
        assert_eq!(
            app.tab.browser_state.current_url(),
            Some("https://working.test/")
        );
    }

    #[test]
    fn retry_state_and_late_results_remain_scoped_to_the_owning_tab() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        show_test_error(&mut app, "https://first-failed.test/");
        let old_request = app.tab.navigation_id;
        app.retry_error();
        let current_request = app.tab.navigation_id;
        app.navigation_finished(
            old_request,
            navigation("https://stale.test/", Ok(browser::welcome_page())),
            NavigationBehavior::Auto,
        );
        assert!(app.tab.error_document);
        assert_eq!(
            app.tab.failed_address.as_deref(),
            Some("https://first-failed.test/")
        );
        app.new_tab();
        let second = app.tab.id;
        let page = app.tab.loaded_page.clone();
        app.with_tab(first, |app| {
            app.navigation_finished(
                current_request,
                navigation("https://first-failed.test/", Ok(browser::welcome_page())),
                NavigationBehavior::Auto,
            );
        });
        assert_eq!(app.tab.id, second);
        assert_eq!(app.tab.loaded_page, page);
        assert!(app.tab.failed_address.is_none());
        app.switch_tab(first);
        assert!(!app.tab.error_document);
        assert_eq!(
            app.tab.browser_state.current_url(),
            Some("https://first-failed.test/")
        );
    }

    #[test]
    fn retry_hit_test_tracks_error_button_geometry_in_both_themes_and_sizes() {
        let mut app = app();
        app.ensure_welcome_loaded();
        show_test_error(&mut app, "https://failed.test/");
        for dark in [false, true] {
            for width in [320, 800] {
                let mut page = app.tab.loaded_page.clone().unwrap();
                page.stylesheets = vec![browser::error_page_stylesheet(dark)];
                let layout = crate::content::PageLayout::new(&page, width, 600);
                let hits: Vec<_> = (0..500)
                    .step_by(4)
                    .flat_map(|y| (0..width).step_by(4).map(move |x| (x, y)))
                    .filter_map(|(x, y)| layout.hit_test(x as f32, y as f32, 0.0))
                    .filter(|node| app.is_error_retry(Some(*node)))
                    .collect();
                assert!(!hits.is_empty());
                assert!(!app.is_error_retry(layout.hit_test(0.0, 0.0, 0.0)));
            }
        }
    }

    #[test]
    fn error_warning_vector_paints_blue_in_both_appearances() {
        let mut page = browser::error_page(
            "https://example.test/",
            &browser::LoadError::Status {
                status: 503,
                status_text: "Unavailable".into(),
            },
        );
        assert!(page.html.contains("aria-label=\"Warning\""));
        assert!(!page.html.contains("<div class=\"error-icon\">"));
        for dark in [false, true] {
            page.stylesheets = vec![browser::error_page_stylesheet(dark)];
            let layout = crate::content::PageLayout::new(&page, 800, 600);
            let image =
                crate::content::render_page_with_find(&layout, 800, 600, 1.0, 0.0, None, dark);
            let image = image.unwrap();
            // The warning sits above the heading. Count actual blue pixels
            // there so a missing SVG or a text-only substitute fails.
            let blue = (48..96)
                .flat_map(|y| (24..300).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    let pixel = image.pixel(x, y).unwrap();
                    pixel.blue() > 150 && i16::from(pixel.blue()) > i16::from(pixel.red()) + 40
                })
                .count();
            assert!(blue > 100);
        }
    }

    #[test]
    fn error_text_keeps_url_characters_together_in_layout() {
        let url = "https://example.test/missing";
        let error = browser::LoadError::Status {
            status: 503,
            status_text: "Unavailable".into(),
        };
        let page = browser::error_page(url, &error);
        let layout = crate::content::PageLayout::new(&page, 800, 600);
        let text = layout
            .find_text()
            .into_iter()
            .map(|run| run.text)
            .collect::<String>();
        assert!(text.contains(url));
        assert!(text.contains("503 Unavailable"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn error_document_can_use_the_platform_ui_font_without_a_network_request() {
        let mut app = app();
        app.platform.ui_font_files = || {
            vec![
                PathBuf::from("/System/Library/Fonts/SFNS.ttf"),
                PathBuf::from("/System/Library/Fonts/Helvetica.ttc"),
            ]
        };
        let mut page = browser::error_page(
            "https://example.test",
            &browser::LoadError::Status {
                status: 404,
                status_text: "Not Found".into(),
            },
        );
        app.attach_error_font(&mut page);
        assert_eq!(page.resources.fonts.len(), 1);
        assert_eq!(page.resources.fonts[0].family, "Browser Error UI");
        assert!(page.resources.fonts[0].url.is_empty());
        assert!(page.url.is_empty());
    }

    #[test]
    fn error_document_follows_appearance_without_changing_history_or_address() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let history = app.tab.browser_state.clone();
        let address = app.tab.address.clone();
        app.navigation_finished(
            app.tab.navigation_id,
            navigation(
                "https://example.test/",
                Err(browser::LoadError::Status {
                    status: 503,
                    status_text: "Unavailable".into(),
                }),
            ),
            NavigationBehavior::Auto,
        );
        let html = app.tab.loaded_page.as_ref().unwrap().html.clone();
        app.set_appearance(Appearance::Dark);
        let page = app.tab.loaded_page.as_ref().unwrap();
        assert_eq!(page.stylesheets, [browser::error_page_stylesheet(true)]);
        assert_eq!(page.html, html);
        assert!(page.url.is_empty());
        assert_eq!(app.tab.browser_state, history);
        assert_eq!(app.tab.address, address);
        app.set_appearance(Appearance::Light);
        assert_eq!(
            app.tab.loaded_page.as_ref().unwrap().stylesheets,
            [browser::error_page_stylesheet(false)]
        );
    }

    #[test]
    fn failed_navigation_shows_an_error_page_and_keeps_the_typed_address() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.tab.address = "example.com/gone".to_owned();
        app.submit_address();
        let error = browser::LoadError::Status {
            status: 404,
            status_text: "Not Found".into(),
        };

        app.navigation_finished(
            app.tab.navigation_id,
            navigation("https://example.com/gone", Err(error)),
            NavigationBehavior::Auto,
        );

        let page = app.tab.loaded_page.as_ref().unwrap();
        assert!(page.html.contains("https://example.com/gone"));
        assert!(page.html.contains("404"));
        assert_eq!(app.tab.address, "example.com/gone");
        assert_eq!(app.tab.browser_state.visited_urls(), &["byui://welcome"]);
    }

    #[test]
    fn stale_navigation_results_are_ignored() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let original_page = app.tab.loaded_page.clone();
        app.tab.address = "example.com".to_owned();
        app.submit_address();
        let stale = app.tab.navigation_id;
        app.tab.address = "example.org".to_owned();
        app.submit_address();
        let page = browser::Page {
            url: String::new(),
            html: "<p>Old</p>".into(),
            stylesheets: Vec::new(),
            scripts: Vec::new(),
            resources: Default::default(),
        };

        app.navigation_finished(
            stale,
            navigation("https://example.com/", Ok(page)),
            NavigationBehavior::Auto,
        );

        assert_eq!(app.tab.loaded_page, original_page);
        assert_eq!(app.tab.browser_state.visited_urls(), &["byui://welcome"]);
    }
}

#[cfg(test)]
mod tab_tests {
    use super::*;
    fn app() -> App {
        app_with_appearance_path(None)
    }

    fn app_with_appearance_path(path: Option<PathBuf>) -> App {
        App::with_runtime(
            Platform {
                configure_window: |attributes| attributes,
                window_created: |_| {},
                window_changed: |_| false,
                ui_font_files: Vec::new,
                page_font_files: Vec::new,
                page_font_faces: Vec::new,
                window_controls_inset: 0.0,
            },
            browser::BrowserRuntime::in_memory(),
            path,
        )
    }

    fn fixture_page(url: &str, text: &str) -> browser::Page {
        browser::Page {
            url: url.into(),
            html: format!("<body><p>{text}</p></body>"),
            stylesheets: vec![],
            scripts: vec![],
            resources: Default::default(),
        }
    }

    fn tab_body(app: &App, id: TabId) -> (f64, f64) {
        let strip = app.strip();
        let (_, rect) = strip
            .regions
            .iter()
            .find(|(action, _)| *action == TabAction::Select(id))
            .unwrap();
        (f64::from(rect.x() + 10.0), f64::from(rect.y() + 12.0))
    }

    fn drag_tab_to(app: &mut App, id: TabId, destination: (f64, f64)) {
        app.reduced_tab_motion = true;
        app.tab_motion = None;
        app.cursor = Some(tab_body(app, id));
        app.left_mouse_input(ElementState::Pressed);
        app.cursor_moved(destination.0, destination.1);
        assert!(app.tab_drag.as_ref().unwrap().moving);
        app.left_mouse_input(ElementState::Released);
    }

    #[test]
    fn close_press_feedback_never_starts_drag_and_only_closes_its_own_tab() {
        let mut app = app();
        let first = app.tab.id;
        app.new_tab();
        let second = app.tab.id;
        let strip = app.strip();
        let target = strip
            .regions
            .iter()
            .find(|(a, _)| *a == TabAction::Close(first))
            .unwrap()
            .1;
        let cursor = (f64::from(target.x() + 10.0), f64::from(target.y() + 10.0));
        app.cursor = Some(cursor);
        app.left_mouse_input(ElementState::Pressed);
        assert!(app.tab_drag.is_none());
        assert_eq!(app.strip().pressed, Some(TabAction::Close(first)));
        assert_eq!(app.strip().hovered, Some(TabAction::Close(first)));
        app.cursor = Some((cursor.0, 100.0));
        assert!(app.strip().hovered.is_none());
        app.left_mouse_input(ElementState::Released);
        assert_eq!(app.tabs.tab_count(), 2);

        app.cursor = Some(cursor);
        app.left_mouse_input(ElementState::Pressed);
        app.cancel_tab_drag();
        assert!(app.tab_pressed.is_none());
        app.left_mouse_input(ElementState::Released);
        assert_eq!(app.tabs.tab_count(), 2);

        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert_eq!(app.tabs.tab_count(), 1);
        assert_eq!(app.tabs.active(), Some(second));
        assert_eq!(app.tab.id, second);
    }

    #[test]
    fn animated_drag_commits_only_on_drop_and_stops_scheduling_after_settling() {
        let mut app = app();
        let first = app.tab.id;
        app.new_tab();
        let second = app.tab.id;
        let order = app.tabs.clone();
        app.cursor = Some(tab_body(&app, first));
        app.left_mouse_input(ElementState::Pressed);
        let end = tab_body(&app, second);
        app.cursor_moved(end.0 + 35.0, end.1);
        assert_eq!(app.tabs, order);
        assert!(app.tab_motion.is_some());
        let now = Instant::now();
        assert!(app.pump_tab_motion_at(now).is_some());
        app.left_mouse_input(ElementState::Released);
        assert_eq!(
            app.tabs.tabs().iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [second, first]
        );
        assert_eq!(app.tabs.active(), Some(second));
        assert!(app.tab_motion.is_some());
        assert_eq!(
            app.pump_tab_motion_at(now + Duration::from_millis(250)),
            None
        );
        assert!(app.tab_motion.is_none());
        assert_eq!(
            app.pump_tab_motion_at(now + Duration::from_millis(500)),
            None
        );

        let order = app.tabs.clone();
        app.cursor = Some(tab_body(&app, first));
        app.left_mouse_input(ElementState::Pressed);
        let end = tab_body(&app, second);
        app.cursor_moved(end.0, end.1);
        assert!(app.tab_drag_escape(&Key::Named(NamedKey::Escape)));
        assert!(app.tab_motion.is_none());
        assert_eq!(app.tabs, order);
    }

    #[test]
    fn reduced_motion_keeps_pointer_tracking_and_snaps_neighbors_without_frame_loops() {
        let mut app = app();
        app.reduced_tab_motion = true;
        let first = app.tab.id;
        app.new_tab();
        let second = app.tab.id;
        app.cursor = Some(tab_body(&app, first));
        app.left_mouse_input(ElementState::Pressed);
        let end = tab_body(&app, second);
        app.cursor_moved(end.0 + 20.0, end.1);
        assert_eq!(app.pump_tab_motion_at(Instant::now()), None);
        app.left_mouse_input(ElementState::Released);
        assert_eq!(
            app.tabs.tabs().iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [second, first]
        );
        assert!(app.tab_motion.is_none());
    }

    #[test]
    fn native_drag_coordinates_reorder_neighbors_and_feed_the_next_strip_frame() {
        for scale in [1.0, 2.0] {
            let mut app = app();
            app.reduced_tab_motion = true;
            app.platform.window_controls_inset = 88.0;
            let first = app.tab.id;
            app.new_tab();
            let second = app.tab.id;
            let active = app.tab.id;
            for (start, end, expected) in [
                ((351.0, 20.0), (227.82, 19.64), vec![second, first]),
                ((187.85, 22.51), (359.88, 26.51), vec![first, second]),
            ] {
                // winit supplies physical positions; the event handler converts
                // them exactly once before calling cursor_moved.
                let to_logical = |point: (f64, f64)| {
                    let physical =
                        winit::dpi::PhysicalPosition::new(point.0 * scale, point.1 * scale);
                    physical.to_logical::<f64>(scale)
                };
                let start = to_logical(start);
                app.cursor = Some((start.x, start.y));
                app.left_mouse_input(ElementState::Pressed);
                let end = to_logical(end);
                app.cursor_moved(end.x, end.y);
                let drag = app.tab_drag.unwrap();
                assert!(drag.moving);
                assert!(drag.target.is_some());
                let mut preview = Pixmap::new(1120, 100).unwrap();
                app.strip().draw_drag(&mut preview, 1.0, false, Some(drag));
                assert!(preview.pixels().iter().any(|pixel| pixel.alpha() > 0));
                app.left_mouse_input(ElementState::Released);
                assert_eq!(
                    app.tab_entries()
                        .iter()
                        .map(|(id, _)| *id)
                        .collect::<Vec<_>>(),
                    expected
                );
                let next_frame = app.strip();
                assert_eq!(next_frame.tab_at(Some((110.0, 20.0))), Some(expected[0]));
                assert_eq!(app.tabs.active(), Some(active));
                assert!(app.tab_drag.is_none());
            }
        }
    }

    #[test]
    fn tab_drag_moves_both_directions_without_switching_or_reloading() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        app.new_tab();
        let second = app.tab.id;
        app.new_tab();
        let active = app.tab.id;
        app.tab.page_zoom = 1.5;
        app.tab.scroll_y = 30.0;
        let mut find = FindInPage::default();
        find.insert("welcome");
        app.tab.find = Some(find);
        let title = app.tab.title.clone();
        let address = app.tab.address.clone();
        let background = app.inactive.get(&first).unwrap().loaded_page.clone();
        let page = app.tab.loaded_page.clone();
        let history = app.tab.browser_state.clone();
        let document = app.tab.document_id;
        let navigation = app.tab.navigation_id;
        let left = tab_body(&app, first);
        drag_tab_to(&mut app, active, left);
        assert_eq!(
            app.tabs.tabs().iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [active, first, second]
        );
        let right = {
            let strip = app.strip();
            let (_, rect) = strip
                .regions
                .iter()
                .find(|(a, _)| *a == TabAction::Select(second))
                .unwrap();
            (f64::from(rect.right() - 1.0), 20.0)
        };
        drag_tab_to(&mut app, active, right);
        assert_eq!(
            app.tabs.tabs().iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [first, second, active]
        );
        // Moving a background tab must keep the current tab active too.
        let left = tab_body(&app, first);
        drag_tab_to(&mut app, second, left);
        assert_eq!(app.tab.id, active);
        assert_eq!(app.tabs.active(), Some(active));
        assert_eq!(app.tab.loaded_page, page);
        assert_eq!(app.tab.browser_state, history);
        assert_eq!(app.tab.document_id, document);
        assert_eq!(app.tab.navigation_id, navigation);
        assert_eq!(app.tab.page_zoom, 1.5);
        assert_eq!(app.tab.scroll_y, 30.0);
        assert_eq!(app.tab.title, title);
        assert_eq!(app.tab.address, address);
        assert_eq!(app.tab.find.as_ref().unwrap().query, "welcome");
        assert_eq!(app.inactive.get(&first).unwrap().loaded_page, background);
    }

    #[test]
    fn tab_switch_and_close_cancel_a_pending_drag() {
        let mut app = app();
        let first = app.tab.id;
        app.new_tab();
        let second = app.tab.id;
        app.cursor = Some(tab_body(&app, first));
        app.left_mouse_input(ElementState::Pressed);
        app.move_tab_pointer(Some((200.0, 20.0)));
        app.switch_tab(first);
        assert!(app.tab_drag.is_none());
        app.cursor = Some(tab_body(&app, first));
        app.left_mouse_input(ElementState::Pressed);
        app.move_tab_pointer(Some((200.0, 20.0)));
        app.close_tab(second);
        assert!(app.tab_drag.is_none());
        assert_eq!(app.tab.id, first);
    }

    #[test]
    fn small_tab_movements_remain_clicks_and_escape_or_outside_cancel() {
        let mut app = app();
        app.new_tab();
        let first = app.tabs.tabs()[0].id;
        let start = tab_body(&app, first);
        app.cursor = Some(start);
        app.left_mouse_input(ElementState::Pressed);
        app.move_tab_pointer(Some((start.0 + 3.0, start.1)));
        app.left_mouse_input(ElementState::Released);
        assert_eq!(app.tab.id, first);
        let order = app.tabs.clone();

        app.cursor = Some(start);
        app.left_mouse_input(ElementState::Pressed);
        app.move_tab_pointer(Some((start.0 + 100.0, start.1)));
        assert!(app.tab_drag_escape(&Key::Named(NamedKey::Escape)));
        app.left_mouse_input(ElementState::Released);
        assert_eq!(app.tabs, order);

        drag_tab_to(&mut app, first, (0.0, 200.0));
        assert_eq!(app.tabs, order);
        app.cursor = Some(start);
        app.left_mouse_input(ElementState::Pressed);
        app.move_tab_pointer(Some((start.0 + 100.0, start.1)));
        // Focus loss, cursor exit and resize share this cancellation path.
        app.cancel_tab_drag();
        assert!(app.tab_drag.is_none());
        assert!(app.tab_pressed.is_none());
        assert_eq!(app.tabs, order);
    }

    #[test]
    fn saved_visit_autocompletes_after_tab_closure_and_browser_restart() {
        let path = std::env::temp_dir().join(format!(
            "byui-completion-restart-{}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut first = app();
        first.address_history = crate::address_history::AddressHistory::open(path.clone());
        let url = "https://byui.instructure.com/";
        first.page_loaded(url, fixture_page(url, "Canvas"));
        let visited_tab = first.tab.id;
        first.new_tab();
        first.close_tab(visited_tab);
        first.insert_address_text("byui.instr");
        assert_eq!(first.tab.suggestions[0].1, url);
        drop(first);

        let mut reopened = app();
        reopened.address_history = crate::address_history::AddressHistory::open(path.clone());
        reopened.begin_address_edit();
        reopened.insert_address_text("BYUI.INSTRUCTURE.COM");
        assert_eq!(reopened.tab.suggestions[0].1, url);
        assert_eq!(reopened.tab.suggestions[0].2, None);
        reopened.key_down(Key::Named(NamedKey::ArrowDown));
        assert_eq!(reopened.tab.suggestion_selected, Some(0));
        std::fs::remove_file(path).unwrap();
    }

    fn navigation(
        address: &str,
        result: Result<browser::Page, browser::LoadError>,
    ) -> browser::Navigation {
        browser::Navigation {
            address: address.to_owned(),
            result,
            timeline: Vec::new(),
            network_events: Vec::new(),
        }
    }

    #[test]
    fn appearance_survives_restart_and_recovers_from_preference_errors() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("byui-appearance-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("appearance");
        let mut app = app_with_appearance_path(Some(path.clone()));
        assert_eq!(app.appearance, Appearance::System);

        for choice in [Appearance::Dark, Appearance::Light, Appearance::System] {
            app.set_appearance(choice);
            let mut reopened = app_with_appearance_path(Some(path.clone()));
            assert_eq!(reopened.appearance, choice);
            assert_eq!(reopened.tab.chrome.dark, choice == Appearance::Dark);
            reopened.set_system_appearance(Some(Theme::Dark));
            assert_eq!(reopened.tab.chrome.dark, choice != Appearance::Light);
        }

        std::fs::write(&path, "unknown").unwrap();
        let recovered = app_with_appearance_path(Some(path.clone()));
        assert_eq!(recovered.appearance, Appearance::System);
        assert!(!recovered.tab.chrome.dark);

        // A directory at the destination forces replacement to fail.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        app.set_appearance(Appearance::Dark);
        assert!(app.tab.chrome.dark);
        assert_eq!(app.appearance, Appearance::Dark);
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn appearance_menu_selects_each_mode_and_system_updates_respect_overrides() {
        let mut app = app();
        assert_eq!(app.appearance, Appearance::System);
        assert!(!app.tab.chrome.dark);
        app.set_system_appearance(Some(Theme::Dark));
        assert!(app.tab.chrome.dark);

        for (index, mode, dark) in [
            (1, Appearance::Light, false),
            (2, Appearance::Dark, true),
            (0, Appearance::System, false),
        ] {
            app.set_system_appearance(Some(Theme::Light));
            let menu = ContextMenu::appearance(800.0, 600.0, app.appearance);
            app.context_menu = Some(menu);
            app.cursor = Some(menu.item_center(index));
            app.left_mouse_input(ElementState::Pressed);
            app.left_mouse_input(ElementState::Released);
            assert_eq!(app.appearance, mode);
            assert_eq!(app.tab.chrome.dark, dark);
            assert!(app.context_menu.is_none());
            if mode == Appearance::Light {
                app.set_system_appearance(Some(Theme::Dark));
                assert!(!app.tab.chrome.dark);
            }
            if mode == Appearance::Dark {
                app.set_system_appearance(None);
                assert!(app.tab.chrome.dark);
            }
        }
        app.set_system_appearance(Some(Theme::Dark));
        assert!(app.tab.chrome.dark);
        app.set_system_appearance(None);
        assert!(!app.tab.chrome.dark);
    }

    #[test]
    fn appearance_restyles_pages_and_keeps_the_find_query() {
        let mut app = app();
        app.tab.page = Some(((1, 1), Pixmap::new(1, 1).unwrap()));
        app.set_appearance(Appearance::Dark);
        // Pages see the appearance as `prefers-color-scheme` and the
        // color-scheme client hint, so they are restyled and repainted.
        assert!(app.tab.page.is_none());
        assert!(app.tab.page_layout_stale);
        assert!(app.client_hints.prefers_dark());
        // Choosing the appearance already in effect changes nothing.
        app.tab.page = Some(((1, 1), Pixmap::new(1, 1).unwrap()));
        app.tab.page_layout_stale = false;
        app.set_appearance(Appearance::Dark);
        assert!(app.tab.page.is_some());

        let mut find = FindInPage::default();
        find.insert("welcome");
        app.tab.find = Some(find);
        app.set_appearance(Appearance::Light);
        assert!(app.tab.page.is_none());
        assert_eq!(app.tab.find.as_ref().unwrap().query, "welcome");
    }

    #[test]
    fn appearance_updates_open_devtools_and_survives_tab_switching_without_navigation() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        app.ensure_devtools_panel();
        let page = app.tab.loaded_page.clone();
        let document = app.tab.document_id;
        let navigation = app.tab.navigation_id;
        app.tab.scripts_evaluated = true;
        let mut light = Pixmap::new(800, 600).unwrap();
        let mut dark = Pixmap::new(800, 600).unwrap();

        app.draw_devtools(&mut light, 1.0);
        app.set_appearance(Appearance::Dark);
        app.draw_devtools(&mut dark, 1.0);
        assert_ne!(light.data(), dark.data());
        assert!(app.tab.devtools_panel.is_some());
        assert_eq!(app.tab.loaded_page, page);
        assert_eq!(app.tab.document_id, document);
        assert_eq!(app.tab.navigation_id, navigation);
        assert!(app.tab.scripts_evaluated);

        app.new_tab();
        assert!(app.tab.chrome.dark);
        app.switch_tab(first);
        assert!(app.tab.chrome.dark);
        assert_eq!(app.appearance, Appearance::Dark);
        assert_eq!(app.tab.loaded_page, page);
        assert!(app.tab.devtools_panel.is_some());
    }

    #[test]
    fn site_info_tracks_the_displayed_document_and_resets_on_tab_switch() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        app.site_info_open = true;
        assert_eq!(
            site_info::labels(app.site_info_url()).1,
            "Internal browser page"
        );

        // The request and the address being edited are both independent of
        // the final URL of the document displayed in the tab.
        let requested = "http://example.test/";
        let destination = "https://redirected.test/page";
        app.navigation_finished(
            app.tab.navigation_id,
            navigation(requested, Ok(fixture_page(destination, "Redirected"))),
            NavigationBehavior::Auto,
        );
        app.begin_address_edit();
        app.tab.address = "https://unsubmitted.test/".into();
        assert!(app.site_info_open);
        assert_eq!(
            site_info::labels(app.site_info_url()),
            ("redirected.test".into(), "URL scheme: HTTPS")
        );

        app.new_tab();
        assert!(!app.site_info_open);
        app.site_info_open = true;
        app.switch_tab(first);
        assert!(!app.site_info_open);
        assert_eq!(app.site_info_url(), destination);
    }

    #[test]
    fn site_info_dismissal_preserves_address_editing_and_find_state() {
        let mut app = app();
        let popup = site_info::Popup::new(800.0, 600.0).unwrap();
        app.tab.address = "https://draft.test/".into();
        app.tab.chrome.address_focused = true;
        app.tab.chrome.address_caret = 11;
        app.tab.chrome.address_anchor = Some(8);
        app.tab.find = Some(FindInPage::default());

        app.site_info_open = true;
        assert!(app.site_info_escape(&Key::Named(NamedKey::Escape)));
        assert!(!app.site_info_open);

        app.site_info_open = true;
        app.cursor = Some(popup.close_center());
        assert!(app.site_info_mouse_input(popup, ElementState::Pressed));
        assert!(!app.site_info_open);

        app.site_info_open = true;
        app.cursor = Some((0.0, 0.0));
        assert!(!app.site_info_mouse_input(popup, ElementState::Pressed));
        assert!(!app.site_info_open);
        assert!(app.tab.chrome.address_focused);
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((8, 11))
        );
        assert_eq!(app.tab.address, "https://draft.test/");
        assert!(app.tab.find.is_some());
    }

    #[test]
    fn tab_titles_follow_loaded_documents_and_background_navigation_not_address_editing() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        assert_eq!(app.tab_entries(), [(first, "Welcome".into())]);
        let url = "https://www.example.com/full/path?query=yes#section";
        let mut page = fixture_page(url, "body");
        page.html = "<title>Example Document</title><body>body</body>".into();
        app.page_loaded(url, page);
        assert_eq!(app.tab.title, "Example Document");
        assert_eq!(app.tab.address, url);
        app.begin_address_edit();
        app.insert_address_text("https://typed.test/not-yet-loaded");
        assert_eq!(app.tab_entries()[0].1, "Example Document");
        app.new_tab();
        let second = app.tab.id;
        app.with_tab(first, |app| app.tab.navigation_id = 9);
        let new_url = "https://background.test/full/path";
        let mut loaded = fixture_page(new_url, "new");
        loaded.html = "<title>Background Title</title>".into();
        app.handle_user_event(UserEvent::Navigated {
            tab: first,
            id: 9,
            navigation: navigation(new_url, Ok(loaded)),
            behavior: NavigationBehavior::Auto,
        });
        assert_eq!(app.tab.id, second);
        assert_eq!(app.tab.title, "Welcome");
        assert_eq!(app.tab_entries()[0].1, "Background Title");
        app.switch_tab(first);
        assert_eq!(app.tab.address, new_url);
        assert_eq!(app.tab.title, "Background Title");
        let no_title = fixture_page("https://www.fallback.test/long/path", "body");
        app.page_loaded(&no_title.url, no_title.clone());
        assert_eq!(app.tab.title, "fallback.test");
        assert_eq!(app.tab.address, no_title.url);
        let old_title = app.tab.title.clone();
        app.tab.navigation_id = 10;
        let stale = fixture_page("https://stale.test/", "stale");
        app.navigation_finished(
            9,
            navigation(&stale.url, Ok(stale.clone())),
            NavigationBehavior::Auto,
        );
        assert_eq!(app.tab.title, old_title);
        app.tab.address = "https://missing.test/full/path".into();
        app.navigation_finished(
            10,
            navigation(
                "https://missing.test/full/path",
                Err(browser::LoadError::Status {
                    status: 500,
                    status_text: "Error".into(),
                }),
            ),
            NavigationBehavior::Auto,
        );
        assert_ne!(app.tab.title, old_title);
        assert_eq!(app.tab.address, "https://missing.test/full/path");
    }

    #[test]
    fn redirects_update_the_address_bar_for_the_current_navigation_only() {
        let mut app = app();
        app.ensure_welcome_loaded();
        app.tab.navigation_id = 4;
        app.tab.navigation_loading = Some((4, app.begin_loading()));
        app.tab.address = "http://start.test/".into();
        let tab = app.tab.id;
        for hop in ["https://middle.test/", "https://final.test/landing"] {
            app.handle_user_event(UserEvent::Redirected {
                tab,
                id: 4,
                url: hop.into(),
            });
            assert_eq!(app.tab.address, hop);
        }
        app.handle_user_event(UserEvent::Redirected {
            tab,
            id: 3,
            url: "https://stale.test/".into(),
        });
        assert_eq!(app.tab.address, "https://final.test/landing");
        app.tab.chrome.address_focused = true;
        app.handle_user_event(UserEvent::Redirected {
            tab,
            id: 4,
            url: "https://typing.test/".into(),
        });
        assert_eq!(app.tab.address, "https://final.test/landing");
    }

    #[test]
    fn strip_paging_and_cross_region_releases_do_not_leave_armed_page_controls() {
        let mut app = app();
        app.ensure_welcome_loaded();
        for _ in 0..15 {
            app.new_tab();
        }
        let click = |app: &mut App, action: TabAction| {
            let rect = app
                .strip()
                .regions
                .into_iter()
                .find(|(a, _)| *a == action)
                .unwrap()
                .1;
            app.cursor = Some((
                (rect.x() + rect.width() / 2.0) as f64,
                (rect.y() + rect.height() / 2.0) as f64,
            ));
            app.left_mouse_input(ElementState::Pressed);
            app.left_mouse_input(ElementState::Released);
        };
        let last = app.strip().start;
        click(&mut app, TabAction::Next);
        click(&mut app, TabAction::Next);
        assert_eq!(app.strip().start, last);
        click(&mut app, TabAction::Previous);
        assert!(app.strip().start < last);
        app.page_press = true;
        app.tab.chrome.pressed = Some(Control::Reload);
        app.source_close_pressed = true;
        app.elements_close_pressed = true;
        app.find_pressed = Some(FindAction::Close);
        app.cursor = Some((1.0, 1.0));
        app.left_mouse_input(ElementState::Released);
        assert!(!app.page_press);
        assert!(app.tab.chrome.pressed.is_none());
        assert!(!app.source_close_pressed);
        assert!(!app.elements_close_pressed);
        assert!(app.find_pressed.is_none());
        app.reveal_active_tab();
        let active = app
            .tabs
            .tabs()
            .iter()
            .position(|tab| tab.id == app.tab.id)
            .unwrap();
        let strip = app.strip();
        assert!(active >= strip.start && active < strip.start + strip.visible);
    }

    #[test]
    fn new_tab_shortcut_and_closing_the_final_tab_quits() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        app.new_tab();
        let second = app.tab.id;
        assert_ne!(first, second);
        assert_eq!(app.tabs.tab_count(), 2);
        assert_eq!(app.tab.browser_state.visited_urls(), ["byui://welcome"]);
        app.open_find();
        app.modifiers = ModifiersState::CONTROL;
        assert!(app.tab_shortcut(&Key::Character("t".into())));
        let third = app.tab.id;
        assert_ne!(second, third);
        assert!(app.tab.find.is_none());
        assert!(app.inactive[&second].find.is_some());
        app.close_tab(second);
        assert_eq!(app.tab.id, third);
        app.close_tab(first);
        assert!(!app.exit_requested, "closing a non-final tab keeps running");
        app.close_tab(third);
        assert!(app.exit_requested, "closing the final tab quits");
        assert_eq!(app.tabs.tab_count(), 1, "the final tab is left in place");
        assert_eq!(app.tab.id, third);
        #[cfg(target_os = "macos")]
        {
            app.modifiers = ModifiersState::SUPER;
            assert!(app.tab_shortcut(&Key::Character("t".into())));
        }
    }

    #[test]
    fn new_tab_focuses_the_address_field() {
        let mut app = app();
        app.ensure_welcome_loaded();
        assert!(!app.tab.chrome.address_focused);
        app.new_tab();
        assert!(app.tab.chrome.address_focused);
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((0, app.tab.address.len()))
        );
    }

    #[test]
    fn close_and_number_shortcuts_close_and_select_tabs() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        app.new_tab();
        let second = app.tab.id;
        app.new_tab();
        let third = app.tab.id;
        app.modifiers = ModifiersState::CONTROL;
        assert!(app.tab_shortcut(&Key::Character("1".into())));
        assert_eq!(app.tab.id, first);
        assert!(app.tab_shortcut(&Key::Character("2".into())));
        assert_eq!(app.tab.id, second);
        assert!(app.tab_shortcut(&Key::Character("9".into())));
        assert_eq!(app.tab.id, third, "9 selects the last tab");
        assert!(app.tab_shortcut(&Key::Character("8".into())));
        assert_eq!(app.tab.id, third, "a missing position is ignored");
        assert!(app.tab_shortcut(&Key::Character("w".into())));
        assert_eq!(app.tabs.tab_count(), 2);
        assert!(!app.tabs.tabs().iter().any(|tab| tab.id == third));
        assert_ne!(app.tab.id, third);
        app.modifiers = ModifiersState::CONTROL | ModifiersState::SHIFT;
        assert!(!app.tab_shortcut(&Key::Character("W".into())));
        assert_eq!(app.tabs.tab_count(), 2);
        app.modifiers = ModifiersState::empty();
        assert!(!app.tab_shortcut(&Key::Character("w".into())));
        #[cfg(target_os = "macos")]
        {
            app.modifiers = ModifiersState::SUPER;
            assert!(app.tab_shortcut(&Key::Character("1".into())));
            assert_eq!(app.tab.id, first);
            assert!(app.tab_shortcut(&Key::Character("w".into())));
            assert_eq!(app.tabs.tab_count(), 1);
            assert!(!app.exit_requested);
        }
        app.modifiers = ModifiersState::CONTROL;
        while app.tabs.tab_count() > 1 {
            assert!(app.tab_shortcut(&Key::Character("w".into())));
        }
        assert!(!app.exit_requested);
        assert!(app.tab_shortcut(&Key::Character("w".into())));
        assert!(app.exit_requested, "Control+W on the final tab quits");
    }

    #[test]
    fn address_shortcut_focuses_and_selects_the_address() {
        let mut app = app();
        app.ensure_welcome_loaded();
        assert!(!app.tab.chrome.address_focused);
        app.modifiers = ModifiersState::CONTROL;
        app.key_down(Key::Character("l"));
        assert!(app.tab.chrome.address_focused);
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((0, app.tab.address.len()))
        );
    }

    #[test]
    fn switching_restores_documents_history_scroll_zoom_find_and_panels_without_scripts() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        let page = fixture_page("https://first.test/", "first first");
        app.page_loaded(&page.url, page.clone());
        app.tab.scroll_y = 123.0;
        app.tab.page_zoom = 1.5;
        app.open_find();
        app.tab.find.as_mut().unwrap().insert("first");
        app.show_page_source();
        app.show_elements();
        app.tab.scripts_evaluated = true;
        let doc = app.tab.document_id;
        let history = app.tab.browser_state.clone();
        app.new_tab();
        let second = app.tab.id;
        assert_eq!(app.tab.scroll_y, 0.0);
        assert_eq!(app.tab.page_zoom, 1.0);
        assert!(app.tab.find.is_none());
        assert!(app.tab.elements.is_none());
        let other = fixture_page("https://second.test/", "second");
        app.page_loaded(&other.url, other.clone());
        app.switch_tab(first);
        assert_eq!(app.tab.loaded_page, Some(page));
        assert_eq!(app.tab.address, "https://first.test/");
        assert_eq!(app.tab.browser_state, history);
        assert_eq!(app.tab.scroll_y, 123.0);
        assert_eq!(app.tab.page_zoom, 1.5);
        assert!(app.tab.scripts_evaluated);
        assert_eq!(app.tab.document_id, doc);
        assert_eq!(app.tab.find.as_ref().unwrap().query, "first");
        assert!(app.tab.page_source.is_some());
        assert!(app.tab.elements.is_some());
        app.switch_tab(second);
        assert_eq!(app.tab.loaded_page, Some(other));
        assert_eq!(app.tab.browser_state.visited_urls().len(), 2);
    }

    #[test]
    fn background_navigation_is_scoped_by_tab_and_request_and_closed_results_are_ignored() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        app.tab.navigation_id = 5;
        let loading = app.begin_loading();
        app.tab.navigation_loading = Some((5, loading));
        app.new_tab();
        let second = app.tab.id;
        let active_page = app.tab.loaded_page.clone();
        app.tab.navigation_id = 5;
        let active_loading = app.begin_loading();
        app.tab.navigation_loading = Some((5, active_loading));
        let result = fixture_page("https://first.test/", "loaded in background");
        app.handle_user_event(UserEvent::Navigated {
            tab: first,
            id: 5,
            navigation: navigation(&result.url, Ok(result.clone())),
            behavior: NavigationBehavior::Auto,
        });
        assert_eq!(app.tab.id, second);
        assert_eq!(app.tab.loaded_page, active_page);
        assert!(app.tab.chrome.loading);
        let background = app.tab_state(first).unwrap();
        assert_eq!(background.loaded_page, Some(result));
        assert!(!background.chrome.loading);
        let stale = fixture_page("https://stale.test/", "stale");
        app.handle_user_event(UserEvent::Navigated {
            tab: first,
            id: 4,
            navigation: navigation(&stale.url, Ok(stale.clone())),
            behavior: NavigationBehavior::Auto,
        });
        assert_eq!(app.tab_state(first).unwrap().address, "https://first.test/");
        app.close_tab(first);
        app.handle_user_event(UserEvent::Navigated {
            tab: first,
            id: 5,
            navigation: navigation(&stale.url, Ok(stale.clone())),
            behavior: NavigationBehavior::Auto,
        });
        assert_eq!(app.tab.id, second);
        assert_eq!(app.tab.loaded_page, active_page);
        assert!(app.tab.chrome.loading);
    }

    #[test]
    fn background_failure_updates_only_its_owner_and_preserves_history() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        app.tab.navigation_id = 1;
        let history = app.tab.browser_state.clone();
        app.new_tab();
        let second = app.tab.id;
        app.handle_user_event(UserEvent::Navigated {
            tab: first,
            id: 1,
            navigation: navigation(
                "https://missing.test/",
                Err(browser::LoadError::Status {
                    status: 500,
                    status_text: "failure".into(),
                }),
            ),
            behavior: NavigationBehavior::Auto,
        });
        assert_eq!(app.tab.id, second);
        assert_eq!(app.tab.address, "byui://welcome");
        assert!(
            app.tab_state(first)
                .unwrap()
                .loaded_page
                .as_ref()
                .unwrap()
                .html
                .contains("500")
        );
        assert_eq!(app.tab_state(first).unwrap().browser_state, history);
    }

    #[test]
    fn script_navigation_and_audit_results_are_scoped_to_tab_and_document() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        let document = app.tab.document_id;
        app.show_elements();
        let audit = app.tab.audit_id;
        app.new_tab();
        let second = app.tab.id;
        let active_navigation = app.tab.navigation_id;
        app.handle_user_event(UserEvent::LocationNavigate {
            tab: first,
            document,
            url: Url::parse("https://first.test/").unwrap(),
            behavior: NavigationBehavior::Auto,
        });
        let next = app.tab_state(first).unwrap().navigation_id;
        assert!(next > 0);
        assert_eq!(app.tab.navigation_id, active_navigation);
        app.handle_user_event(UserEvent::LocationNavigate {
            tab: first,
            document: document + 1,
            url: Url::parse("https://stale.test/").unwrap(),
            behavior: NavigationBehavior::Auto,
        });
        assert_eq!(app.tab_state(first).unwrap().navigation_id, next);
        app.handle_user_event(UserEvent::AuditFinished {
            tab: first,
            id: audit,
            report: Box::new(devtools::compat::AuditReport::default()),
        });
        assert!(matches!(
            *app.tab_state(first)
                .unwrap()
                .elements
                .as_ref()
                .unwrap()
                .compat
                .state(),
            CompatState::Ready(_)
        ));
        assert!(app.tab.elements.is_none());
        assert_eq!(app.tab.id, second);
        app.close_tab(first);
        app.handle_user_event(UserEvent::LocationNavigate {
            tab: first,
            document,
            url: Url::parse("https://closed.test/").unwrap(),
            behavior: NavigationBehavior::Auto,
        });
        assert_eq!(app.tab.navigation_id, active_navigation);
    }

    #[test]
    fn reload_completions_and_find_queries_stay_per_tab() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        let id = app.begin_loading();
        let done = Rc::new(std::cell::Cell::new(false));
        let probe = done.clone();
        app.tab.reload_completion = Some((id, Box::new(move || probe.get())));
        app.open_find();
        app.tab.find.as_mut().unwrap().insert("first query");
        app.new_tab();
        let second = app.tab.id;
        let current = app.begin_loading();
        app.open_find();
        app.tab.find.as_mut().unwrap().insert("second query");
        done.set(true);
        app.poll_reloads();
        assert!(app.tab.chrome.loading);
        assert!(!app.tab_state(first).unwrap().chrome.loading);
        assert_eq!(app.tab.find.as_ref().unwrap().query, "second query");
        app.switch_tab(first);
        assert_eq!(app.tab.find.as_ref().unwrap().query, "first query");
        app.switch_tab(second);
        app.finish_loading(current);
        assert!(!app.tab.chrome.loading);
    }

    #[test]
    fn tab_strip_clicks_select_close_and_open_without_falling_through_to_page() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        app.new_tab();
        let second = app.tab.id;
        for action in [
            TabAction::Select(first),
            TabAction::Close(second),
            TabAction::New,
        ] {
            let rect = app
                .strip()
                .regions
                .into_iter()
                .find(|(a, _)| *a == action)
                .unwrap()
                .1;
            app.cursor = Some((
                (rect.x() + rect.width() / 2.0) as f64,
                (rect.y() + rect.height() / 2.0) as f64,
            ));
            app.left_mouse_input(ElementState::Pressed);
            app.left_mouse_input(ElementState::Released);
            assert!(!app.page_press);
            match action {
                TabAction::Select(_) => assert_eq!(app.tab.id, first),
                TabAction::Close(_) => {
                    assert!(app.tab_state(second).is_none());
                    assert_eq!(app.tab.id, first);
                    assert_eq!(app.tabs.active(), Some(first));
                }
                TabAction::New => assert_ne!(app.tab.id, first),
                _ => {}
            }
        }
    }

    #[test]
    fn middle_click_closes_the_tab_released_on_and_ignores_drags_off_it() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        app.new_tab();
        let second = app.tab.id;
        app.new_tab();
        let third = app.tab.id;
        let center = |app: &App, id: TabId| {
            let rect = app
                .strip()
                .regions
                .into_iter()
                .find(|(a, _)| *a == TabAction::Select(id))
                .unwrap()
                .1;
            Some((
                (rect.x() + rect.width() / 3.0) as f64,
                (rect.y() + rect.height() / 2.0) as f64,
            ))
        };

        // Pressing on one tab and releasing on another closes nothing.
        app.cursor = center(&app, first);
        app.middle_mouse_input(ElementState::Pressed);
        app.cursor = center(&app, second);
        app.middle_mouse_input(ElementState::Released);
        assert_eq!(app.tabs.tab_count(), 3);

        // Middle-clicking an inactive tab closes it without changing selection.
        app.cursor = center(&app, first);
        app.middle_mouse_input(ElementState::Pressed);
        app.middle_mouse_input(ElementState::Released);
        assert!(app.tab_state(first).is_none());
        assert_eq!(app.tab.id, third);

        // Middle-clicking the active tab closes it and activates a neighbor.
        app.cursor = center(&app, third);
        app.middle_mouse_input(ElementState::Pressed);
        app.middle_mouse_input(ElementState::Released);
        assert!(app.tab_state(third).is_none());
        assert_eq!(app.tab.id, second);
        assert!(!app.page_press);

        // Middle-clicking the page leaves the last tab alone.
        app.cursor = Some((200.0, crate::tab_strip::HEIGHT + 200.0));
        app.middle_mouse_input(ElementState::Pressed);
        app.middle_mouse_input(ElementState::Released);
        assert_eq!(app.tabs.tab_count(), 1);
        assert!(!app.exit_requested);
    }

    #[test]
    fn live_javascript_sessions_survive_switches_and_are_independent() {
        struct Recording(std::sync::mpsc::Sender<String>);
        impl webapis::AlertSink for Recording {
            fn alert(&self, message: &str) {
                let _ = self.0.send(message.into());
            }
        }
        let mut app = app();
        let first = app.tab.id;
        let script = "var count = 0; function callback() { count = count + 1; alert(count) } document.addEventListener('click', callback)";
        let page = browser::Page {
            url: "https://session.test/".into(),
            html: "<body><script></script></body>".into(),
            stylesheets: vec![],
            scripts: vec![script.into()],
            resources: Default::default(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let alerts = Arc::new(Recording(tx));
        app.page_loaded(&page.url, page.clone());
        app.tab
            .page_events
            .load(&page, alerts.clone(), app.runtime.clone(), 1.0);
        app.tab.scripts_evaluated = true;
        app.tab.page_events.click(None);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "1");
        app.new_tab();
        let second = app.tab.id;
        app.page_loaded(&page.url, page.clone());
        app.tab
            .page_events
            .load(&page, alerts, app.runtime.clone(), 1.0);
        app.tab.scripts_evaluated = true;
        app.tab.page_events.click(None);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "1");
        app.switch_tab(first);
        assert!(app.tab.scripts_evaluated);
        app.tab.page_events.click(None);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "2");
        app.switch_tab(second);
        app.tab.page_events.click(None);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "2");
    }
    #[test]
    fn devtools_console_network_and_performance_follow_their_tab() {
        let mut app = app();
        let a_page = fixture_page("https://a.test/", "A");
        app.page_loaded(&a_page.url, a_page.clone());
        let a = app.tab.id;
        app.ensure_devtools_panel();
        app.tab
            .devtools_panel
            .as_mut()
            .unwrap()
            .set_tab(DockTab::Performance);
        let a_console = Arc::clone(&app.tab.console);
        let a_performance = Arc::clone(&app.tab.performance);
        let console = crate::content::DevtoolsConsole(Arc::clone(&a_console));
        webapis::ConsoleSink::log(&console, "A only");
        app.record_performance([TimelineEvent::new(
            EventCategory::Script,
            "A work",
            Instant::now(),
            Duration::from_millis(2),
        )]);
        let a_network = app.tab.network_log.clone();
        app.new_tab();
        let b = app.tab.id;
        assert!(!Arc::ptr_eq(&a_console, &app.tab.console));
        assert!(!Arc::ptr_eq(&a_performance, &app.tab.performance));
        assert!(app.tab.console.lock().unwrap().entries().is_empty());
        app.ensure_devtools_panel();
        assert_eq!(
            app.tab.devtools_panel.as_ref().unwrap().tab(),
            DockTab::Elements
        );
        app.tab
            .console
            .lock()
            .unwrap()
            .log(devtools::Level::Log, "B only");
        // A background script still holds its own sink, never the selected tab's.
        webapis::ConsoleSink::log(&console, "A background");
        assert_eq!(app.tab.console.lock().unwrap().entries().len(), 1);
        app.switch_tab(a);
        assert_eq!(app.tab.console.lock().unwrap().entries().len(), 2);
        assert_eq!(
            app.tab.console.lock().unwrap().entries()[1].message,
            "A background"
        );
        assert_eq!(app.tab.network_log, a_network);
        assert_eq!(
            app.tab.performance.lock().unwrap().entries()[0].label,
            "A work"
        );
        assert_eq!(
            app.tab.devtools_panel.as_ref().unwrap().tab(),
            DockTab::Performance
        );
        app.close_tab(b);
        assert_eq!(app.tab.id, a);
        assert_eq!(app.tab.console.lock().unwrap().entries().len(), 2);
    }

    #[test]
    fn background_history_completion_and_failure_keep_page_and_cursor_together() {
        let mut app = app();
        let first = fixture_page("https://first.test/", "first");
        let second = fixture_page("https://second.test/", "second");
        app.page_loaded(&first.url, first.clone());
        app.page_loaded(&second.url, second.clone());
        let owner = app.tab.id;
        app.tab.history_rollback = Some(app.tab.browser_state.clone());
        assert_eq!(
            app.tab.browser_state.go_back().as_deref(),
            Some(first.url.as_str())
        );
        app.tab.navigation_id = 4;
        app.new_tab();
        let selected = app.tab.id;
        app.handle_user_event(UserEvent::Navigated {
            tab: owner,
            id: 4,
            navigation: navigation(&first.url, Ok(first.clone())),
            behavior: NavigationBehavior::History,
        });
        assert_eq!(app.tab.id, selected);
        app.switch_tab(owner);
        assert_eq!(app.tab.loaded_page, Some(first.clone()));
        assert_eq!(
            app.tab.browser_state.current_url(),
            Some(first.url.as_str())
        );
        assert_eq!(app.tab.browser_state.visited_urls().len(), 2);
        app.tab.chrome.can_go_forward = app.tab.browser_state.can_go_forward();
        assert!(app.tab.chrome.can_go_forward);
        let previous = app.tab.browser_state.clone();
        app.tab.history_rollback = Some(previous.clone());
        assert_eq!(
            app.tab.browser_state.go_forward().as_deref(),
            Some(second.url.as_str())
        );
        app.tab.navigation_id = 5;
        let loading = app.begin_loading();
        app.tab.navigation_loading = Some((5, loading));
        app.new_tab();
        app.handle_user_event(UserEvent::Navigated {
            tab: owner,
            id: 5,
            navigation: navigation(
                &second.url,
                Err(browser::LoadError::Status {
                    status: 500,
                    status_text: "failure".into(),
                }),
            ),
            behavior: NavigationBehavior::History,
        });
        app.switch_tab(owner);
        assert_eq!(app.tab.loaded_page, Some(first));
        assert_eq!(app.tab.browser_state, previous);
        assert!(!app.tab.chrome.loading);
        assert!(app.tab.chrome.can_go_forward);
        let third = fixture_page("https://third.test/", "third");
        app.page_loaded(&third.url, third.clone());
        assert_eq!(
            app.tab.browser_state.visited_urls(),
            ["https://first.test/", "https://third.test/"]
        );
        assert!(!app.tab.browser_state.can_go_forward());
    }

    #[test]
    fn newer_address_selection_remains_independent_and_switching_cancels_drag() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        app.begin_address_edit();
        app.press_address_at(2);
        app.drag_address_to(7);
        let selection = app.tab.chrome.address_selection(&app.tab.address);
        assert_eq!(selection, Some((2, 7)));
        app.new_tab();
        assert!(app.address_press.is_none());
        // The new tab focuses its own address with all of it selected.
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            Some((0, app.tab.address.len()))
        );
        app.switch_tab(first);
        assert_eq!(
            app.tab.chrome.address_selection(&app.tab.address),
            selection
        );
        app.insert_address_text("XYZ");
        assert_eq!(app.tab.address, "byXYZwelcome");
    }

    #[test]
    fn navigation_refreshes_source_and_both_devtools_views_without_closing_them() {
        let mut app = app();
        let first = fixture_page("https://first.test/", "first");
        app.page_loaded(&first.url, first.clone());
        app.show_page_source();
        app.show_elements();
        app.ensure_devtools_panel();
        app.tab
            .devtools_panel
            .as_mut()
            .unwrap()
            .set_tab(DockTab::Network);
        let second = browser::Page {
            url: "https://second.test/".into(),
            html: "<body><article>second</article></body>".into(),
            stylesheets: vec![],
            scripts: vec![],
            resources: Default::default(),
        };
        app.page_loaded(&second.url, second.clone());
        assert_eq!(app.tab.page_source.as_ref().unwrap().html, second.html);
        assert!(app.tab.elements.as_ref().unwrap().shows_element("article"));
        let panel = app.tab.devtools_panel.as_ref().unwrap();
        assert!(panel.shows_element("article"));
        assert_eq!(panel.tab(), DockTab::Network);
    }

    #[test]
    fn storage_tab_loads_on_selection_routes_focus_and_survives_navigation() {
        use crate::storage_panel::{
            StorageCategory, StorageCategorySnapshot, StorageOriginSnapshot, StorageRow,
            StorageState,
        };
        let mut app = app();
        let first = fixture_page("https://first.test/", "first");
        app.page_loaded(&first.url, first.clone());
        app.show_elements();
        app.select_dock_tab(DockTab::Storage);
        let panel = app.tab.elements.as_mut().unwrap();
        assert_eq!(panel.tab(), DockTab::Storage);
        // No page session ran, so Storage shows every category, no origins.
        assert_eq!(*panel.storage.snapshot(), StorageSnapshot::default());
        let mut pixmap = Pixmap::new(1000, 700).unwrap();
        panel.draw(&mut pixmap, 1.0, false, None, None, None);

        // Clicking the filter focuses it; typing never reaches the Console
        // prompt or the page, and Escape blurs it without closing the dock.
        app.cursor = app.tab.elements.as_ref().unwrap().storage.filter_center();
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert!(!app.tab.console_input.focused);
        assert!(app.storage_key(DevtoolsView::Dock, &Key::Character("ab")));
        assert!(app.storage_key(DevtoolsView::Dock, &Key::Named(NamedKey::Backspace)));
        assert!(app.storage_captures_key(DevtoolsView::Dock, &Key::Character("c")));
        let storage = &app.tab.elements.as_ref().unwrap().storage;
        assert_eq!(storage.filter(), "a");
        assert_eq!(app.tab.console_input.text(), "");
        assert!(app.storage_key(DevtoolsView::Dock, &Key::Named(NamedKey::Escape)));
        assert!(app.tab.elements.is_some());
        assert!(!app.storage_key(DevtoolsView::Dock, &Key::Character("c")));

        // The address field outranks a focused filter.
        app.tab.elements.as_mut().unwrap().storage.focus_filter();
        app.begin_address_edit();
        assert!(!app.storage_key(DevtoolsView::Dock, &Key::Character("c")));
        app.cancel_address_edit();

        // A double-click edits a row; saving performs the intent, and with
        // no live page the panel falls back to the default snapshot.
        let snapshot = StorageSnapshot {
            categories: vec![StorageCategorySnapshot {
                category: StorageCategory::LocalStorage,
                state: StorageState::Available,
                origins: vec![StorageOriginSnapshot {
                    origin: "https://first.test".into(),
                    state: StorageState::Available,
                    rows: vec![StorageRow::new("theme", "dark")],
                }],
            }],
        };
        let storage = &mut app.tab.elements.as_mut().unwrap().storage;
        storage.set_snapshot(snapshot);
        storage.select(StorageCategory::LocalStorage, Some("https://first.test"));
        let row = storage.row_center(0);
        assert!(app.storage_click(DevtoolsView::Dock, row));
        assert!(app.storage_click(DevtoolsView::Dock, row));
        assert!(app.tab.elements.as_ref().unwrap().storage.editing());
        assert!(app.storage_key(DevtoolsView::Dock, &Key::Character("!")));
        assert!(app.storage_key(DevtoolsView::Dock, &Key::Named(NamedKey::Enter)));
        let storage = &app.tab.elements.as_ref().unwrap().storage;
        assert!(!storage.editing());
        assert_eq!(*storage.snapshot(), StorageSnapshot::default());

        // A click on the page takes focus back from the Storage tab.
        app.tab.elements.as_mut().unwrap().storage.focus_filter();
        app.cursor = Some((20.0, toolbar::PAGE_TOP + 20.0));
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert!(!app.tab.elements.as_ref().unwrap().storage.has_focus());

        // The DevTools window keeps its own Storage tab across navigation.
        app.ensure_devtools_panel();
        app.tab
            .devtools_panel
            .as_mut()
            .unwrap()
            .set_tab(DockTab::Storage);
        app.refresh_storage();
        let second = fixture_page("https://second.test/", "second");
        app.page_loaded(&second.url, second.clone());
        for panel in [&app.tab.elements, &app.tab.devtools_panel] {
            let panel = panel.as_ref().unwrap();
            assert_eq!(panel.tab(), DockTab::Storage);
            assert_eq!(*panel.storage.snapshot(), StorageSnapshot::default());
        }
        // Leaving the tab drops Storage focus so keys reach other tabs.
        let panel = app.tab.elements.as_mut().unwrap();
        panel.storage.focus_filter();
        panel.set_tab(DockTab::Network);
        assert!(!panel.storage.has_focus());
        assert!(!app.storage_key(DevtoolsView::Dock, &Key::Character("c")));
    }
    #[test]
    fn completed_network_diagnostics_update_only_the_background_owner() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let owner = app.tab.id;
        app.tab.navigation_id = 8;
        app.new_tab();
        let selected = app.tab.id;
        let selected_log = app.tab.network_log.clone();
        let url = "https://background.test/";
        let start = Instant::now();
        let mut result = navigation(url, Ok(fixture_page(url, "background")));
        result.network_events = vec![
            NetworkEvent {
                request_id: 1,
                phase: NetworkPhase::Started,
                at: start,
                url: url.into(),
                status: None,
                from_cache: false,
                redirect_count: 0,
                redirect_target: None,
                method: None,
                request_headers: Vec::new(),
                response_headers: Vec::new(),
            },
            NetworkEvent {
                request_id: 1,
                phase: NetworkPhase::Completed,
                at: start + Duration::from_millis(12),
                url: url.into(),
                status: Some(200),
                from_cache: false,
                redirect_count: 0,
                redirect_target: None,
                method: None,
                request_headers: Vec::new(),
                response_headers: Vec::new(),
            },
        ];
        app.handle_user_event(UserEvent::Navigated {
            tab: owner,
            id: 8,
            navigation: result,
            behavior: NavigationBehavior::Auto,
        });
        assert_eq!(app.tab.id, selected);
        assert_eq!(app.tab.network_log, selected_log);
        let owner = app.tab_state(owner).unwrap();
        assert_eq!(owner.network_log.entries().len(), 1);
        assert_eq!(owner.network_log.entries()[0].url, url);
        assert_eq!(owner.network_log.entries()[0].duration_ms, 12);
    }
    fn animated_fixture(url: &str) -> browser::Page {
        browser::Page {
            url: url.into(),
            html: "<body><div id='spacer'></div><p>moving match</p></body>".into(),
            stylesheets: vec!["body, p { margin: 0 } @keyframes grow { from { height: 0px } to { height: 200px } } #spacer { animation: grow 2s linear forwards }".into()],
            scripts: vec![], resources: Default::default(),
        }
    }

    fn prepare_animation(app: &mut App, page: &browser::Page, clock: Instant) {
        app.page_loaded(&page.url, page.clone());
        app.open_find();
        app.tab.page_layout = Some(crate::content::PageLayout::new_at(
            page,
            320,
            50,
            Duration::ZERO,
        ));
        app.tab.animation_clock = Some(clock);
        app.tab.find.as_mut().unwrap().insert("moving");
        app.tab.scripts_evaluated = true;
    }

    #[test]
    fn tab_animation_clocks_and_find_geometry_stay_independent() {
        let mut app = app();
        let origin = Instant::now() - Duration::from_secs(1);
        prepare_animation(&mut app, &animated_fixture("https://first.test/"), origin);
        let first = app.tab.id;
        let document = app.tab.document_id;
        app.pump_animations_at(origin + Duration::from_millis(500));
        let first_y = app.tab.find.as_ref().unwrap().target().unwrap().y;
        assert!(first_y >= 50.0);
        assert_eq!(app.tab.find.as_ref().unwrap().count(), "1/1");
        app.new_tab();
        let second = app.tab.id;
        let second_clock = origin + Duration::from_millis(100);
        prepare_animation(
            &mut app,
            &animated_fixture("https://second.test/"),
            second_clock,
        );
        app.pump_animations_at(origin + Duration::from_millis(500));
        assert!(app.tab.find.as_ref().unwrap().target().unwrap().y < first_y);
        app.pump_animations_at(origin + Duration::from_millis(700));
        // Hidden tabs retain their layout until selected; they do not run extra frame work.
        assert_eq!(
            app.tab_state(first)
                .unwrap()
                .find
                .as_ref()
                .unwrap()
                .target()
                .unwrap()
                .y,
            first_y
        );
        assert_eq!(app.tab_state(first).unwrap().animation_clock, Some(origin));
        app.switch_tab(first);
        assert_eq!(app.tab.animation_clock, Some(origin));
        assert_eq!(app.tab.document_id, document);
        assert!(app.tab.scripts_evaluated);
        assert_eq!(app.tab.find.as_ref().unwrap().count(), "1/1");
        assert!(app.tab.find.as_ref().unwrap().target().unwrap().y > first_y);
        assert_eq!(
            app.tab_state(second).unwrap().animation_clock,
            Some(second_clock)
        );
    }

    #[test]
    fn animation_deadlines_and_background_reload_polling_share_the_earliest_wakeup() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut app = app();
        let now = Instant::now();
        prepare_animation(&mut app, &animated_fixture("https://animated.test/"), now);
        let animation = app.pump_animations_at(now).unwrap();
        assert_eq!(animation, now + ANIMATION_FRAME_INTERVAL);
        let completed = Arc::new(AtomicBool::new(false));
        let task = Arc::clone(&completed);
        let id = app.begin_loading();
        app.tab.reload_completion = Some((id, Box::new(move || task.load(Ordering::SeqCst))));
        let loading_frame = app.tab.loading_bar_frame.expect("load bar animates");
        assert_eq!(
            app.wakeup_deadline(now, Some(animation)),
            Some(animation.min(loading_frame))
        );
        // A future animation deadline must not delay the next Reload poll
        // or the address-bar load indicator.
        assert_eq!(
            app.wakeup_deadline(now, Some(now + Duration::from_millis(60))),
            Some((now + Duration::from_millis(40)).min(loading_frame))
        );
        let animated = app.tab.id;
        app.new_tab();
        assert_eq!(app.pump_animations_at(now), None);
        assert_eq!(
            app.wakeup_deadline(now, None),
            Some(now + Duration::from_millis(40))
        );
        completed.store(true, Ordering::SeqCst);
        app.poll_reloads();
        assert!(!app.tab_state(animated).unwrap().chrome.loading);
        assert!(app.tab_state(animated).unwrap().reload_completion.is_none());
        assert_eq!(app.wakeup_deadline(now, None), None);
        app.switch_tab(animated);
        assert_eq!(app.tab.animation_clock, Some(now));
    }

    #[test]
    fn background_navigation_resets_only_its_owners_animation_timeline() {
        let mut app = app();
        let now = Instant::now();
        prepare_animation(&mut app, &animated_fixture("https://first.test/"), now);
        let owner = app.tab.id;
        app.tab.navigation_id = 4;
        app.tab.next_animation_frame = Some(now + ANIMATION_FRAME_INTERVAL);
        app.new_tab();
        let active = app.tab.id;
        prepare_animation(&mut app, &animated_fixture("https://active.test/"), now);
        app.pump_animations_at(now);
        let frame = app.tab.next_animation_frame;
        let loaded = fixture_page("https://background.test/", "loaded");
        app.handle_user_event(UserEvent::Navigated {
            tab: owner,
            id: 4,
            navigation: navigation(&loaded.url, Ok(loaded.clone())),
            behavior: NavigationBehavior::Auto,
        });
        assert_eq!(app.tab.id, active);
        assert_eq!(app.tab.animation_clock, Some(now));
        assert_eq!(app.tab.next_animation_frame, frame);
        let background = app.tab_state(owner).unwrap();
        assert_eq!(background.loaded_page, Some(loaded));
        assert!(background.animation_clock.is_none());
        assert!(background.next_animation_frame.is_none());
        assert!(background.page_layout.is_none());
    }

    #[test]
    fn finished_animations_stop_frame_wakeups_and_resize_keeps_elapsed_time() {
        let mut app = app();
        let now = Instant::now();
        let page = animated_fixture("https://animated.test/");
        prepare_animation(&mut app, &page, now);
        app.pump_animations_at(now + Duration::from_millis(500));
        let y = app.tab.find.as_ref().unwrap().target().unwrap().y;
        // A resize/zoom rebuild uses the original document clock, not a new timeline.
        app.tab.page_layout = Some(crate::content::PageLayout::new_at(
            &page,
            180,
            40,
            Duration::from_millis(700),
        ));
        app.tab.next_animation_frame = None;
        app.pump_animations_at(now + Duration::from_millis(700));
        assert_eq!(app.tab.animation_clock, Some(now));
        assert!(app.tab.find.as_ref().unwrap().target().unwrap().y > y);
        assert_eq!(app.pump_animations_at(now + Duration::from_secs(3)), None);
        assert!(!app.tab.page_layout.as_ref().unwrap().is_animating());
        assert!(app.tab.next_animation_frame.is_none());
        assert_eq!(app.wakeup_deadline(now, None), None);
        assert_eq!(app.tab.find.as_ref().unwrap().count(), "1/1");
    }

    #[test]
    fn switching_tabs_preserves_their_own_rendered_svg_resources() {
        let mut app = app();
        let svg = |color| browser::Page {
            url: format!("https://{color}.test/"),
            html: format!(
                "<body><svg width='20' height='20' xmlns='http://www.w3.org/2000/svg'><rect width='20' height='20' fill='{color}'/></svg></body>"
            ),
            stylesheets: vec!["body { margin: 0 }".into()],
            scripts: vec![],
            resources: Default::default(),
        };
        let page = svg("red");
        app.page_loaded(&page.url, page.clone());
        app.tab.page_layout = Some(crate::content::PageLayout::new(&page, 80, 50));
        let first = app.tab.id;
        app.new_tab();
        let page = svg("blue");
        app.page_loaded(&page.url, page.clone());
        app.tab.page_layout = Some(crate::content::PageLayout::new(&page, 80, 50));
        let pixel = |app: &App| {
            let layout = app.tab.page_layout.as_ref().unwrap();
            let frame = crate::content::render_page(layout, 80, 50, 1.0, 0.0).unwrap();
            frame.pixel(5, 5).unwrap()
        };
        assert_eq!(
            pixel(&app),
            tiny_skia::PremultipliedColorU8::from_rgba(0, 0, 255, 255).unwrap()
        );
        app.switch_tab(first);
        assert_eq!(
            pixel(&app),
            tiny_skia::PremultipliedColorU8::from_rgba(255, 0, 0, 255).unwrap()
        );
    }
    #[test]
    fn shrinking_animation_clamps_scroll_without_changing_history_or_zoom() {
        let mut app = app();
        let now = Instant::now();
        let mut page = animated_fixture("https://shrinking.test/");
        page.stylesheets[0] =
            page.stylesheets[0].replace("2s linear forwards", "2s linear reverse forwards");
        prepare_animation(&mut app, &page, now);
        let history = app.tab.browser_state.clone();
        app.tab.scroll_y = 120.0;
        app.tab.page_zoom = 1.5;
        assert!(app.tab.page_layout.as_ref().unwrap().max_scroll() >= 120.0);
        assert_eq!(app.pump_animations_at(now + Duration::from_secs(3)), None);
        assert_eq!(app.tab.scroll_y, 0.0);
        assert_eq!(app.tab.page_zoom, 1.5);
        assert_eq!(app.tab.browser_state, history);
        assert_eq!(app.tab.find.as_ref().unwrap().count(), "1/1");
    }
    #[test]
    fn clear_cache_menu_preserves_tabs_pages_history_find_and_loading_state() {
        let mut app = app();
        app.ensure_welcome_loaded();
        let first = app.tab.id;
        let first_page = app.tab.loaded_page.clone();
        let first_history = app.tab.browser_state.clone();
        app.new_tab();
        let second = app.tab.id;
        app.open_find();
        app.tab.find.as_mut().unwrap().insert("Welcome");
        app.tab.scroll_y = 64.0;
        app.tab.page_zoom = 1.25;
        app.tab.chrome.loading = true;
        let history = app.tab.browser_state.clone();
        let page = app.tab.loaded_page.clone();
        app.context_menu = Some(ContextMenu::overflow(800.0, 600.0));
        app.cursor = Some(app.context_menu.unwrap().item_center(0));
        app.left_mouse_input(ElementState::Pressed);
        app.left_mouse_input(ElementState::Released);
        assert!(app.context_menu.is_none());
        assert_eq!(app.tabs.tab_count(), 2);
        assert_eq!(app.tab.id, second);
        assert_eq!(app.tab.loaded_page, page);
        assert_eq!(app.tab.browser_state, history);
        assert_eq!(app.tab.find.as_ref().unwrap().query, "Welcome");
        assert_eq!(app.tab.scroll_y, 64.0);
        assert_eq!(app.tab.page_zoom, 1.25);
        assert!(app.tab.chrome.loading);
        assert_eq!(app.tab_state(first).unwrap().loaded_page, first_page);
        assert_eq!(app.tab_state(first).unwrap().browser_state, first_history);
        // An unavailable loader must also leave all tab state untouched.
        app.loader = None;
        app.clear_cache();
        assert_eq!(app.tab.browser_state, history);
        assert_eq!(app.tab.id, second);
    }
}
