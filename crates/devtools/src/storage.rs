//! Typed snapshots and commands for the DevTools Storage panel.
//!
//! The model deliberately contains no browser or persistence dependencies.
//! A shell or browser adapter supplies snapshots and applies actions for the
//! currently inspected origin.

/// A storage area exposed by the Storage panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageKind {
    /// HTTP cookies scoped to the inspected origin.
    Cookies,
    /// Persistent key/value data scoped to the inspected origin.
    LocalStorage,
    /// Per-tab key/value data scoped to the inspected origin.
    SessionStorage,
    /// Structured databases scoped to the inspected origin.
    ///
    /// This model currently displays them as key/value rows; it does not
    /// represent database, object-store, or index hierarchy.
    IndexedDb,
    /// Named Cache API caches scoped to the inspected origin.
    ///
    /// This model currently displays them as key/value rows; it does not
    /// represent request/response metadata for each cached resource.
    CacheStorage,
}

/// Whether the browser adapter could read one storage area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageAvailability {
    /// The storage area was read successfully; `entries` contains its data.
    Available,
    /// This storage area is unsupported or inaccessible for the current origin.
    Unavailable(String),
    /// Reading this storage area failed; the value describes the failure.
    Error(String),
}

/// One key/value record or cookie in a storage snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageEntry {
    /// A record identified by its string key.
    ///
    /// IndexedDB and Cache Storage adapters should use this only as a textual
    /// summary until the model gains dedicated nested record types.
    KeyValue {
        /// Storage key.
        key: String,
        /// Stored value.
        value: String,
    },
    /// A cookie with its associated attributes.
    Cookie(CookieEntry),
}

/// Cookie data displayed by the Storage panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieEntry {
    /// Cookie name.
    pub name: String,
    /// Cookie value.
    pub value: String,
    /// Domain attribute, including a leading dot when present.
    pub domain: String,
    /// Path attribute.
    pub path: String,
    /// Expiration text as supplied by the browser adapter; `None` means a
    /// session cookie or an expiration the adapter could not determine.
    pub expires: Option<String>,
    /// Whether the cookie is inaccessible to page JavaScript.
    pub http_only: bool,
    /// Whether the cookie is restricted to secure transports.
    pub secure: bool,
    /// SameSite attribute text, or `None` when unspecified or unavailable.
    pub same_site: Option<String>,
}

/// The storage data for one origin and one storage category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageSnapshot {
    /// Serialized origin this snapshot belongs to.
    pub origin: String,
    /// Storage category represented by the snapshot.
    pub kind: StorageKind,
    /// Read status for the storage area.
    pub availability: StorageAvailability,
    /// Records returned by the adapter. Empty when unavailable or on error.
    pub entries: Vec<StorageEntry>,
}

impl StorageSnapshot {
    /// Creates a successfully read snapshot for `origin` and `kind`.
    pub fn available(
        origin: impl Into<String>,
        kind: StorageKind,
        entries: Vec<StorageEntry>,
    ) -> Self {
        Self {
            origin: origin.into(),
            kind,
            availability: StorageAvailability::Available,
            entries,
        }
    }

    /// Creates a snapshot for a storage area the adapter cannot access.
    pub fn unavailable(
        origin: impl Into<String>,
        kind: StorageKind,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            origin: origin.into(),
            kind,
            availability: StorageAvailability::Unavailable(reason.into()),
            entries: Vec::new(),
        }
    }

    /// Creates a snapshot for a storage read that failed.
    pub fn error(origin: impl Into<String>, kind: StorageKind, reason: impl Into<String>) -> Self {
        Self {
            origin: origin.into(),
            kind,
            availability: StorageAvailability::Error(reason.into()),
            entries: Vec::new(),
        }
    }
}

/// A requested operation for the browser adapter to apply to storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageAction {
    /// Re-read the selected storage area.
    Refresh,
    /// Add a key/value entry. For cookies, `key` is the cookie name.
    Add {
        /// New storage key or cookie name.
        key: String,
        /// Value to store.
        value: String,
    },
    /// Replace an existing key and value. For cookies, `old_key` is its name.
    Edit {
        /// Existing key or cookie name.
        old_key: String,
        /// Replacement key or cookie name.
        key: String,
        /// Replacement value.
        value: String,
    },
    /// Remove one key/value entry or cookie by key/name.
    Delete {
        /// Key or cookie name to remove.
        key: String,
    },
    /// Remove every entry from the selected storage area.
    Clear,
}

#[cfg(test)]
mod tests {
    use super::{
        CookieEntry, StorageAction, StorageAvailability, StorageEntry, StorageKind, StorageSnapshot,
    };

    #[test]
    fn available_snapshot_preserves_origin_kind_and_entries() {
        let snapshot = StorageSnapshot::available(
            "https://example.test",
            StorageKind::LocalStorage,
            vec![StorageEntry::KeyValue {
                key: "theme".into(),
                value: "dark".into(),
            }],
        );

        assert_eq!(snapshot.origin, "https://example.test");
        assert_eq!(snapshot.kind, StorageKind::LocalStorage);
        assert_eq!(snapshot.availability, StorageAvailability::Available);
        assert_eq!(
            snapshot.entries,
            [StorageEntry::KeyValue {
                key: "theme".into(),
                value: "dark".into(),
            }]
        );
    }

    #[test]
    fn unavailable_and_error_snapshots_keep_reason_without_entries() {
        let unavailable = StorageSnapshot::unavailable(
            "https://example.test",
            StorageKind::IndexedDb,
            "not supported",
        );
        assert_eq!(
            unavailable.availability,
            StorageAvailability::Unavailable("not supported".into())
        );
        assert!(unavailable.entries.is_empty());

        let error = StorageSnapshot::error(
            "https://example.test",
            StorageKind::CacheStorage,
            "permission denied",
        );
        assert_eq!(
            error.availability,
            StorageAvailability::Error("permission denied".into())
        );
        assert!(error.entries.is_empty());
    }

    #[test]
    fn cookie_entries_retain_security_attributes() {
        let entry = StorageEntry::Cookie(CookieEntry {
            name: "session".into(),
            value: "redacted-value".into(),
            domain: ".example.test".into(),
            path: "/".into(),
            expires: None,
            http_only: true,
            secure: true,
            same_site: Some("Strict".into()),
        });

        let snapshot = StorageSnapshot::available(
            "https://example.test",
            StorageKind::Cookies,
            vec![entry.clone()],
        );
        assert_eq!(snapshot.entries, [entry]);
    }

    #[test]
    fn actions_retain_edit_identity_and_values() {
        let edit = StorageAction::Edit {
            old_key: "old".into(),
            key: "new".into(),
            value: "value".into(),
        };
        assert_eq!(
            edit,
            StorageAction::Edit {
                old_key: "old".into(),
                key: "new".into(),
                value: "value".into(),
            }
        );
        assert_eq!(
            StorageAction::Delete { key: "new".into() },
            StorageAction::Delete { key: "new".into() }
        );
        assert_eq!(StorageAction::Refresh, StorageAction::Refresh);
        assert_eq!(StorageAction::Clear, StorageAction::Clear);
    }
}
