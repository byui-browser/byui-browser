//! Adapter between the browser's active-page storage bridge
//! (`browser::StorageSnapshot` / `browser::StorageAction`) and the shell's
//! Storage panel view model (`crate::storage_panel`).
//!
//! The bridge only sees the page loaded in the active tab, so every category
//! lists at most one origin: the page's own. IndexedDB and Cache Storage are
//! not implemented by the browser runtime; they are always shown as
//! unavailable and never receive mutations.

use browser::{StorageAction, StorageAvailability, StorageBridgeError, StorageEntry, StorageKind};

use crate::storage_panel::{
    StorageActionIntent, StorageCategory, StorageCategorySnapshot, StorageClearScope,
    StorageOriginSnapshot, StorageRow, StorageSnapshot, StorageState,
};

/// Message shown for storage areas the browser runtime does not implement.
const UNAVAILABLE_MESSAGE: &str = "Not supported by this browser yet";

/// Every bridge storage area, in the order the shell reads them.
pub(crate) const ALL_KINDS: [StorageKind; 5] = [
    StorageKind::Cookies,
    StorageKind::LocalStorage,
    StorageKind::SessionStorage,
    StorageKind::IndexedDb,
    StorageKind::CacheStorage,
];

/// Key and value the shell collected from the user for an Add or Edit intent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StorageEdit {
    /// Storage key or cookie name.
    pub(crate) key: String,
    /// Storage value or cookie value.
    pub(crate) value: String,
}

/// Returns the bridge storage area shown as `category` in the panel.
pub(crate) const fn kind_for(category: StorageCategory) -> StorageKind {
    match category {
        StorageCategory::CacheStorage => StorageKind::CacheStorage,
        StorageCategory::Cookies => StorageKind::Cookies,
        StorageCategory::IndexedDb => StorageKind::IndexedDb,
        StorageCategory::LocalStorage => StorageKind::LocalStorage,
        StorageCategory::SessionStorage => StorageKind::SessionStorage,
    }
}

/// Returns the panel category that shows the bridge storage area `kind`.
pub(crate) const fn category_for(kind: StorageKind) -> StorageCategory {
    match kind {
        StorageKind::CacheStorage => StorageCategory::CacheStorage,
        StorageKind::Cookies => StorageCategory::Cookies,
        StorageKind::IndexedDb => StorageCategory::IndexedDb,
        StorageKind::LocalStorage => StorageCategory::LocalStorage,
        StorageKind::SessionStorage => StorageCategory::SessionStorage,
    }
}

/// Whether the bridge can change `kind`. IndexedDB and Cache Storage are
/// not implemented, so the shell never sends them mutations.
const fn is_mutable(kind: StorageKind) -> bool {
    !matches!(kind, StorageKind::IndexedDb | StorageKind::CacheStorage)
}

/// Returns the user-readable panel message for a bridge error.
pub(crate) fn error_message(error: StorageBridgeError) -> &'static str {
    match error {
        StorageBridgeError::AccessDenied => "Storage access is blocked for this site",
        StorageBridgeError::InvalidEntry => "The key or cookie name is not valid",
        StorageBridgeError::BackendUnavailable => "The browser's storage service is unavailable",
    }
}

/// Returns the origin an intent was made for, or `None` when it applies to
/// whatever page is loaded (refreshing everything or clearing a category).
pub(crate) fn intent_origin(intent: &StorageActionIntent) -> Option<&str> {
    match intent {
        StorageActionIntent::Refresh { origin, .. } => origin.as_deref(),
        StorageActionIntent::Add { origin, .. }
        | StorageActionIntent::Edit { origin, .. }
        | StorageActionIntent::Delete { origin, .. }
        | StorageActionIntent::Clear(StorageClearScope::Origin { origin, .. }) => Some(origin),
        StorageActionIntent::Clear(StorageClearScope::Category(_)) => None,
    }
}

/// Builds the panel snapshot from the bridge snapshots of the active page
/// (one per `browser::StorageKind`).
///
/// The result always holds all five categories in
/// [`StorageCategory::ALL`] order. A category missing from `snapshots` is
/// shown as available with no origins (or unavailable for IndexedDB and
/// Cache Storage); when a kind appears more than once, the last one wins.
pub(crate) fn panel_snapshot(snapshots: Vec<browser::StorageSnapshot>) -> StorageSnapshot {
    let mut by_category: [Option<browser::StorageSnapshot>; 5] = Default::default();
    for snapshot in snapshots {
        let category = category_for(snapshot.kind);
        if let Some(index) = StorageCategory::ALL.iter().position(|c| *c == category) {
            by_category[index] = Some(snapshot);
        }
    }
    let categories = StorageCategory::ALL
        .into_iter()
        .zip(by_category)
        .map(|(category, snapshot)| match snapshot {
            Some(snapshot) => category_snapshot(category, snapshot),
            None => StorageCategorySnapshot {
                category,
                state: if is_mutable(kind_for(category)) {
                    StorageState::Available
                } else {
                    StorageState::Unavailable(UNAVAILABLE_MESSAGE.to_owned())
                },
                origins: Vec::new(),
            },
        })
        .collect();
    StorageSnapshot { categories }
}

