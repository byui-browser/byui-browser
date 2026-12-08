//! Public-contract tests for `storage`.
//!
//! Run ignored tests with `cargo test -p storage -- --ignored` to see the backlog.

use std::sync::{Arc, RwLock};

use common::ipc::{StorageRequest, StorageResponse};
use security::{
    Origin, RendererSecurityContext, StorageAuthorizationError, StorageKey, StoragePermission,
    permissions::{PermissionKind, PermissionPolicy, PermissionState},
};
use storage::{LocalStorage, OriginStorage, StorageBackend, StorageError};

mod support;

use support::{
    context_for, other_origin, persistent_storage, primary_origin, quota_storage, storage_key_for,
    test_directory,
};

#[test]
fn public_api_round_trip() {
    let mut store = LocalStorage::new();
    store.set_item("theme", "dark");
    assert_eq!(store.get_item("theme"), Some("dark"));
}

#[test]
fn public_api_is_origin_scoped() {
    let first = storage_key_for(primary_origin());
    let second = storage_key_for(other_origin());
    let first_context = context_for(&first);
    let second_context = context_for(&second);
    let first = first_context.trusted_storage_key();
    let second = second_context.trusted_storage_key();
    let mut storage = OriginStorage::new();

    storage.set_item(&first, "theme", "dark");

    assert_eq!(storage.get_item(&first, "theme"), Some("dark"));
    assert_eq!(storage.get_item(&second, "theme"), None);
}

#[test]
fn public_api_covers_key_lifecycle_and_key_names() {
    let key = storage_key_for(primary_origin());
    let context = context_for(&key);
    let key = context.trusted_storage_key();
    let mut storage = OriginStorage::new();

    storage.set_item(&key, "theme", "dark");
    storage.set_item(&key, "language", "en");
    assert_eq!(storage.get_item(&key, "theme"), Some("dark"));
    assert_eq!(storage.len(&key), 2);

    let mut keys = StorageBackend::keys(&mut storage, &key).unwrap();
    keys.sort();
    assert_eq!(keys, vec!["language", "theme"]);

    assert_eq!(storage.remove_item(&key, "theme"), Some("dark".into()));
    assert_eq!(storage.get_item(&key, "theme"), None);
    assert_eq!(storage.len(&key), 1);

    storage.clear(&key);
    assert!(storage.is_empty(&key));
    assert!(StorageBackend::keys(&mut storage, &key).unwrap().is_empty());
}

#[test]
fn public_contract_preserves_quota_error_category() {
    let path = test_directory("contract-quota");
    let key = storage_key_for(primary_origin());
    let context = context_for(&key);
    let key = context.trusted_storage_key();
    let mut storage = quota_storage(&path);

    let error = storage.write_item(&key, "long", "value").unwrap_err();
    assert!(matches!(error, StorageError::QuotaExceeded { .. }));
    assert_eq!(
        StorageResponse::from(error),
        StorageResponse::Error(common::ipc::StorageError::QuotaExceeded)
    );
}

#[test]
fn permission_policy_contract_fails_closed_after_revocation() {
    let origin = primary_origin();
    let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
    let context = RendererSecurityContext::new(origin.clone(), StoragePermission::Denied)
        .with_permission_policy(Arc::clone(&policy));

    assert_eq!(
        context.permission_state(PermissionKind::Storage),
        PermissionState::Denied
    );
    policy
        .write()
        .unwrap()
        .grant(origin.clone(), PermissionKind::Storage);
    assert!(context.can_read_storage());

    policy
        .write()
        .unwrap()
        .deny(origin.clone(), PermissionKind::Storage);
    assert!(!context.can_read_storage());
    assert_eq!(
        context.authorize_storage_request(
            &StorageRequest::GetItem {
                key: "theme".into()
            },
            context.storage_key(),
        ),
        Err(StorageAuthorizationError::PermissionDenied)
    );
}

#[test]
fn values_survive_reopen() {
    let path = test_directory("reopen");
    let key = storage_key_for(primary_origin());
    let context = context_for(&key);
    let key = context.trusted_storage_key();

    {
        let mut store = persistent_storage(&path);
        store.write_item(&key, "token", "abc").unwrap();
    }

    let mut reopened = persistent_storage(&path);
    assert_eq!(
        reopened.read_item(&key, "token").unwrap(),
        Some("abc".into())
    );
}

