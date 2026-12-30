//! Multi-device sync, conflict center, and E2EE key/pairing operations exposed over UniFFI.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use skra_model::{ConflictId, DatabaseId, NodeId};
use skra_sync::{
    LocalFolderBackend, PairingPayload, SyncApproval, SyncEngine, SyncKey, SyncPolicy,
};

use crate::dto::{FfiConflictResolution, FfiPairingInfo, FfiSyncBlobMode, FfiSyncSummary};
use crate::error::{FfiError, FfiErrorCode};
use crate::fs_guard::resolve_canonical_path;
use crate::session::{SkraSession, to_json_string};

fn now_utc_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(0)
}

fn validate_sync_folder_paths(
    db_root: &Path,
    sync_dir: &Path,
    key_file: &Path,
) -> Result<(), FfiError> {
    let canon_db = resolve_canonical_path(db_root)?;
    let canon_sync = resolve_canonical_path(sync_dir)?;
    if canon_db.starts_with(&canon_sync) || canon_sync.starts_with(&canon_db) {
        return Err(FfiError::invalid_input(
            "sync_dir",
            "sync_dir_overlaps_live_database",
            "sync_dir must not overlap the live database directory",
        ));
    }

    let canon_key = resolve_canonical_path(key_file)?;
    if canon_key.starts_with(&canon_sync) {
        return Err(FfiError::invalid_input(
            "key_file_path",
            "key_file_inside_sync_dir",
            "key_file_path must not be stored inside sync_dir",
        ));
    }
    if let Some(parent) = key_file.parent().filter(|p| !p.as_os_str().is_empty()) {
        let canon_parent = resolve_canonical_path(parent)?;
        if canon_parent.starts_with(&canon_sync) {
            return Err(FfiError::invalid_input(
                "key_file_path",
                "key_file_inside_sync_dir",
                "key_file_path parent must not reside inside sync_dir",
            ));
        }
    }
    Ok(())
}

#[uniffi::export]
#[allow(clippy::needless_pass_by_value)]
impl SkraSession {
    /// Returns a read-only [`skra_model::SyncStatusSummary`] JSON snapshot for UI badges.
    ///
    /// # Errors
    /// Returns [`FfiError`] on SQLite query failure.
    pub fn sync_status_json(&self) -> Result<String, FfiError> {
        let summary = self.db.sync_status()?;
        to_json_string(&summary)
    }

    /// Lists preserved entries from `_skra_conflicts` (`only_open = true` excludes resolved items).
    ///
    /// # Errors
    /// Returns [`FfiError`] on SQLite query failure.
    pub fn list_conflicts_json(&self, only_open: bool) -> Result<String, FfiError> {
        let conflicts = self.db.list_conflicts(!only_open)?;
        to_json_string(&conflicts)
    }

    /// Resolves an open conflict by keeping the HLC winner or restoring the preserved loser,
    /// returning the updated [`skra_model::SyncStatusSummary`] JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] if `conflict_id` is invalid, missing, already resolved, or fails.
    pub fn resolve_conflict_json(
        &self,
        conflict_id: String,
        resolution: FfiConflictResolution,
    ) -> Result<String, FfiError> {
        let cid: ConflictId = conflict_id.trim().parse()?;
        self.db.resolve_conflict(cid, resolution.into_storage())?;
        let summary = self.db.sync_status()?;
        to_json_string(&summary)
    }

    /// Executes a bidirectional E2EE sync (`pull` then `push`) against a local sync folder
    /// (Syncthing-/rsync-/NAS-safe) and returns a coarse-grained [`FfiSyncSummary`].
    ///
    /// # Errors
    /// Returns [`FfiError`] on safety shield triggers, crypto errors, invalid paths, or I/O failures.
    pub fn sync_local_folder_json(
        &self,
        sync_dir: String,
        key_file_path: String,
        blob_mode: FfiSyncBlobMode,
        allow_mass_deletion: bool,
        allow_clock_skew: bool,
    ) -> Result<FfiSyncSummary, FfiError> {
        if sync_dir.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "sync_dir",
                "empty_path",
                "sync_dir cannot be empty",
            ));
        }
        if key_file_path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "key_file_path",
                "empty_path",
                "key_file_path cannot be empty",
            ));
        }

        let sync_path = crate::fs_guard::strip_trailing_separators(Path::new(&sync_dir));
        let key_path = crate::fs_guard::strip_trailing_separators(Path::new(&key_file_path));
        validate_sync_folder_paths(self.db.root_dir(), &sync_path, &key_path)?;

        let _sync_guard = self.sync_lock.lock().map_err(|_| {
            FfiError::coded(
                FfiErrorCode::DatabaseLocked,
                Vec::new(),
                "sync serialization lock poisoned",
            )
        })?;

        let (key, _insecure_perms) = SyncKey::read_from_file(&key_path)?;
        let backend = LocalFolderBackend::open(&sync_path)?;
        let policy = SyncPolicy {
            blob_mode: blob_mode.into_sync(),
            ..SyncPolicy::default()
        };
        let approval = SyncApproval {
            allow_mass_deletion,
            allow_clock_skew,
            allow_start_fresh_push: false,
        };

        let engine = SyncEngine::new(&self.db, key, &backend, policy);
        let report = engine.sync(approval)?;
        let status = self.db.sync_status()?;
        let status_json = to_json_string(&status)?;

        Ok(FfiSyncSummary {
            pushed_ops: report.ops_pushed,
            pulled_ops: report.ops_applied,
            conflicts_recorded: report.conflicts_recorded,
            snapshot_created: report.snapshot_created.is_some(),
            status_json,
        })
    }
}

