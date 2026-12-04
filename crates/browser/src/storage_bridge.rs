//! Typed DevTools access to storage owned by one live page session.

use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use common::ipc::StorageRequest;
use js::{Object, Realm, Value};
use security::permissions::{PermissionKind, PermissionPolicy, PermissionState};
use security::{CookieJar, Origin, RendererSecurityContext, SameSite};

use crate::PageSession;

/// Storage area presented by the browser's DevTools Storage panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageKind {
    /// HTTP cookies matching the active document origin.
    Cookies,
    /// Persistent key/value storage for the active document origin.
    LocalStorage,
    /// Page-session key/value storage for the active document.
    SessionStorage,
    /// IndexedDB is not implemented by the current browser runtime.
    IndexedDb,
    /// The JavaScript Cache API is not implemented by the current browser runtime.
    CacheStorage,
}

/// Result category for a storage snapshot or mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageAvailability {
    /// The area was inspected successfully, including when it has no entries.
    Available,
    /// The browser does not implement this storage area yet.
    Unavailable,
    /// The area could not be inspected or changed.
    Error(StorageBridgeError),
}

/// Safe error category returned by the DevTools storage bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageBridgeError {
    /// The active page's storage or cookie permission denied the operation.
    AccessDenied,
    /// The supplied key or cookie name was invalid.
    InvalidEntry,
    /// The browser-owned storage service was unavailable.
    BackendUnavailable,
}

/// One visible storage item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageEntry {
    /// A localStorage or sessionStorage key/value pair.
    KeyValue {
        /// Storage key.
        key: String,
        /// Stored value.
        value: String,
    },
    /// A cookie that applies to the active document's host, on any path.
    CookieEntry {
        /// Cookie name.
        name: String,
        /// Cookie value.
        value: String,
        /// Canonical host or domain the cookie is scoped to, without a
        /// leading dot.
        domain: String,
        /// URL path scope.
        path: String,
        /// Absolute expiry instant, or `None` for a session cookie.
        expires: Option<SystemTime>,
        /// Whether page scripts are denied access to the cookie.
        http_only: bool,
        /// Whether the cookie is limited to HTTPS requests.
        secure: bool,
        /// Cross-site restriction: `"Strict"`, `"Lax"`, or `"None"`.
        same_site: &'static str,
    },
}

/// Snapshot of one storage area belonging to the active page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageSnapshot {
    /// Serialized origin of the page session that owns this snapshot.
    pub origin: String,
    /// Storage category described by this snapshot.
    pub kind: StorageKind,
    /// Whether the snapshot is available, unsupported, or failed.
    pub availability: StorageAvailability,
    /// Entries visible for this page and storage category.
    pub entries: Vec<StorageEntry>,
}

/// Mutation requested for one active-page storage area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageAction {
    /// Re-read the selected area without changing it.
    Refresh,
    /// Add a key/value pair or cookie, replacing an item with the same key/name.
    Add {
        /// Storage key or cookie name.
        key: String,
        /// Storage value or cookie value.
        value: String,
    },
    /// Replace a key/value pair or cookie value.
    Edit {
        /// Existing storage key or cookie name.
        key: String,
        /// Replacement value.
        value: String,
    },
    /// Remove one key or cookie by name.
    Delete {
        /// Storage key or cookie name to remove.
        key: String,
    },
    /// Remove every item belonging to the active page's origin/session.
    Clear,
}

/// Origin and permission context retained by one live page session.
#[derive(Debug, Clone)]
pub(crate) struct PageStorageContext {
    origin: Origin,
    security_context: RendererSecurityContext,
    /// The browser session's cookie jar, shared with its request controllers.
    cookies: Arc<Mutex<CookieJar>>,
    /// The browser session's permission policy, which gates cookie access.
    permission_policy: Arc<RwLock<PermissionPolicy>>,
}

impl PageStorageContext {
    pub(crate) fn new(
        security_context: RendererSecurityContext,
        cookies: Arc<Mutex<CookieJar>>,
        permission_policy: Arc<RwLock<PermissionPolicy>>,
    ) -> Self {
        Self {
            origin: security_context.origin().clone(),
            security_context,
            cookies,
            permission_policy,
        }
    }