fn category_snapshot(
    category: StorageCategory,
    snapshot: browser::StorageSnapshot,
) -> StorageCategorySnapshot {
    let (state, origin) = match snapshot.availability {
        StorageAvailability::Unavailable => {
            return StorageCategorySnapshot {
                category,
                state: StorageState::Unavailable(UNAVAILABLE_MESSAGE.to_owned()),
                origins: Vec::new(),
            };
        }
        StorageAvailability::Available => (
            StorageState::Available,
            StorageOriginSnapshot {
                origin: snapshot.origin,
                state: StorageState::Available,
                rows: snapshot.entries.into_iter().map(row).collect(),
            },
        ),
        // The category works; only this origin's read failed.
        StorageAvailability::Error(error) => (
            StorageState::Available,
            StorageOriginSnapshot {
                origin: snapshot.origin,
                state: StorageState::Error(error_message(error).to_owned()),
                rows: Vec::new(),
            },
        ),
    };
    StorageCategorySnapshot {
        category,
        state,
        origins: vec![origin],
    }
}

/// Converts one bridge entry to a table row. Cookie expiry is shown as an
/// HTTP date in GMT, or `Session` for a cookie without one.
fn row(entry: StorageEntry) -> StorageRow {
    match entry {
        StorageEntry::KeyValue { key, value } => StorageRow::new(key, value),
        StorageEntry::CookieEntry {
            name,
            value,
            domain,
            path,
            expires,
            http_only,
            secure,
            same_site,
        } => StorageRow::cookie(
            name,
            value,
            domain,
            path,
            expires.map_or_else(|| "Session".to_owned(), httpdate::fmt_http_date),
            http_only,
            secure,
            same_site,
        ),
    }
}