/// Generates a fresh 256-bit E2EE [`SyncKey`] and writes it atomically (`O_EXCL`, mode `0600` on
/// Unix) to a brand-new file at `dest_path`.
///
/// # Errors
/// Returns [`FfiError`] if `dest_path` is empty, already exists, or cannot be written.
#[uniffi::export]
#[allow(clippy::needless_pass_by_value)]
pub fn generate_sync_key_file(dest_path: String) -> Result<(), FfiError> {
    if dest_path.trim().is_empty() {
        return Err(FfiError::invalid_input(
            "dest_path",
            "empty_path",
            "dest_path cannot be empty",
        ));
    }
    let key = SyncKey::generate();
    let clean_dest = crate::fs_guard::strip_trailing_separators(Path::new(&dest_path));
    key.write_to_new_file(&clean_dest)?;
    Ok(())
}

/// Encodes a checksummed `skra-pair-v1:...` device-pairing payload from `db_id` and `key_file_path`.
///
/// # Errors
/// Returns [`FfiError`] if `db_id` is invalid or `key_file_path` cannot be safely read.
#[uniffi::export]
#[allow(clippy::needless_pass_by_value)]
pub fn encode_pairing_payload_from_key_file(
    db_id: String,
    key_file_path: String,
) -> Result<FfiPairingInfo, FfiError> {
    if key_file_path.trim().is_empty() {
        return Err(FfiError::invalid_input(
            "key_file_path",
            "empty_path",
            "key_file_path cannot be empty",
        ));
    }
    let parsed_db_id: DatabaseId = db_id.trim().parse()?;
    let clean_key = crate::fs_guard::strip_trailing_separators(Path::new(&key_file_path));
    let (key, _insecure_perms) = SyncKey::read_from_file(&clean_key)?;
    let issuer = NodeId::new("skra-ffi").ok_or_else(|| {
        FfiError::invalid_input(
            "issuer_node_id",
            "invalid_node_id",
            "failed constructing issuer node id",
        )
    })?;
    let payload = PairingPayload {
        db_id: parsed_db_id,
        sync_key: key.clone(),
        issuer_node_id: issuer,
        created_at_ms: now_utc_ms(),
    };
    let key_b64 = key.to_base64();
    let encoded = payload.encode();
    Ok(FfiPairingInfo {
        db_id: parsed_db_id.to_string(),
        sync_key_hex_or_b64: (*key_b64).clone(),
        encoded_payload: (*encoded).clone(),
    })
}

/// Decodes and verifies a `skra-pair-v1:...` pairing payload, writes the extracted 256-bit key to
/// a brand-new file at `dest_key_file_path` (`O_EXCL`, `0600` on Unix), and returns the `db_id`.
///
/// # Errors
/// Returns [`FfiError`] if the pairing code fails checksum verification or the key file already exists.
#[uniffi::export]
#[allow(clippy::needless_pass_by_value)]
pub fn decode_pairing_payload_to_key_file(
    encoded: String,
    dest_key_file_path: String,
) -> Result<String, FfiError> {
    if dest_key_file_path.trim().is_empty() {
        return Err(FfiError::invalid_input(
            "dest_key_file_path",
            "empty_path",
            "dest_key_file_path cannot be empty",
        ));
    }
    let payload = PairingPayload::decode(&encoded)?;
    let clean_dest = crate::fs_guard::strip_trailing_separators(Path::new(&dest_key_file_path));
    payload.sync_key.write_to_new_file(&clean_dest)?;
    Ok(payload.db_id.to_string())
}