    fn snapshot(&self, realm: &Realm, kind: StorageKind) -> StorageSnapshot {
        let mut snapshot = StorageSnapshot {
            origin: self.origin.ascii_serialization(),
            kind,
            availability: StorageAvailability::Available,
            entries: Vec::new(),
        };
        let result = match kind {
            StorageKind::LocalStorage => self.key_value_entries(realm, "localStorage"),
            StorageKind::SessionStorage => self.key_value_entries(realm, "sessionStorage"),
            StorageKind::Cookies => self.cookie_entries(),
            StorageKind::IndexedDb | StorageKind::CacheStorage => {
                snapshot.availability = StorageAvailability::Unavailable;
                return snapshot;
            }
        };
        match result {
            Ok(entries) => snapshot.entries = entries,
            Err(error) => snapshot.availability = StorageAvailability::Error(error),
        }
        snapshot
    }

    fn key_value_entries(
        &self,
        realm: &Realm,
        global: &str,
    ) -> Result<Vec<StorageEntry>, StorageBridgeError> {
        self.authorize(StorageRequest::Length)?;
        let object = storage_object(realm, global)?;
        let length = match object
            .get_property("length")
            .map_err(|_| StorageBridgeError::BackendUnavailable)?
        {
            Some(Value::Number(length)) if length >= 0.0 => length as usize,
            _ => return Err(StorageBridgeError::BackendUnavailable),
        };
        let mut entries = Vec::with_capacity(length);
        for index in 0..length {
            let key = call_method(realm, &object, "key", &[Value::Number(index as f64)])?
                .and_then_string()?;
            let Some(key) = key else { continue };
            let value = call_method(realm, &object, "getItem", &[Value::String(key.clone())])?
                .and_then_string()?
                .unwrap_or_default();
            entries.push(StorageEntry::KeyValue { key, value });
        }
        entries.sort_by(|left, right| match (left, right) {
            (StorageEntry::KeyValue { key: a, .. }, StorageEntry::KeyValue { key: b, .. }) => {
                a.cmp(b)
            }
            _ => std::cmp::Ordering::Equal,
        });
        Ok(entries)
    }

    fn apply(&self, realm: &Realm, kind: StorageKind, action: StorageAction) -> StorageSnapshot {
        if matches!(action, StorageAction::Refresh) {
            return self.snapshot(realm, kind);
        }
        let result = match kind {
            StorageKind::LocalStorage | StorageKind::SessionStorage => {
                self.apply_key_value(realm, kind, action)
            }
            StorageKind::Cookies => self.apply_cookie(action),
            StorageKind::IndexedDb | StorageKind::CacheStorage => {
                let mut snapshot = self.snapshot(realm, kind);
                snapshot.availability = StorageAvailability::Unavailable;
                return snapshot;
            }
        };
        match result {
            Ok(()) => self.snapshot(realm, kind),
            Err(error) => StorageSnapshot {
                origin: self.origin.ascii_serialization(),
                kind,
                availability: StorageAvailability::Error(error),
                entries: Vec::new(),
            },
        }
    }

    fn apply_key_value(
        &self,
        realm: &Realm,
        kind: StorageKind,
        action: StorageAction,
    ) -> Result<(), StorageBridgeError> {
        let global = match kind {
            StorageKind::LocalStorage => "localStorage",
            StorageKind::SessionStorage => "sessionStorage",
            _ => return Err(StorageBridgeError::InvalidEntry),
        };
        let object = storage_object(realm, global)?;
        match action {
            StorageAction::Add { key, value } | StorageAction::Edit { key, value } => {
                self.authorize(StorageRequest::SetItem {
                    key: key.clone(),
                    value: value.clone(),
                })?;
                call_method(
                    realm,
                    &object,
                    "setItem",
                    &[Value::String(key), Value::String(value)],
                )?;
            }
            StorageAction::Delete { key } => {
                self.authorize(StorageRequest::RemoveItem { key: key.clone() })?;
                call_method(realm, &object, "removeItem", &[Value::String(key)])?;
            }
            StorageAction::Clear => {
                self.authorize(StorageRequest::Clear)?;
                call_method(realm, &object, "clear", &[])?;
            }
            StorageAction::Refresh => {}
        }
        Ok(())
    }

