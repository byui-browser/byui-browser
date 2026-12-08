//! Document lifecycle state that the browser drives while loading a page:
//! `document.readyState`, `document.currentScript`, and the lifecycle events
//! `readystatechange`, `DOMContentLoaded`, `pageshow`, and script element
//! `load`/`error`.
//!
//! The browser owns the transitions; scripts can only read the state. Call
//! [`install_document_lifecycle`] once after the document is registered in a
//! realm, then drive the returned [`DocumentLifecycle`] from the page's event
//! loop thread.

use std::sync::{Arc, Mutex, PoisonError};

use html::NodeID;
use js::{JsError, JsResult, Object, Value};

use crate::document::Document;
use crate::event::{dispatch_event_at, event_object};

/// The values of `document.readyState`, in the order a page moves through
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DocumentReadyState {
    /// The document is still being parsed and its blocking scripts run.
    Loading,
    /// Parsing and deferred scripts finished; `DOMContentLoaded` fires next.
    Interactive,
    /// The document and the resources that delay its `load` event finished.
    Complete,
}

impl DocumentReadyState {
    /// The string scripts read from `document.readyState`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Interactive => "interactive",
            Self::Complete => "complete",
        }
    }
}

struct LifecycleState {
    ready_state: DocumentReadyState,
    current_script: Option<Object>,
}

/// Browser-side handle to one document's lifecycle state.
///
/// Clones share the same state. All methods that dispatch events run page
/// listeners, so call them from the page's event-loop thread without holding
/// the document lock.
#[derive(Clone)]
pub struct DocumentLifecycle {
    document: Arc<Mutex<Document>>,
    document_object: Object,
    state: Arc<Mutex<LifecycleState>>,
}

impl std::fmt::Debug for DocumentLifecycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocumentLifecycle")
            .field("ready_state", &self.ready_state())
            .finish_non_exhaustive()
    }
}

/// Installs read-only `document.readyState` (initially `"loading"`) and
/// `document.currentScript` (initially `null`) on the script-visible
/// `document` of `document`, and returns the handle the browser uses to
/// change them.
///
/// Fails when `document` has not been registered in a realm yet, for example
/// with [`crate::register_shared_document_with_location`].
pub fn install_document_lifecycle(document: &Arc<Mutex<Document>>) -> JsResult<DocumentLifecycle> {
    let bindings = document
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .script_bindings()
        .ok_or_else(|| JsError::runtime("document is not registered in a realm"))?;
    let state = Arc::new(Mutex::new(LifecycleState {
        ready_state: DocumentReadyState::Loading,
        current_script: None,
    }));
    let ready_state = Arc::clone(&state);
    bindings.document.define_accessor(
        "readyState",
        Arc::new(move || {
            Ok(Value::String(
                ready_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .ready_state
                    .as_str()
                    .into(),
            ))
        }),
        None,
    );
    let current_script = Arc::clone(&state);
    bindings.document.define_accessor(
        "currentScript",
        Arc::new(move || {
            Ok(current_script
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .current_script
                .clone()
                .map_or(Value::Null, Value::Object))
        }),
        None,
    );
    Ok(DocumentLifecycle {
        document: Arc::clone(document),
        document_object: bindings.document,
        state,
    })
}

impl DocumentLifecycle {
    /// The current `document.readyState`.
    pub fn ready_state(&self) -> DocumentReadyState {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ready_state
    }