/// Maps a panel intent to the bridge calls that perform it, in order. Add
/// and Edit need `edit`; without it they map to no calls. IndexedDB and
/// Cache Storage never receive mutations, only refreshes.
///
/// An Edit that renames the key adds the new key before deleting the old
/// one, so a rejected new key leaves the original entry in place.
pub(crate) fn bridge_actions(
    intent: &StorageActionIntent,
    edit: Option<StorageEdit>,
) -> Vec<(StorageKind, StorageAction)> {
    let (category, actions) = match (intent, edit) {
        (StorageActionIntent::Refresh { category, .. }, _) => {
            return match category {
                Some(category) => vec![(kind_for(*category), StorageAction::Refresh)],
                None => ALL_KINDS
                    .into_iter()
                    .map(|kind| (kind, StorageAction::Refresh))
                    .collect(),
            };
        }
        (StorageActionIntent::Add { category, .. }, Some(StorageEdit { key, value })) => {
            (*category, vec![StorageAction::Add { key, value }])
        }
        (StorageActionIntent::Edit { category, row, .. }, Some(StorageEdit { key, value })) => {
            if key == row.key {
                (*category, vec![StorageAction::Edit { key, value }])
            } else {
                (
                    *category,
                    vec![
                        StorageAction::Add { key, value },
                        StorageAction::Delete {
                            key: row.key.clone(),
                        },
                    ],
                )
            }
        }
        (StorageActionIntent::Add { .. } | StorageActionIntent::Edit { .. }, None) => {
            return Vec::new();
        }
        (StorageActionIntent::Delete { category, key, .. }, _) => {
            (*category, vec![StorageAction::Delete { key: key.clone() }])
        }
        (
            StorageActionIntent::Clear(
                StorageClearScope::Origin { category, .. } | StorageClearScope::Category(category),
            ),
            _,
        ) => (*category, vec![StorageAction::Clear]),
    };
    let kind = kind_for(category);
    if !is_mutable(kind) {
        return Vec::new();
    }
    actions.into_iter().map(|action| (kind, action)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://storage.example";

    fn bridge(
        kind: StorageKind,
        availability: StorageAvailability,
        entries: Vec<StorageEntry>,
    ) -> browser::StorageSnapshot {
        browser::StorageSnapshot {
            origin: ORIGIN.into(),
            kind,
            availability,
            entries,
        }
    }

    fn category(snapshot: &StorageSnapshot, category: StorageCategory) -> &StorageCategorySnapshot {
        snapshot
            .categories
            .iter()
            .find(|c| c.category == category)
            .expect("every category is present")
    }

    #[test]
    fn kinds_and_categories_map_one_to_one() {
        for category in StorageCategory::ALL {
            assert_eq!(category_for(kind_for(category)), category);
        }
        for kind in ALL_KINDS {
            assert_eq!(kind_for(category_for(kind)), kind);
        }
    }

    #[test]
    fn panel_snapshot_lists_all_categories_in_panel_order() {
        let snapshot = panel_snapshot(vec![bridge(
            StorageKind::LocalStorage,
            StorageAvailability::Available,
            Vec::new(),
        )]);
        let order: Vec<_> = snapshot.categories.iter().map(|c| c.category).collect();
        assert_eq!(order, StorageCategory::ALL);
        assert!(matches!(
            category(&snapshot, StorageCategory::IndexedDb).state,
            StorageState::Unavailable(_)
        ));
        assert_eq!(
            category(&snapshot, StorageCategory::Cookies).state,
            StorageState::Available
        );
    }

    #[test]
    fn available_snapshots_become_one_origin_with_rows() {
        let snapshot = panel_snapshot(vec![
            bridge(
                StorageKind::LocalStorage,
                StorageAvailability::Available,
                vec![StorageEntry::KeyValue {
                    key: "theme".into(),
                    value: "dark".into(),
                }],
            ),
            bridge(
                StorageKind::Cookies,
                StorageAvailability::Available,
                vec![
                    StorageEntry::CookieEntry {
                        name: "sid".into(),
                        value: "abc".into(),
                        domain: "storage.example".into(),
                        path: "/".into(),
                        expires: None,
                        http_only: true,
                        secure: true,
                        same_site: "Lax",
                    },
                    StorageEntry::CookieEntry {
                        name: "cart".into(),
                        value: "2".into(),
                        domain: "storage.example".into(),
                        path: "/shop".into(),
                        expires: Some(
                            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000),
                        ),
                        http_only: false,
                        secure: false,
                        same_site: "Strict",
                    },
                ],
            ),
        ]);
        let local = category(&snapshot, StorageCategory::LocalStorage);
        assert_eq!(local.state, StorageState::Available);
        assert_eq!(
            local.origins,
            vec![StorageOriginSnapshot {
                origin: ORIGIN.into(),
                state: StorageState::Available,
                rows: vec![StorageRow::new("theme", "dark")],
            }]
        );
        let cookies = category(&snapshot, StorageCategory::Cookies);
        assert_eq!(
            cookies.origins[0].rows,
            vec![
                StorageRow::cookie(
                    "sid",
                    "abc",
                    "storage.example",
                    "/",
                    "Session",
                    true,
                    true,
                    "Lax"
                ),
                StorageRow::cookie(
                    "cart",
                    "2",
                    "storage.example",
                    "/shop",
                    "Fri, 15 Jan 2027 08:00:00 GMT",
                    false,
                    false,
                    "Strict"
                ),
            ]
        );
    }

    #[test]
    fn unavailable_snapshots_have_no_origins() {
        let snapshot = panel_snapshot(vec![
            bridge(
                StorageKind::IndexedDb,
                StorageAvailability::Unavailable,
                Vec::new(),
            ),
            bridge(
                StorageKind::CacheStorage,
                StorageAvailability::Unavailable,
                Vec::new(),
            ),
        ]);
        for unsupported in [StorageCategory::IndexedDb, StorageCategory::CacheStorage] {
            let section = category(&snapshot, unsupported);
            assert_eq!(
                section.state,
                StorageState::Unavailable(UNAVAILABLE_MESSAGE.into())
            );
            assert!(section.origins.is_empty());
        }
    }

    #[test]
    fn errors_become_an_origin_error_with_a_readable_message() {
        let snapshot = panel_snapshot(vec![
            bridge(
                StorageKind::Cookies,
                StorageAvailability::Error(StorageBridgeError::AccessDenied),
                Vec::new(),
            ),
            bridge(
                StorageKind::SessionStorage,
                StorageAvailability::Error(StorageBridgeError::BackendUnavailable),
                Vec::new(),
            ),
        ]);
        let cookies = category(&snapshot, StorageCategory::Cookies);
        assert_eq!(cookies.state, StorageState::Available);
        assert_eq!(
            cookies.origins,
            vec![StorageOriginSnapshot {
                origin: ORIGIN.into(),
                state: StorageState::Error("Storage access is blocked for this site".into()),
                rows: Vec::new(),
            }]
        );
        let session = category(&snapshot, StorageCategory::SessionStorage);
        assert_eq!(
            session.origins[0].state,
            StorageState::Error(error_message(StorageBridgeError::BackendUnavailable).to_owned())
        );
        assert!(!error_message(StorageBridgeError::InvalidEntry).is_empty());
    }

    fn edit(key: &str, value: &str) -> Option<StorageEdit> {
        Some(StorageEdit {
            key: key.into(),
            value: value.into(),
        })
    }

    #[test]
    fn refresh_targets_one_category_or_every_kind() {
        assert_eq!(
            bridge_actions(
                &StorageActionIntent::Refresh {
                    category: Some(StorageCategory::SessionStorage),
                    origin: None,
                },
                None,
            ),
            vec![(StorageKind::SessionStorage, StorageAction::Refresh)]
        );
        let all = bridge_actions(
            &StorageActionIntent::Refresh {
                category: None,
                origin: None,
            },
            None,
        );
        assert_eq!(
            all,
            ALL_KINDS
                .into_iter()
                .map(|kind| (kind, StorageAction::Refresh))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn add_and_edit_need_the_collected_key_and_value() {
        let add = StorageActionIntent::Add {
            category: StorageCategory::LocalStorage,
            origin: ORIGIN.into(),
        };
        assert!(bridge_actions(&add, None).is_empty());
        assert_eq!(
            bridge_actions(&add, edit("k", "v")),
            vec![(
                StorageKind::LocalStorage,
                StorageAction::Add {
                    key: "k".into(),
                    value: "v".into()
                }
            )]
        );
        let same_key = StorageActionIntent::Edit {
            category: StorageCategory::Cookies,
            origin: ORIGIN.into(),
            row: StorageRow::new("sid", "old"),
        };
        assert!(bridge_actions(&same_key, None).is_empty());
        assert_eq!(
            bridge_actions(&same_key, edit("sid", "new")),
            vec![(
                StorageKind::Cookies,
                StorageAction::Edit {
                    key: "sid".into(),
                    value: "new".into()
                }
            )]
        );
    }

    #[test]
    fn edit_with_a_renamed_key_adds_the_new_key_then_deletes_the_old() {
        let intent = StorageActionIntent::Edit {
            category: StorageCategory::LocalStorage,
            origin: ORIGIN.into(),
            row: StorageRow::new("old", "value"),
        };
        assert_eq!(
            bridge_actions(&intent, edit("new", "value 2")),
            vec![
                (
                    StorageKind::LocalStorage,
                    StorageAction::Add {
                        key: "new".into(),
                        value: "value 2".into()
                    }
                ),
                (
                    StorageKind::LocalStorage,
                    StorageAction::Delete { key: "old".into() }
                ),
            ]
        );
    }

    #[test]
    fn delete_and_clear_map_to_the_selected_kind() {
        assert_eq!(
            bridge_actions(
                &StorageActionIntent::Delete {
                    category: StorageCategory::SessionStorage,
                    origin: ORIGIN.into(),
                    key: "k".into(),
                },
                None,
            ),
            vec![(
                StorageKind::SessionStorage,
                StorageAction::Delete { key: "k".into() }
            )]
        );
        for scope in [
            StorageClearScope::Origin {
                category: StorageCategory::Cookies,
                origin: ORIGIN.into(),
            },
            StorageClearScope::Category(StorageCategory::Cookies),
        ] {
            assert_eq!(
                bridge_actions(&StorageActionIntent::Clear(scope), None),
                vec![(StorageKind::Cookies, StorageAction::Clear)]
            );
        }
    }

    #[test]
    fn unsupported_kinds_never_receive_mutations() {
        for category in [StorageCategory::IndexedDb, StorageCategory::CacheStorage] {
            let intents = [
                StorageActionIntent::Add {
                    category,
                    origin: ORIGIN.into(),
                },
                StorageActionIntent::Edit {
                    category,
                    origin: ORIGIN.into(),
                    row: StorageRow::new("a", "b"),
                },
                StorageActionIntent::Delete {
                    category,
                    origin: ORIGIN.into(),
                    key: "a".into(),
                },
                StorageActionIntent::Clear(StorageClearScope::Category(category)),
                StorageActionIntent::Clear(StorageClearScope::Origin {
                    category,
                    origin: ORIGIN.into(),
                }),
            ];
            for intent in intents {
                assert!(bridge_actions(&intent, edit("a", "c")).is_empty());
            }
        }
    }

    #[test]
    fn intents_report_the_origin_they_target() {
        assert_eq!(
            intent_origin(&StorageActionIntent::Delete {
                category: StorageCategory::LocalStorage,
                origin: ORIGIN.into(),
                key: "k".into(),
            }),
            Some(ORIGIN)
        );
        assert_eq!(
            intent_origin(&StorageActionIntent::Clear(StorageClearScope::Category(
                StorageCategory::LocalStorage
            ))),
            None
        );
    }
}
