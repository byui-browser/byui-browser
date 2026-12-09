//! Bindings between JavaScript and DOM/platform APIs.
//!
//! **Owning team**: JS APIs (Web APIs) Team
//!
//! Window, Document, Element, Fetch, timers, events, and related APIs.
//! DOM mutations from JS must go through a controlled mutation interface
//! so style/layout invalidation stays correct.

#![forbid(unsafe_code)]

mod abort;
mod alert;
mod base64;
mod blob;
mod browsing_context;
mod console;
mod crypto;
mod cssom_interfaces;
mod custom_elements;
mod document;
mod document_cookie;
mod document_lifecycle;
mod document_properties;
mod dom_exception;
mod dom_interfaces;
mod dom_parser;
pub mod editing;
mod element;
mod event;
mod event_constructors;
mod event_handler;
mod event_interfaces;
mod fetch;
mod file_reader;
mod form_data;
mod geometry;
mod headers;
mod image_bitmap;
mod interfaces;
pub mod local_storage;
mod location;
mod message_channel;
mod node;
mod node_tree;
mod observers;
mod performance_timing;
mod range;
mod request;
mod response;
mod scroll;
mod selection;
mod selector;
pub mod session_storage;
mod style_sheets;
mod timer;
mod tree_walker;
mod url;
mod web_animations;
mod window;
mod window_extras;
mod window_misc;
mod xhr;

pub use alert::{AlertSink, alert, register_alert};
pub use console::{ConsoleSink, print, register_console, register_print};
pub use crypto::register_crypto;
pub use custom_elements::CustomElementRegistry;
pub use document::{
    Document, ScriptInsertionCallback, ScriptInsertionHook, get_element_by_id, register_document,
    register_document_on_window, register_document_with_location,
    register_shared_document_with_location,
};
pub use document_cookie::CookieStore;
pub use document_lifecycle::{DocumentLifecycle, DocumentReadyState, install_document_lifecycle};
pub use dom_exception::DomException;
pub use element::{Element, get_attribute};
pub use event::{
    ClickModifiers, abort_controller_constructor, add_event_listener, custom_event_constructor,
    dispatch_animation_event_live, dispatch_click, dispatch_click_at, dispatch_click_at_live,
    dispatch_click_at_live_with_modifiers, dispatch_event, event_constructor,
    hashchange_event_constructor, input_event_constructor, remove_event_listener,
    report_window_error,
};
pub use fetch::{
    FetchObserver, FetchRecord, fetch, register_fetch, register_fetch_with_document_policy,
    register_fetch_with_url, register_fetch_with_url_and_observer,
};
pub use location::{
    LocationNavigate, NavigationBehavior, register_location, register_location_with_navigation,
};
pub use node_tree::{ClientSize, NodeInput};
pub use scroll::ScrollAxis;
pub use selector::SelectorError;
pub use style_sheets::{OwnedStyleSheet, absolutize_css_urls, stylesheet_media_condition};
pub use timer::{MIN_INTERVAL_REPEAT, TimerId, TimerQueue};
pub use window::{
    ViewportSize, dispatch_window_beforeunload, dispatch_window_keydown, dispatch_window_keyup,
    dispatch_window_load, dispatch_window_resize, dispatch_window_scroll, dispatch_window_unload,
    register_window, register_window_with_document_policy, register_window_with_security_context,
    register_window_with_security_context_and_viewport, register_window_with_url,
    register_window_with_url_and_device_pixel_ratio,
    register_window_with_url_device_pixel_ratio_and_viewport, run_window_animation_frames,
    run_window_hashchange_events, run_window_messages, run_window_microtasks, run_window_timers,
    window_has_animation_frames, window_next_timer_delay,
};
