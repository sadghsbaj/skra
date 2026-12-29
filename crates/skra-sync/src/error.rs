//! Typed errors, sync safety policies, blob sync modes, and user shield approvals for `skra-sync`.

use serde::{Deserialize, Serialize};
use skra_model::{DatabaseId, ModelError, SyncShieldAlert};
use skra_storage::StorageError;
use thiserror::Error;

/// Maximum encrypted object size accepted from remote sync backends (64 MiB).
pub const MAX_SYNC_OBJECT_BYTES: usize = 64 * 1024 * 1024;

/// Maximum number of operations packaged into a single encrypted OpLog batch.
pub const DEFAULT_MAX_BATCH_OPS: usize = 500;

/// Default maximum allowed forward HLC drift before triggering the Clock-Skew shield (10 min).
pub const DEFAULT_MAX_CLOCK_SKEW_MS: u64 = 10 * 60 * 1_000;

/// Policy controlling how attachment blobs are synchronized across devices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobSyncMode {
    /// Download all remote attachment blobs during `sync()`.
    #[default]
    Eager,
    /// Index remote blob metadata only; download bytes on demand via `fetch_blob_on_demand()`.
    Lazy,
}

/// Configurable safety thresholds for all 4 ADR-0003 sync shields and batching.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPolicy {
    /// Maximum local ops per encrypted batch file (`ops/<node>/<seq>.enc`).
    pub max_batch_ops: usize,
    /// Maximum forward peer HLC drift in ms before pausing with `ClockSkew`.
    pub max_clock_skew_ms: u64,
    /// Minimum remote record ops in a merge that triggers an automatic pre-merge Online Backup
    /// (schema ops always trigger a snapshot).
    pub snapshot_op_threshold: usize,
    /// Percentage (0..=100) of a table's active rows deleted in one merge before pausing
    /// (applied when table has at least `mass_delete_min_count` active rows).
    pub mass_delete_ratio_percent: u64,
    /// Minimum deletion count required before `mass_delete_ratio_percent` triggers.
    pub mass_delete_min_count: u64,
    /// Hard deletion count per table that always pauses sync regardless of ratio.
    pub mass_delete_hard_count: u64,
    /// Eager vs. Lazy (on-demand) blob sync mode.
    pub blob_mode: BlobSyncMode,
    /// Maximum encrypted object size accepted from remote storage.
    pub max_object_bytes: usize,
}

impl Default for SyncPolicy {
    fn default() -> Self {
        Self {
            max_batch_ops: DEFAULT_MAX_BATCH_OPS,
            max_clock_skew_ms: DEFAULT_MAX_CLOCK_SKEW_MS,
            snapshot_op_threshold: 10,
            mass_delete_ratio_percent: 20,
            mass_delete_min_count: 10,
            mass_delete_hard_count: 50,
            blob_mode: BlobSyncMode::Eager,
            max_object_bytes: MAX_SYNC_OBJECT_BYTES,
        }
    }
}

/// Explicit user approvals allowing a previously paused sync shield to proceed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncApproval {
    /// User explicitly approved an incoming mass-deletion batch.
    pub allow_mass_deletion: bool,
    /// User explicitly acknowledged peer clock skew.
    pub allow_clock_skew: bool,
    /// User explicitly allowed pushing from a fresh empty local database.
    pub allow_start_fresh_push: bool,
}

/// Errors produced by `skra-sync` cryptographic, backend, CRDT, and LAN operations.
#[derive(Debug, Error)]
pub enum SyncError {
    /// Underlying storage error.
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    /// Core domain model error.
    #[error("model error: {0}")]
    Model(#[from] ModelError),
    /// Cryptographic primitive or AEAD authentication failure.
    #[error("cryptographic error: {0}")]
    Crypto(String),
    /// Malformed, truncated, or unsupported versioned sync envelope.
    #[error("invalid sync envelope: {0}")]
    EnvelopeInvalid(String),
    /// Invalid or unsafe sync object path (e.g., path traversal).
    #[error("invalid sync path `{path}`: {detail}")]
    PathInvalid {
        /// Offending path string.
        path: String,
        /// Explanation.
        detail: String,
    },
    /// Transport / storage backend failure.
    #[error("sync backend error: {0}")]
    Backend(String),
    /// Object payload exceeded configured maximum size.
    #[error("sync object exceeded maximum of {max_bytes} bytes")]
    ObjectTooLarge {
        /// Configured size limit in bytes.
        max_bytes: usize,
    },
    /// Remote payload targets a different database ID.
    #[error("database ID mismatch: expected {expected}, found {found}")]
    DatabaseIdMismatch {
        /// Local database ID.
        expected: DatabaseId,
        /// Remote database ID.
        found: DatabaseId,
    },
    /// Decrypted blob bytes did not match their content-addressed BLAKE3 hash.
    #[error("blob content hash mismatch")]
    BlobHashMismatch,
    /// Invalid or corrupted QR / copy-code pairing string.
    #[error("invalid pairing code: {0}")]
    InvalidPairingCode(String),
    /// One of the mandatory ADR-0003 sync safety shields paused the operation.
    #[error("sync paused by safety shield: {0:?}")]
    ShieldTriggered(SyncShieldAlert),
    /// Checkpoint lags behind already-synced remote peer watermarks on a non-empty database.
    #[error(
        "stale checkpoint behind local watermark for peer `{peer_node_id}` \
         (local={local_watermark}, checkpoint={checkpoint_watermark})"
    )]
    StaleCheckpoint {
        /// Remote peer node ID whose local watermark exceeds the checkpoint.
        peer_node_id: String,
        /// Local replica's watermark (`last_batch_seq` or `last_lan_op_seq`).
        local_watermark: u64,
        /// Checkpoint's watermark for that peer.
        checkpoint_watermark: u64,
    },
    /// Hybrid Post-Quantum LAN-P2P handshake or framing protocol failure.
    #[error("LAN sync protocol error: {0}")]
    LanProtocol(String),
    /// JSON serialization/deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
