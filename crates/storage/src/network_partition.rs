//! Durable browser network-partition identities.
//!
//! The browser owns this mapping because a Fetch cache key must not derive its
//! stable identity from caller-controlled request state. `net` receives only
//! the opaque identifier returned by [`NetworkPartitionStore::partition_id`].

use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use crate::StorageError;

const FILE_NAME: &str = "network-partitions.v1";
const HEADER: &str = "BYUI-NP\t1";

/// A versioned browser-owned association between a profile, a top-level site,
/// and an opaque network-partition identifier.
///
/// The profile and site are retained only by storage so the browser can restore
/// the association after restart. Consumers such as Fetch caches use `id`
/// alone and must not parse it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkPartitionRecord {
    id: String,
    profile_namespace: String,
    top_level_site: String,
}

impl NetworkPartitionRecord {
    /// Version of the serialized record format understood by this build.
    pub const VERSION: u8 = 1;

    /// Returns the opaque identifier used by browser network state.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the browser profile namespace that owns this record.
    #[must_use]
    pub fn profile_namespace(&self) -> &str {
        &self.profile_namespace
    }

    /// Returns the serialized top-level site used to select this record.
    #[must_use]
    pub fn top_level_site(&self) -> &str {
        &self.top_level_site
    }
}

#[derive(Clone, Debug, Default)]
struct State {
    next_id: u64,
    records: Vec<NetworkPartitionRecord>,
}

/// Browser-owned storage for opaque network-partition identities.
///
/// [`Self::in_memory`] is appropriate for ephemeral browser sessions and
/// tests. [`Self::open`] restores mappings from a browser-owned directory.
/// Every mutation publishes a complete replacement record before it becomes
/// visible to later callers. This store deliberately persists partition
/// metadata only; HTTP response and preflight cache entries remain owned by
/// their respective cache implementations.
#[derive(Clone, Debug)]
pub struct NetworkPartitionStore {
    state: Arc<Mutex<State>>,
    path: Option<Arc<PathBuf>>,
}

impl NetworkPartitionStore {
    /// Creates an empty store whose identities last only for this process.
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                next_id: 1,
                records: Vec::new(),
            })),
            path: None,
        }
    }

    /// Opens or restores a store below a browser-owned `root` directory.
    ///
    /// A corrupt record is rejected rather than creating identities that could
    /// accidentally alias a different profile or top-level site.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, StorageError> {
        let root = root.as_ref();
        fs::create_dir_all(root)?;
        let path = root.join(FILE_NAME);
        let state = if path.exists() {
            decode(&fs::read(&path)?)?
        } else {
            State {
                next_id: 1,
                records: Vec::new(),
            }
        };
        Ok(Self {
            state: Arc::new(Mutex::new(state)),
            path: Some(Arc::new(path)),
        })
    }

    /// Returns the stable opaque identity for one profile and top-level site.
    ///
    /// If no record exists, this method allocates and persists one before
    /// returning it. Empty profile or site values are rejected because they
    /// would collapse unrelated browser state into one partition.
    pub fn partition_id(
        &self,
        profile_namespace: &str,
        top_level_site: &str,
    ) -> Result<String, StorageError> {
        if profile_namespace.is_empty() || top_level_site.is_empty() {
            return Err(StorageError::CorruptRecord(
                "network partition identity is empty".into(),
            ));
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(record) = state.records.iter().find(|record| {
            record.profile_namespace == profile_namespace && record.top_level_site == top_level_site
        }) {
            return Ok(record.id.clone());
        }
        let previous = state.clone();
        let id = format!("np-{}", state.next_id);
        state.next_id = state.next_id.checked_add(1).ok_or_else(|| {
            StorageError::CorruptRecord("network partition identifier overflow".into())
        })?;
        state.records.push(NetworkPartitionRecord {
            id: id.clone(),
            profile_namespace: profile_namespace.into(),
            top_level_site: top_level_site.into(),
        });
        if let Err(error) = self.persist(&state) {
            *state = previous;
            return Err(error);
        }
        Ok(id)
    }

    /// Removes one profile/site association and returns whether it existed.
    ///
    /// Subsequent selection allocates a fresh opaque identity, making prior
    /// response-cache and preflight-cache entries unreachable.
    pub fn clear_partition(
        &self,
        profile_namespace: &str,
        top_level_site: &str,
    ) -> Result<bool, StorageError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = state.clone();
        let before = state.records.len();
        state.records.retain(|record| {
            record.profile_namespace != profile_namespace || record.top_level_site != top_level_site
        });
        if before == state.records.len() {
            return Ok(false);
        }
        if let Err(error) = self.persist(&state) {
            *state = previous;
            return Err(error);
        }
        Ok(true)
    }

    /// Removes every association owned by `profile_namespace`.
    ///
    /// The returned count lets a browser profile-deletion flow report whether
    /// it removed network state without exposing stored site identities.
    pub fn clear_profile(&self, profile_namespace: &str) -> Result<usize, StorageError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = state.clone();
        let before = state.records.len();
        state
            .records
            .retain(|record| record.profile_namespace != profile_namespace);
        let removed = before - state.records.len();
        if removed == 0 {
            return Ok(0);
        }
        if let Err(error) = self.persist(&state) {
            *state = previous;
            return Err(error);
        }
        Ok(removed)
    }

    /// Returns a snapshot for browser-owned diagnostics and focused tests.
    ///
    /// Fetch consumers should use [`Self::partition_id`] instead of retaining
    /// record metadata.
    #[must_use]
    pub fn records(&self) -> Vec<NetworkPartitionRecord> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .records
            .clone()
    }

    fn persist(&self, state: &State) -> Result<(), StorageError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let temporary = path.with_extension("v1.tmp");
        let bytes = encode(state);
        let result = (|| -> Result<(), StorageError> {
            let mut file = File::create(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temporary, path.as_ref())?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}

fn encode(state: &State) -> Vec<u8> {
    let mut output = format!("{HEADER}\n").into_bytes();
    for record in &state.records {
        output.extend_from_slice(record.id.as_bytes());
        output.push(b'\t');
        output.extend_from_slice(hex(record.profile_namespace.as_bytes()).as_bytes());
        output.push(b'\t');
        output.extend_from_slice(hex(record.top_level_site.as_bytes()).as_bytes());
        output.push(b'\n');
    }
    output
}

fn decode(bytes: &[u8]) -> Result<State, StorageError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| StorageError::CorruptRecord("network partition record is not UTF-8".into()))?;
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err(StorageError::CorruptRecord(
            "unsupported network partition record version".into(),
        ));
    }
    let mut state = State {
        next_id: 1,
        records: Vec::new(),
    };
    for line in lines {
        let mut fields = line.split('\t');
        let (Some(id), Some(profile), Some(site), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(StorageError::CorruptRecord(
                "malformed network partition record".into(),
            ));
        };
        let sequence = id
            .strip_prefix("np-")
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| StorageError::CorruptRecord("invalid network partition id".into()))?;
        let record = NetworkPartitionRecord {
            id: id.into(),
            profile_namespace: String::from_utf8(unhex(profile)?).map_err(|_| {
                StorageError::CorruptRecord("network partition profile is not UTF-8".into())
            })?,
            top_level_site: String::from_utf8(unhex(site)?).map_err(|_| {
                StorageError::CorruptRecord("network partition site is not UTF-8".into())
            })?,
        };
        if record.profile_namespace.is_empty()
            || record.top_level_site.is_empty()
            || state.records.iter().any(|existing| {
                existing.profile_namespace == record.profile_namespace
                    && existing.top_level_site == record.top_level_site
            })
        {
            return Err(StorageError::CorruptRecord(
                "invalid network partition association".into(),
            ));
        }
        state.next_id = state.next_id.max(sequence.checked_add(1).ok_or_else(|| {
            StorageError::CorruptRecord("network partition identifier overflow".into())
        })?);
        state.records.push(record);
    }
    Ok(state)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    output
}