    /// Moves `document.readyState` to `ready_state` and fires a non-bubbling
    /// `readystatechange` event at the document when the value changed.
    pub fn set_ready_state(&self, ready_state: DocumentReadyState) -> JsResult<()> {
        let changed = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let changed = state.ready_state != ready_state;
            state.ready_state = ready_state;
            changed
        };
        if changed {
            self.dispatch_at(None, &self.document_object, "readystatechange", false)?;
        }
        Ok(())
    }

    /// The element `document.currentScript` returns, if any.
    pub fn current_script(&self) -> Option<Object> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current_script
            .clone()
    }

    /// Sets the element `document.currentScript` returns while a `<script>`
    /// runs, and returns the previous value so nested executions (a script
    /// inserting an inline script) can restore it afterwards. Pass `None`
    /// once no script element is executing.
    pub fn set_current_script(&self, script: Option<Object>) -> Option<Object> {
        std::mem::replace(
            &mut self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .current_script,
            script,
        )
    }

    /// Returns the script wrapper for `node`, creating and caching it when
    /// scripts have not seen the element yet, or `None` when `node` is not an
    /// element.
    pub fn element_object(&self, node: NodeID) -> JsResult<Option<Object>> {
        match crate::element::wrap_element(&self.document, node)? {
            Value::Object(object) => Ok(Some(object)),
            _ => Ok(None),
        }
    }

    /// Fires `DOMContentLoaded` at the document. The event bubbles, so
    /// `window` listeners run after document listeners, with `event.target`
    /// still the document.
    pub fn dispatch_dom_content_loaded(&self, window: &Object) -> JsResult<()> {
        let event = event_object("DOMContentLoaded".into(), true, false);
        let snapshot = self.snapshot();
        dispatch_event_at(
            &snapshot,
            None,
            &self.document_object,
            &[Value::Object(event.clone())],
        )?;
        if matches!(event.get("__stopPropagation"), Some(Value::Boolean(true))) {
            return Ok(());
        }
        self.dispatch_at_window(window, event)
    }

    /// Fires the non-bubbling `pageshow` event at `window` with
    /// `persisted` set to `false` (this browser has no back/forward cache).
    /// Like `load`, its target is the document.
    pub fn dispatch_pageshow(&self, window: &Object) -> JsResult<()> {
        let event = event_object("pageshow".into(), false, false);
        event.set("persisted", Value::Boolean(false));
        self.dispatch_at_window(window, event)
    }

    /// Fires a simple non-bubbling, non-cancelable event named `event_type`
    /// (such as `load` or `error`) at the element `element`, whose node is
    /// `node`. Listeners added with `addEventListener` run, and so does a
    /// function stored as the element's `on<event_type>` data property when
    /// no `on<event_type>` accessor is installed for it.
    pub fn dispatch_element_event(
        &self,
        element: &Object,
        node: NodeID,
        event_type: &str,
    ) -> JsResult<()> {
        let event = self.dispatch_at(Some(node), element, event_type, false)?;
        let handler_name = format!("on{event_type}");
        if let Some(Value::Function(handler)) = element.get_own(&handler_name) {
            event.set("currentTarget", Value::Object(element.clone()));
            event.set("eventPhase", Value::Number(2.0));
            let evaluator = self
                .document
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .event_evaluator
                .clone();
            let this = Value::Object(element.clone());
            let arguments = [Value::Object(event.clone())];
            let result = match evaluator {
                Some(evaluator) => evaluator.call_with_this_reentrant(&handler, this, &arguments),
                None => handler.call_with_this(this, &arguments),
            };
            event.set("eventPhase", Value::Number(0.0));
            event.set("currentTarget", Value::Null);
            if let Err(error) = result {
                log::warn!("{handler_name} handler threw: {error}");
            }
        }
        Ok(())
    }

    fn snapshot(&self) -> Document {
        self.document
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn dispatch_at(
        &self,
        node: Option<NodeID>,
        target: &Object,
        event_type: &str,
        bubbles: bool,
    ) -> JsResult<Object> {
        let event = event_object(event_type.into(), bubbles, false);
        let snapshot = self.snapshot();
        dispatch_event_at(&snapshot, node, target, &[Value::Object(event.clone())])?;
        Ok(event)
    }

    /// Runs `window` listeners for `event`, keeping the document as its
    /// target, through the Window's target-preserving dispatcher.
    fn dispatch_at_window(&self, window: &Object, event: Object) -> JsResult<()> {
        event.set("target", Value::Object(self.document_object.clone()));
        let Some(Value::Function(dispatch)) = window.get("__dispatchKeydownAtWindow") else {
            return Err(JsError::runtime("window event dispatcher is not installed"));
        };
        dispatch.call(&[Value::Object(event)])?;
        Ok(())
    }
}
