//! Transport-independent multi-device sync engine using cell-level HLC CRDTs, conflict
//! preservation, 4 mandatory safety shields, post-quantum-safe E2EE envelopes
//! (`XChaCha20-Poly1305` + `BLAKE3-KDF` + `Argon2id`), and Hybrid `X25519 + ML-KEM-768` LAN-P2P.

pub mod backend;
pub mod crypto;
pub mod engine;
pub mod error;
pub mod lan;

use skra_model::{HlcTimestamp, RecordId};

pub use backend::{
    LocalFolderBackend, MemoryBackend, SyncBackend, checkpoint_path, op_batch_path,
    parse_op_batch_path, parse_sync_blob_path, sync_blob_path, validate_sync_path,
};
pub use crypto::{
    AEAD_TAG_LEN, Argon2Params, CryptoSuite, ENVELOPE_HEADER_LEN, ENVELOPE_MAGIC, ENVELOPE_VERSION,
    EnvelopeKind, PairingPayload, SyncKey, blind_discovery_tag, blind_discovery_tags_window,
    decrypt_envelope, decrypt_recovery_envelope, encrypt_envelope, encrypt_recovery_envelope,
};
pub use engine::{BlobManifestRef, SyncEngine, SyncReport};
pub use error::{
    BlobSyncMode, DEFAULT_MAX_BATCH_OPS, DEFAULT_MAX_CLOCK_SKEW_MS, MAX_SYNC_OBJECT_BYTES,
    SyncApproval, SyncError, SyncPolicy,
};
pub use lan::{LanSyncReport, PqLanChannel, sync_lan_initiator, sync_lan_responder};
pub use skra_storage::{ConflictResolution, RemoteApplyOutcome, SyncBlobEntry};

/// A single atomic mutation targeting one cell of a record (lightweight LWW helper).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellOp {
    /// Causal timestamp used for deterministic merge ordering.
    pub hlc: HlcTimestamp,
    /// Target record identifier.
    pub record_id: RecordId,
    /// Target column identifier.
    pub column: String,
    /// Serialized cell payload (`None` represents a tombstone / cleared value).
    pub value: Option<String>,
}

/// Deterministic merge outcome preserving superseded values for conflict auditing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeOutcome {
    /// The winning operation according to HLC total order.
    pub winner: CellOp,
    /// The superseded operation preserved for audit / conflict history (never silently dropped).
    pub superseded: Option<CellOp>,
}

/// Deterministically merges two concurrent operations targeting the same cell.
///
/// The operation with the greater `(HlcTimestamp, value)` tuple wins so merging remains strictly
/// commutative even when distinct payloads share an identical HLC; if both operations are
/// identical, no conflict entry is recorded.
#[must_use]
pub fn resolve_lww(local: CellOp, remote: CellOp) -> MergeOutcome {
    if local == remote {
        return MergeOutcome {
            winner: local,
            superseded: None,
        };
    }

    if (&remote.hlc, &remote.value) > (&local.hlc, &local.value) {
        MergeOutcome {
            winner: remote,
            superseded: Some(local),
        }
    } else {
        MergeOutcome {
            winner: local,
            superseded: Some(remote),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skra_model::NodeId;

    fn sample_op(phys: u64, counter: u32, node: &str, value: &str) -> Option<CellOp> {
        Some(CellOp {
            hlc: HlcTimestamp {
                physical_ms: phys,
                counter,
                node_id: NodeId::new(node)?,
            },
            record_id: RecordId::from_bytes([1; 16]),
            column: "title".to_owned(),
            value: Some(value.to_owned()),
        })
    }

    #[test]
    fn resolve_lww_is_commutative_and_preserves_loser() {
        let Some(a) = sample_op(1_000, 0, "android", "Phone edit") else {
            return;
        };
        let Some(b) = sample_op(1_000, 0, "desktop", "Desktop edit") else {
            return;
        };

        let ab = resolve_lww(a.clone(), b.clone());
        let ba = resolve_lww(b.clone(), a.clone());

        assert_eq!(ab.winner, ba.winner);
        assert_eq!(ab.winner, b);
        assert_eq!(ab.superseded, Some(a));
    }

    #[test]
    fn resolve_lww_is_commutative_when_hlc_equal_and_values_differ() {
        let Some(a) = sample_op(1_000, 0, "same-node", "Alpha") else {
            return;
        };
        let Some(b) = sample_op(1_000, 0, "same-node", "Beta") else {
            return;
        };
        let mut c = a.clone();
        c.value = None;

        let ab = resolve_lww(a.clone(), b.clone());
        let ba = resolve_lww(b.clone(), a.clone());
        assert_eq!(ab, ba);
        assert_eq!(ab.winner, b);
        assert_eq!(ab.superseded, Some(a.clone()));

        let ac = resolve_lww(a.clone(), c.clone());
        let ca = resolve_lww(c.clone(), a.clone());
        assert_eq!(ac, ca);
        assert_eq!(ac.winner, a);
        assert_eq!(ac.superseded, Some(c));
    }
}
