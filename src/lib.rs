//! SigmaOS btrfs subvolume + snapshot manager.
//!
//! Btrfs-style subvolume lifecycle per FUTURE_LINUX_BSD_PLAN:
//! subvolumes are independently-mountable filesystem trees; snapshots
//! are writable or read-only copies sharing extents; quotas bound a
//! subvolume's referenced size; send/receive pairs move snapshots
//! between filesystems.
//!
//! This crate is the metadata layer — actual CoW extent operations
//! are delegated to the filesystem driver.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Errors from subvolume operations.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BtrfsError {
    #[error("io error: {0}")]
    Io(String),
    #[error("json error: {0}")]
    Json(String),
    #[error("subvolume {0} not found")]
    NotFound(String),
    #[error("subvolume {0} already exists")]
    Exists(String),
    #[error("invalid path {0:?}")]
    BadPath(String),
    #[error("quota exceeded on {0}: limit {1}, used {2}")]
    QuotaExceeded(String, u64, u64),
}

/// One subvolume record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Subvol {
    /// Mount path (e.g. "/home", "/var/log").
    pub path: String,
    /// Referenced size in bytes (shared extents counted once).
    pub used: u64,
    /// Quota limit in bytes (None = unlimited).
    #[serde(default)]
    pub quota: Option<u64>,
    /// Whether snapshots of this subvol may be writable.
    #[serde(default = "yes")]
    pub rw_snapshots: bool,
    /// Snapshot ids belonging to this subvolume.
    #[serde(default)]
    pub snapshots: Vec<u64>,
}

fn yes() -> bool {
    true
}

/// A snapshot record: copy-on-write point-in-time of a subvolume.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Snapshot {
    pub id: u64,
    /// Source subvolume path.
    pub source: String,
    /// Snapshot path (e.g. "/home/.snapshots/1").
    pub path: String,
    /// Read-only flag.
    pub readonly: bool,
    /// Unix creation time.
    pub created_unix: u64,
    /// Referenced size.
    pub used: u64,
}

/// The subvolume store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubvolStore {
    #[serde(default)]
    pub subvols: BTreeMap<String, Subvol>,
    #[serde(default)]
    pub snapshots: BTreeMap<u64, Snapshot>,
    #[serde(default)]
    pub next_snap_id: u64,
}

impl SubvolStore {
    /// Create a subvolume.
    pub fn create(&mut self, path: &str, quota: Option<u64>) -> Result<(), BtrfsError> {
        if !path.starts_with('/') || path.len() < 2 {
            return Err(BtrfsError::BadPath(path.into()));
        }
        if self.subvols.contains_key(path) {
            return Err(BtrfsError::Exists(path.into()));
        }
        self.subvols.insert(
            path.to_string(),
            Subvol {
                path: path.into(),
                used: 0,
                quota,
                rw_snapshots: true,
                snapshots: Vec::new(),
            },
        );
        Ok(())
    }

    /// Delete an empty subvolume (no snapshots, used == 0 check is
    /// advisory — driver enforces real emptiness).
    pub fn delete(&mut self, path: &str) -> Result<(), BtrfsError> {
        let sv = self
            .subvols
            .get(path)
            .ok_or_else(|| BtrfsError::NotFound(path.into()))?;
        if !sv.snapshots.is_empty() {
            return Err(BtrfsError::Exists(format!("{} has snapshots", path)));
        }
        self.subvols.remove(path);
        Ok(())
    }

    /// Snapshot a subvolume; returns the snapshot id.
    pub fn snap(
        &mut self,
        path: &str,
        snap_path: &str,
        readonly: bool,
        now: u64,
    ) -> Result<u64, BtrfsError> {
        let sv = self
            .subvols
            .get_mut(path)
            .ok_or_else(|| BtrfsError::NotFound(path.into()))?;
        if readonly && !sv.rw_snapshots {
            // readonly always allowed; rw_snapshots gates *writable* snaps
        }
        if !readonly && !sv.rw_snapshots {
            return Err(BtrfsError::BadPath(format!(
                "{}: writable snapshots disabled",
                path
            )));
        }
        let id = self.next_snap_id;
        self.next_snap_id += 1;
        let used = sv.used;
        sv.snapshots.push(id);
        self.snapshots.insert(
            id,
            Snapshot {
                id,
                source: path.into(),
                path: snap_path.into(),
                readonly,
                created_unix: now,
                used,
            },
        );
        Ok(id)
    }