fn unhex(value: &str) -> Result<Vec<u8>, StorageError> {
    if !value.len().is_multiple_of(2) {
        return Err(StorageError::CorruptRecord(
            "invalid hexadecimal network partition field".into(),
        ));
    }
    (0..value.len())
        .step_by(2)
        .map(|index| {
            let pair = &value.as_bytes()[index..index + 2];
            let high = (pair[0] as char).to_digit(16);
            let low = (pair[1] as char).to_digit(16);
            high.zip(low)
                .map(|(high, low)| ((high << 4) | low) as u8)
                .ok_or_else(|| {
                    StorageError::CorruptRecord(
                        "invalid hexadecimal network partition field".into(),
                    )
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_directory(name: &str) -> PathBuf {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("byui-network-partition-{name}-{suffix}"))
    }

    #[test]
    fn persistent_identity_survives_reopen_and_is_opaque() {
        let root = test_directory("reopen");
        let first = NetworkPartitionStore::open(&root).unwrap();
        let id = first
            .partition_id("profile-a", "https://shell.test")
            .unwrap();
        assert!(!id.contains("shell.test"));
        drop(first);

        let second = NetworkPartitionStore::open(&root).unwrap();
        assert_eq!(
            second
                .partition_id("profile-a", "https://shell.test")
                .unwrap(),
            id
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn profiles_and_sites_are_isolated_and_clearing_is_selective() {
        let store = NetworkPartitionStore::in_memory();
        let first = store
            .partition_id("profile-a", "https://first.test")
            .unwrap();
        let second = store
            .partition_id("profile-a", "https://second.test")
            .unwrap();
        let other_profile = store
            .partition_id("profile-b", "https://first.test")
            .unwrap();
        assert_ne!(first, second);
        assert_ne!(first, other_profile);

        assert!(
            store
                .clear_partition("profile-a", "https://first.test")
                .unwrap()
        );
        assert_eq!(
            store
                .partition_id("profile-a", "https://second.test")
                .unwrap(),
            second
        );
        assert_eq!(
            store
                .partition_id("profile-b", "https://first.test")
                .unwrap(),
            other_profile
        );
        assert_ne!(
            store
                .partition_id("profile-a", "https://first.test")
                .unwrap(),
            first
        );
    }
}