#[test]
fn browser_restart_preserves_and_updates_origin_storage() {
    let path = test_directory("browser-restart");
    let key = storage_key_for(primary_origin());
    let context = context_for(&key);
    let key = context.trusted_storage_key();

    // The first backend represents the browser before shutdown.
    {
        let mut browser_storage = persistent_storage(&path);
        browser_storage.write_item(&key, "theme", "dark").unwrap();
        browser_storage
            .write_item(&key, "temporary", "remove-me")
            .unwrap();
        assert_eq!(
            browser_storage.remove_item(&key, "temporary").unwrap(),
            Some("remove-me".into())
        );
    }

    // Reopening the browser-owned root represents a browser restart.
    let mut restarted_storage = persistent_storage(&path);
    assert_eq!(
        restarted_storage.read_item(&key, "theme").unwrap(),
        Some("dark".into())
    );
    assert_eq!(
        restarted_storage.read_item(&key, "temporary").unwrap(),
        None
    );

    restarted_storage.clear(&key).unwrap();
    drop(restarted_storage);

    let mut reopened_after_clear = persistent_storage(&path);
    assert_eq!(reopened_after_clear.read_item(&key, "theme").unwrap(), None);
}

#[test]
fn persistent_storage_is_origin_scoped() {
    let path = test_directory("isolation");
    let first = storage_key_for(primary_origin());
    let second = storage_key_for(other_origin());
    let first_context = context_for(&first);
    let second_context = context_for(&second);
    let first = first_context.trusted_storage_key();
    let second = second_context.trusted_storage_key();
    let mut store = persistent_storage(&path);

    store.write_item(&first, "token", "first").unwrap();
    store.write_item(&second, "token", "second").unwrap();
    drop(store);

    let mut reopened = persistent_storage(&path);
    assert_eq!(
        reopened.read_item(&first, "token").unwrap(),
        Some("first".into())
    );
    assert_eq!(
        reopened.read_item(&second, "token").unwrap(),
        Some("second".into())
    );
}

#[test]
fn different_schemes_cannot_share_storage() {
    let https = StorageKey::new(Origin::with_port("https", "example.com", 443));
    let http = StorageKey::new(Origin::with_port("http", "example.com", 80));
    let https_context = context_for(&https);
    let http_context = context_for(&http);
    let https = https_context.trusted_storage_key();
    let http = http_context.trusted_storage_key();
    let mut storage = OriginStorage::new();

    storage.set_item(&https, "theme", "dark");

    assert_eq!(storage.get_item(&https, "theme"), Some("dark"));
    assert_eq!(storage.get_item(&http, "theme"), None);
}

#[test]
fn different_ports_cannot_share_storage() {
    let standard_port = StorageKey::new(Origin::with_port("https", "example.com", 443));
    let alternate_port = StorageKey::new(Origin::with_port("https", "example.com", 8443));
    let standard_context = context_for(&standard_port);
    let alternate_context = context_for(&alternate_port);
    let standard_port = standard_context.trusted_storage_key();
    let alternate_port = alternate_context.trusted_storage_key();
    let mut storage = OriginStorage::new();

    storage.set_item(&standard_port, "theme", "dark");

    assert_eq!(storage.get_item(&standard_port, "theme"), Some("dark"));
    assert_eq!(storage.get_item(&alternate_port, "theme"), None);
}

#[test]
fn same_origin_pages_share_storage() {
    let first = StorageKey::new(Origin::with_port("https", "example.com", 443));
    let second = StorageKey::new(Origin::with_port("https", "example.com", 443));
    let first_context = context_for(&first);
    let second_context = context_for(&second);
    let first = first_context.trusted_storage_key();
    let second = second_context.trusted_storage_key();
    let mut storage = OriginStorage::new();

    storage.set_item(&first, "theme", "dark");

    assert_eq!(storage.get_item(&first, "theme"), Some("dark"));
    assert_eq!(storage.get_item(&second, "theme"), Some("dark"));
}