    fn cookie_entries(&self) -> Result<Vec<StorageEntry>, StorageBridgeError> {
        self.authorize_cookies()?;
        let jar = self.cookie_jar()?;
        Ok(jar
            .cookies_for_host(self.origin.host(), SystemTime::now())
            .into_iter()
            .map(|cookie| StorageEntry::CookieEntry {
                name: cookie.name().to_owned(),
                value: cookie.value().to_owned(),
                domain: cookie.domain().to_owned(),
                path: cookie.path().to_owned(),
                expires: cookie.expires_at(),
                http_only: cookie.http_only(),
                secure: cookie.secure(),
                same_site: match cookie.same_site() {
                    SameSite::Strict => "Strict",
                    SameSite::Lax => "Lax",
                    SameSite::None => "None",
                },
            })
            .collect())
    }

    fn apply_cookie(&self, action: StorageAction) -> Result<(), StorageBridgeError> {
        self.authorize_cookies()?;
        let mut jar = self.cookie_jar()?;
        match action {
            StorageAction::Add { key, value } | StorageAction::Edit { key, value } => {
                let url = net::Url::parse(&self.origin.ascii_serialization())
                    .map_err(|_| StorageBridgeError::InvalidEntry)?;
                jar.set_value_for_url(&url, &key, &value, SystemTime::now())
                    .map_err(|_| StorageBridgeError::InvalidEntry)
            }
            StorageAction::Delete { key } => {
                jar.remove_for_host(self.origin.host(), &key);
                Ok(())
            }
            StorageAction::Clear => {
                jar.clear_for_host(self.origin.host());
                Ok(())
            }
            StorageAction::Refresh => Ok(()),
        }
    }

    fn cookie_jar(&self) -> Result<std::sync::MutexGuard<'_, CookieJar>, StorageBridgeError> {
        self.cookies
            .lock()
            .map_err(|_| StorageBridgeError::BackendUnavailable)
    }

    /// Cookies are shown and changed only when the page's origin holds the
    /// cookie permission, the same gate page requests use.
    fn authorize_cookies(&self) -> Result<(), StorageBridgeError> {
        let granted = !self.origin.is_opaque()
            && self
                .permission_policy
                .read()
                .map_err(|_| StorageBridgeError::BackendUnavailable)?
                .check(&self.origin, PermissionKind::Cookies)
                == PermissionState::Granted;
        if granted {
            Ok(())
        } else {
            Err(StorageBridgeError::AccessDenied)
        }
    }

    fn authorize(&self, request: StorageRequest) -> Result<(), StorageBridgeError> {
        self.security_context
            .authorize_storage_request(&request, self.security_context.storage_key())
            .map(|_| ())
            .map_err(|_| StorageBridgeError::AccessDenied)
    }
}

impl PageSession {
    /// Reads one storage area bound to this page's origin and live document.
    pub fn storage_snapshot(&self, kind: StorageKind) -> StorageSnapshot {
        self.storage_context.snapshot(&self.realm, kind)
    }

    /// Applies one storage action only to this page's origin and live document,
    /// then returns the refreshed snapshot or a typed error state.
    pub fn apply_storage_action(
        &self,
        kind: StorageKind,
        action: StorageAction,
    ) -> StorageSnapshot {
        self.storage_context.apply(&self.realm, kind, action)
    }
}

fn storage_object(realm: &Realm, global: &str) -> Result<Object, StorageBridgeError> {
    match realm.registered_global_value(global) {
        Some(Value::Object(object)) => Ok(object),
        _ => Err(StorageBridgeError::BackendUnavailable),
    }
}

fn call_method(
    realm: &Realm,
    object: &Object,
    method: &str,
    arguments: &[Value],
) -> Result<Value, StorageBridgeError> {
    let Some(Value::Function(function)) = object.get(method) else {
        return Err(StorageBridgeError::BackendUnavailable);
    };
    realm
        .script_evaluator()
        .call_with_this(&function, Value::Object(object.clone()), arguments)
        .map_err(|_| StorageBridgeError::BackendUnavailable)
}

trait StringValue {
    fn and_then_string(self) -> Result<Option<String>, StorageBridgeError>;
}