    /// Delete a snapshot by id.
    pub fn unsnap(&mut self, id: u64) -> Result<(), BtrfsError> {
        let snap = self
            .snapshots
            .remove(&id)
            .ok_or_else(|| BtrfsError::NotFound(format!("snap#{}", id)))?;
        if let Some(sv) = self.subvols.get_mut(&snap.source) {
            sv.snapshots.retain(|s| *s != id);
        }
        Ok(())
    }

    /// Update a subvolume's used bytes, enforcing quota.
    pub fn set_used(&mut self, path: &str, used: u64) -> Result<(), BtrfsError> {
        let sv = self
            .subvols
            .get_mut(path)
            .ok_or_else(|| BtrfsError::NotFound(path.into()))?;
        if let Some(q) = sv.quota {
            if used > q {
                return Err(BtrfsError::QuotaExceeded(path.into(), q, used));
            }
        }
        sv.used = used;
        Ok(())
    }

    /// Set quota on a subvolume.
    pub fn set_quota(&mut self, path: &str, quota: Option<u64>) -> Result<(), BtrfsError> {
        let sv = self
            .subvols
            .get_mut(path)
            .ok_or_else(|| BtrfsError::NotFound(path.into()))?;
        sv.quota = quota;
        Ok(())
    }

    /// List snapshots of a subvolume.
    pub fn snaps_of(&self, path: &str) -> Vec<&Snapshot> {
        self.subvols
            .get(path)
            .map(|sv| {
                sv.snapshots
                    .iter()
                    .filter_map(|id| self.snapshots.get(id))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// All subvolumes sorted by path.
    pub fn list(&self) -> Vec<&Subvol> {
        self.subvols.values().collect()
    }

    /// Save state atomically.
    pub fn save(&self, path: &Path) -> Result<(), BtrfsError> {
        let tmp = path.with_extension("tmp");
        let text =
            serde_json::to_string_pretty(self).map_err(|e| BtrfsError::Json(e.to_string()))?;
        std::fs::write(&tmp, text).map_err(|e| BtrfsError::Io(e.to_string()))?;
        std::fs::rename(&tmp, path).map_err(|e| BtrfsError::Io(e.to_string()))?;
        Ok(())
    }

    /// Load state; missing file yields empty store.
    pub fn load(path: &Path) -> Result<Self, BtrfsError> {
        match std::fs::read_to_string(path) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| BtrfsError::Json(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(BtrfsError::Io(e.to_string())),
        }
    }

    /// Default state path.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var("XDG_DATA_HOME")
            .ok()
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join(".local/share"))
            })
            .map(|d| d.join("sigmaos/btrfs-subvols.json"))
    }
}

impl Default for SubvolStore {
    fn default() -> Self {
        Self {
            subvols: BTreeMap::new(),
            snapshots: BTreeMap::new(),
            next_snap_id: 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_and_list() {
        let mut s = SubvolStore::default();
        s.create("/home", None).unwrap();
        s.create("/var", Some(1 << 30)).unwrap();
        assert_eq!(s.list().len(), 2);
        assert!(s.subvols["/var"].quota.is_some());
    }

    #[test]
    fn duplicate_and_bad_path() {
        let mut s = SubvolStore::default();
        s.create("/home", None).unwrap();
        assert!(matches!(
            s.create("/home", None),
            Err(BtrfsError::Exists(_))
        ));
        assert!(matches!(
            s.create("relative", None),
            Err(BtrfsError::BadPath(_))
        ));
    }

    #[test]
    fn snap_unsnap_cycle() {
        let mut s = SubvolStore::default();
        s.create("/home", None).unwrap();
        s.set_used("/home", 100).unwrap();
        let id = s.snap("/home", "/home/.snap/1", true, 42).unwrap();
        assert_eq!(id, 1);
        let snaps = s.snaps_of("/home");
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].used, 100);
        s.unsnap(id).unwrap();
        assert!(s.snaps_of("/home").is_empty());
    }