impl StringValue for Value {
    fn and_then_string(self) -> Result<Option<String>, StorageBridgeError> {
        match self {
            Value::String(value) => Ok(Some(value)),
            Value::Null | Value::Undefined => Ok(None),
            _ => Err(StorageBridgeError::BackendUnavailable),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BrowserRuntime, Page, PageResources};
    use security::permissions::PermissionKind;
    use webapis::{AlertSink, ConsoleSink};

    struct NoopConsole;
    impl ConsoleSink for NoopConsole {
        fn log(&self, _message: &str) {}
    }

    struct NoopAlert;
    impl AlertSink for NoopAlert {
        fn alert(&self, _message: &str) {}
    }

    fn session(runtime: &BrowserRuntime, script: &str) -> PageSession {
        let page = Page {
            url: "https://storage.example/".into(),
            html: "<html><body></body></html>".into(),
            stylesheets: Vec::new(),
            scripts: vec![script.into()],
            resources: PageResources::default(),
        };
        runtime
            .open_page(
                &page,
                Arc::new(NoopConsole),
                Arc::new(NoopAlert),
                runtime.request_controller_with_observer(None, None),
                runtime.security_context_for_url(&page.url),
            )
            .expect("page session should open")
    }

    #[test]
    fn local_storage_bridge_reads_and_mutates_only_the_page_origin() {
        let runtime = BrowserRuntime::in_memory();
        let page = session(&runtime, "localStorage.setItem('page-key', 'page-value');");
        let snapshot = page.storage_snapshot(StorageKind::LocalStorage);
        assert_eq!(snapshot.origin, "https://storage.example");
        assert_eq!(snapshot.availability, StorageAvailability::Available);
        assert_eq!(
            snapshot.entries,
            vec![StorageEntry::KeyValue {
                key: "page-key".into(),
                value: "page-value".into()
            }]
        );

        let changed = page.apply_storage_action(
            StorageKind::LocalStorage,
            StorageAction::Edit {
                key: "page-key".into(),
                value: "updated".into(),
            },
        );
        assert_eq!(changed.availability, StorageAvailability::Available);
        assert_eq!(
            changed.entries,
            vec![StorageEntry::KeyValue {
                key: "page-key".into(),
                value: "updated".into()
            }]
        );
    }

    #[test]
    fn session_storage_is_owned_by_one_live_page_session() {
        let runtime = BrowserRuntime::in_memory();
        let first = session(&runtime, "sessionStorage.setItem('private', 'one');");
        let second = session(&runtime, "");
        assert_eq!(
            first
                .storage_snapshot(StorageKind::SessionStorage)
                .entries
                .len(),
            1
        );
        assert!(
            second
                .storage_snapshot(StorageKind::SessionStorage)
                .entries
                .is_empty()
        );
    }

    #[test]
    fn cookies_require_permission_and_mutations_remain_origin_scoped() {
        let runtime = BrowserRuntime::in_memory();
        let page = session(&runtime, "");
        assert_eq!(
            page.storage_snapshot(StorageKind::Cookies).availability,
            StorageAvailability::Error(StorageBridgeError::AccessDenied),
        );
        let origin = Origin::new("https", "storage.example", None);
        runtime.grant_permission(origin, PermissionKind::Cookies);
        let added = page.apply_storage_action(
            StorageKind::Cookies,
            StorageAction::Add {
                key: "session-id".into(),
                value: "abc".into(),
            },
        );
        assert_eq!(added.availability, StorageAvailability::Available);
        assert_eq!(added.entries.len(), 1);
        let deleted = page.apply_storage_action(
            StorageKind::Cookies,
            StorageAction::Delete {
                key: "session-id".into(),
            },
        );
        assert!(deleted.entries.is_empty());
    }

    #[test]
    fn indexed_db_and_cache_storage_are_typed_as_unavailable() {
        let runtime = BrowserRuntime::in_memory();
        let page = session(&runtime, "");
        for kind in [StorageKind::IndexedDb, StorageKind::CacheStorage] {
            let snapshot = page.storage_snapshot(kind);
            assert_eq!(snapshot.availability, StorageAvailability::Unavailable);
            assert!(snapshot.entries.is_empty());
        }
    }
}