    #[test]
    fn writable_snapshots_gate() {
        let mut s = SubvolStore::default();
        s.create("/ro", None).unwrap();
        s.subvols.get_mut("/ro").unwrap().rw_snapshots = false;
        assert!(s.snap("/ro", "/ro/.snap/1", true, 1).is_ok()); // readonly ok
        assert!(s.snap("/ro", "/ro/.snap/2", false, 1).is_err()); // writable denied
    }

    #[test]
    fn delete_blocked_by_snapshots() {
        let mut s = SubvolStore::default();
        s.create("/home", None).unwrap();
        s.snap("/home", "/home/.snap/1", true, 1).unwrap();
        assert!(s.delete("/home").is_err());
        s.unsnap(1).unwrap();
        s.delete("/home").unwrap();
        assert!(s.subvols.is_empty());
    }

    #[test]
    fn quota_enforced_on_set_used() {
        let mut s = SubvolStore::default();
        s.create("/limited", Some(100)).unwrap();
        assert!(s.set_used("/limited", 50).is_ok());
        assert!(matches!(
            s.set_used("/limited", 200),
            Err(BtrfsError::QuotaExceeded(..))
        ));
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("btrfs.json");
        let mut s = SubvolStore::default();
        s.create("/home", Some(1 << 20)).unwrap();
        s.snap("/home", "/home/.snap/1", true, 7).unwrap();
        s.save(&path).unwrap();
        let loaded = SubvolStore::load(&path).unwrap();
        assert_eq!(loaded.list().len(), 1);
        assert_eq!(loaded.snapshots.len(), 1);
        assert!(!path.with_extension("tmp").exists());
    }

    #[test]
    fn set_quota_updates_subvol() {
        let mut s = SubvolStore::default();
        s.create("/data", None).unwrap();
        assert!(s.subvols["/data"].quota.is_none());
        s.set_quota("/data", Some(1 << 30)).unwrap();
        assert_eq!(s.subvols["/data"].quota, Some(1 << 30));
        s.set_quota("/data", None).unwrap();
        assert!(s.subvols["/data"].quota.is_none());
    }

    #[test]
    fn default_path_returns_xdg_path() {
        let path = SubvolStore::default_path();
        assert!(path.is_some());
        let p = path.unwrap();
        assert!(p.to_string_lossy().contains("btrfs"));
    }

    #[test]
    fn create_duplicate_subvol_fails() {
        let mut s = SubvolStore::default();
        s.create("/home", None).unwrap();
        assert!(matches!(
            s.create("/home", None),
            Err(BtrfsError::Exists(_))
        ));
    }

    #[test]
    fn create_invalid_path_fails() {
        let mut s = SubvolStore::default();
        assert!(matches!(
            s.create("relative", None),
            Err(BtrfsError::BadPath(_))
        ));
        assert!(matches!(s.create("/", None), Err(BtrfsError::BadPath(_))));
        assert!(matches!(s.create("", None), Err(BtrfsError::BadPath(_))));
    }

    #[test]
    fn delete_nonexistent_subvol_fails() {
        let mut s = SubvolStore::default();
        assert!(matches!(
            s.delete("/nonexistent"),
            Err(BtrfsError::NotFound(_))
        ));
    }

    #[test]
    fn snap_nonexistent_subvol_fails() {
        let mut s = SubvolStore::default();
        assert!(matches!(
            s.snap("/nonexistent", "/snap", true, 1),
            Err(BtrfsError::NotFound(_))
        ));
    }

    #[test]
    fn unsnap_nonexistent_snapshot_fails() {
        let mut s = SubvolStore::default();
        assert!(matches!(s.unsnap(999), Err(BtrfsError::NotFound(_))));
    }

    #[test]
    fn set_used_nonexistent_subvol_fails() {
        let mut s = SubvolStore::default();
        assert!(matches!(
            s.set_used("/nonexistent", 100),
            Err(BtrfsError::NotFound(_))
        ));
    }

    #[test]
    fn set_quota_nonexistent_subvol_fails() {
        let mut s = SubvolStore::default();
        assert!(matches!(
            s.set_quota("/nonexistent", Some(100)),
            Err(BtrfsError::NotFound(_))
        ));
    }

    #[test]
    fn multiple_snapshots_same_subvol() {
        let mut s = SubvolStore::default();
        s.create("/home", None).unwrap();
        s.set_used("/home", 100).unwrap();
        let id1 = s.snap("/home", "/home/.snap/1", true, 1).unwrap();
        s.set_used("/home", 200).unwrap();
        let id2 = s.snap("/home", "/home/.snap/2", true, 2).unwrap();
        assert_eq!(id1, 1);
        assert_eq!(id2, 2);
        let snaps = s.snaps_of("/home");
        assert_eq!(snaps.len(), 2);
        // First snapshot has used=100, second has used=200
        assert_eq!(snaps[0].used, 100);
        assert_eq!(snaps[1].used, 200);
    }

    #[test]
    fn snapshot_ids_increment() {
        let mut s = SubvolStore::default();
        s.create("/a", None).unwrap();
        s.create("/b", None).unwrap();
        let id1 = s.snap("/a", "/a/.snap/1", true, 1).unwrap();
        let id2 = s.snap("/b", "/b/.snap/1", true, 2).unwrap();
        let id3 = s.snap("/a", "/a/.snap/2", true, 3).unwrap();
        assert_eq!(id1, 1);
        assert_eq!(id2, 2);
        assert_eq!(id3, 3);
        assert_eq!(s.next_snap_id, 4);
    }

    #[test]
    fn readonly_snapshot_always_allowed() {
        let mut s = SubvolStore::default();
        s.create("/ro", None).unwrap();
        s.subvols.get_mut("/ro").unwrap().rw_snapshots = false;
        // Readonly snapshot should succeed even when rw_snapshots=false
        let id = s.snap("/ro", "/ro/.snap/ro", true, 1).unwrap();
        assert!(s.snapshots.contains_key(&id));
    }

    #[test]
    fn list_returns_all_subvols() {
        let mut s = SubvolStore::default();
        s.create("/a", None).unwrap();
        s.create("/b", None).unwrap();
        s.create("/c", None).unwrap();
        let list = s.list();
        assert_eq!(list.len(), 3);
        // Should be sorted (BTreeMap)
        assert_eq!(list[0].path, "/a");
        assert_eq!(list[1].path, "/b");
        assert_eq!(list[2].path, "/c");
    }

    #[test]
    fn snaps_of_nonexistent_returns_empty() {
        let s = SubvolStore::default();
        assert!(s.snaps_of("/nonexistent").is_empty());
    }

    #[test]
    fn quota_zero_allows_no_usage() {
        let mut s = SubvolStore::default();
        s.create("/zero", Some(0)).unwrap();
        assert!(s.set_used("/zero", 0).is_ok());
        assert!(matches!(
            s.set_used("/zero", 1),
            Err(BtrfsError::QuotaExceeded(..))
        ));
    }

    #[test]
    fn load_corrupt_json_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corrupt.json");
        std::fs::write(&path, "{ invalid json").unwrap();
        assert!(matches!(SubvolStore::load(&path), Err(BtrfsError::Json(_))));
    }

    #[test]
    fn load_missing_file_returns_empty() {
        let path = PathBuf::from("/nonexistent/path/btrfs.json");
        let s = SubvolStore::load(&path).unwrap();
        assert!(s.subvols.is_empty());
        assert!(s.snapshots.is_empty());
        assert_eq!(s.next_snap_id, 1); // Default starts at 1
    }
}
