//! Bidirectional LAN-P2P delta exchange protocol built over [`PqLanChannel`], enforcing
//! real-time bidirectional clock-skew detection, receiver-gated blob streaming, hard memory
//! & session `DoS` caps, and all ADR-0003 safety shields.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use skra_model::{BlobHash, NodeId, SyncOp, SyncOpKind, SyncShieldAlert};
use skra_storage::Database;

use super::channel::PqLanChannel;
use crate::crypto::SyncKey;
use crate::engine::{check_incoming_shields, now_ms_u64};
use crate::error::{BlobSyncMode, SyncApproval, SyncError, SyncPolicy};

const FRAME_TAG_OP_CHUNK: u8 = 0x01;
const FRAME_TAG_BLOB_CHUNK: u8 = 0x02;
const FRAME_TAG_BLOBS_DONE: u8 = 0x03;
const FRAME_TAG_APPLY_ACK: u8 = 0x04;

const LAN_OP_CHUNK_SIZE: usize = 1_000;
const LAN_BLOB_CHUNK_BYTES: usize = 2 * 1024 * 1024;

// Hard per-session DoS caps preventing unbounded memory growth from a compromised or buggy peer.
const MAX_LAN_SESSION_OPS: usize = 100_000;
const MAX_LAN_OP_CHUNKS: usize = 200;
const MAX_LAN_IN_FLIGHT_BLOBS: usize = 64;
const MAX_LAN_SESSION_BLOB_BYTES: usize = 128 * 1024 * 1024;

/// Summary of a completed Hybrid Post-Quantum LAN-P2P sync session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanSyncReport {
    /// Authenticated remote peer node ID.
    pub peer_node_id: NodeId,
    /// Number of local ops sent to the peer.
    pub ops_sent: u64,
    /// Number of remote ops received and applied locally.
    pub ops_applied: u64,
    /// Duplicate remote ops skipped idempotently.
    pub ops_skipped_duplicate: u64,
    /// Remote ops deferred to `_skra_sync_pending`.
    pub ops_deferred: u64,
    /// Conflicts recorded in `_skra_conflicts`.
    pub conflicts_recorded: u64,
    /// Cells quarantined into `_skra_cell_issues` due to schema-vs.-data mismatch.
    pub quarantined_cells: u64,
    /// Blobs sent directly to the peer.
    pub blobs_sent: u64,
    /// Blobs received, verified, and stored locally.
    pub blobs_received: u64,
    /// Independent pre-merge snapshot path (if Shield #1 triggered).
    pub snapshot_created: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct LanHelloMsg {
    known_peer_lan_seq: u64,
    local_blob_hashes: Vec<BlobHash>,
    has_local_ops: bool,
    blob_mode: BlobSyncMode,
    now_ms: u64,
}

#[derive(Serialize, Deserialize)]
struct LanOpChunk {
    max_seq: u64,
    has_more: bool,
    ops: Vec<SyncOp>,
    #[serde(default)]
    op_seqs: Vec<i64>,
}

struct ReceivedLanDelta {
    ops: Vec<SyncOp>,
    op_seqs: Vec<i64>,
    max_seq: u64,
    blobs: Vec<(BlobHash, String, Option<String>, Vec<u8>)>,
}

/// Executes a full bidirectional Hybrid Post-Quantum LAN sync as the connecting initiator.
///
/// # Errors
/// Returns [`SyncError`] on handshake failure, shield trigger, crypto failure, or storage error.
pub fn sync_lan_initiator<S: Read + Write>(
    stream: S,
    db: &Database,
    key: &SyncKey,
    policy: SyncPolicy,
    approval: SyncApproval,
) -> Result<LanSyncReport, SyncError> {
    let db_id = db.manifest().db_id;
    let local_node = db.local_node_id()?;
    let mut chan = PqLanChannel::handshake_initiator(stream, db_id, &local_node, key)?;
    run_lan_sync_exchange(&mut chan, db, policy, approval, true)
}

/// Executes a full bidirectional Hybrid Post-Quantum LAN sync as the listening responder.
///
/// # Errors
/// Returns [`SyncError`] on handshake failure, shield trigger, crypto failure, or storage error.
pub fn sync_lan_responder<S: Read + Write>(
    stream: S,
    db: &Database,
    key: &SyncKey,
    policy: SyncPolicy,
    approval: SyncApproval,
) -> Result<LanSyncReport, SyncError> {
    let db_id = db.manifest().db_id;
    let local_node = db.local_node_id()?;
    let mut chan = PqLanChannel::handshake_responder(stream, db_id, &local_node, key)?;
    run_lan_sync_exchange(&mut chan, db, policy, approval, false)
}

#[allow(clippy::too_many_lines)]
fn run_lan_sync_exchange<S: Read + Write>(
    chan: &mut PqLanChannel<S>,
    db: &Database,
    policy: SyncPolicy,
    approval: SyncApproval,
    initiator: bool,
) -> Result<LanSyncReport, SyncError> {
    let peer_node = chan.peer_node_id().clone();
    // Isolated LAN watermark (`last_lan_op_seq`), never colliding with BYO-Storage `last_batch_seq`!
    let known_peer_seq = db.peer_lan_watermark(&peer_node)?;
    let local_blobs = db.list_local_blobs()?;
    let local_blob_hashes: Vec<BlobHash> = local_blobs.iter().map(|b| b.hash).collect();
    let has_local_ops = !db.read_local_ops_since(0, 1)?.is_empty();
    let now_u64 = now_ms_u64();

    let my_hello = LanHelloMsg {
        known_peer_lan_seq: known_peer_seq,
        local_blob_hashes,
        has_local_ops,
        blob_mode: policy.blob_mode,
        now_ms: now_u64,
    };
    let peer_hello: LanHelloMsg = if initiator {
        chan.send_encrypted(&serde_json::to_vec(&my_hello)?)?;
        serde_json::from_slice(&chan.recv_encrypted()?)?
    } else {
        let ph: LanHelloMsg = serde_json::from_slice(&chan.recv_encrypted()?)?;
        chan.send_encrypted(&serde_json::to_vec(&my_hello)?)?;
        ph
    };

    // Real-time bidirectional LAN Clock-Skew detection (both peers are live simultaneously!).
    if !approval.allow_clock_skew && policy.max_clock_skew_ms > 0 {
        let drift = now_u64.abs_diff(peer_hello.now_ms);
        if drift > policy.max_clock_skew_ms {
            return Err(SyncError::ShieldTriggered(SyncShieldAlert::ClockSkew {
                peer_node_id: peer_node,
                drift_ms: drift,
                max_drift_ms: policy.max_clock_skew_ms,
            }));
        }
    }

    // Reject out-of-range peer sequence instead of wrapping to 0!
    let peer_after_i64 = i64::try_from(peer_hello.known_peer_lan_seq).map_err(|_| {
        SyncError::LanProtocol("peer known_peer_lan_seq exceeds i64::MAX".to_owned())
    })?;
    let peer_observed_local_seq = peer_hello.known_peer_lan_seq;

    // Shield #3: Start-Fresh Protection on LAN — block pushing from an unsynced local replica
    // if the peer already has ops and we have local unpushed ops without explicit approval.
    if !db.has_any_peer_history()?
        && !approval.allow_start_fresh_push
        && peer_hello.has_local_ops
        && has_local_ops
        && known_peer_seq == 0
    {
        return Err(SyncError::ShieldTriggered(
            SyncShieldAlert::StartFreshPullRequired {
                remote_batch_count: 1,
            },
        ));
    }

    let peer_blob_set: HashSet<BlobHash> = peer_hello.local_blob_hashes.into_iter().collect();
    let peer_wants_blobs = peer_hello.blob_mode == BlobSyncMode::Eager;

    if initiator {
        // Initiator sends paginated ops + chunked binary blobs first, then receives responder's delta.
        // Because the responder verifies shields and applies the initiator's delta BEFORE sending
        // its own delta, receiving the responder's delta proves `sent_max_seq` was observed.
        let (ops_sent, blobs_sent, sent_max_seq) = send_lan_delta(
            chan,
            db,
            peer_after_i64,
            &local_blobs,
            &peer_blob_set,
            peer_wants_blobs,
        )?;
        let peer_delta = recv_lan_delta(chan, policy)?;
        let post_apply_observed = if ops_sent > 0 { sent_max_seq } else { 0 };
        let report = apply_lan_delta(
            db,
            &peer_node,
            known_peer_seq,
            peer_observed_local_seq,
            post_apply_observed,
            peer_delta,
            policy,
            approval,
            ops_sent,
            blobs_sent,
        )?;
        // Confirm successful shield check + local apply so the responder can safely record
        // `last_sent_lan_op_seq` without polluting `_skra_sync_peers` on aborted sessions.
        chan.send_encrypted(&[FRAME_TAG_APPLY_ACK])?;
        Ok(report)
    } else {
        // Responder receives, verifies shields + blob hashes, and applies BEFORE sending its delta
        // so a shield rejection aborts symmetrically on both sides!
        let peer_delta = recv_lan_delta(chan, policy)?;
        let mut report = apply_lan_delta(
            db,
            &peer_node,
            known_peer_seq,
            peer_observed_local_seq,
            0,
            peer_delta,
            policy,
            approval,
            0,
            0,
        )?;
        let (ops_sent, blobs_sent, sent_max_seq) = send_lan_delta(
            chan,
            db,
            peer_after_i64,
            &local_blobs,
            &peer_blob_set,
            peer_wants_blobs,
        )?;
        // Wait for initiator's post-apply ACK before recording `sent_max_seq` so an aborted
        // initiator shield check never falsely marks local ops as observed by the peer.
        let ack = chan.recv_encrypted()?;
        if ack.as_slice() != [FRAME_TAG_APPLY_ACK] {
            return Err(SyncError::LanProtocol(
                "missing or invalid LAN post-apply ACK frame".to_owned(),
            ));
        }
        if ops_sent > 0 && sent_max_seq > peer_observed_local_seq {
            db.update_peer_observed_local_op_seq(&peer_node, sent_max_seq)?;
        }
        report.ops_sent = ops_sent;
        report.blobs_sent = blobs_sent;
        Ok(report)
    }
}

fn send_lan_delta<S: Read + Write>(
    chan: &mut PqLanChannel<S>,
    db: &Database,
    mut cursor: i64,
    local_blobs: &[skra_storage::BlobMeta],
    peer_blob_set: &HashSet<BlobHash>,
    peer_wants_blobs: bool,
) -> Result<(u64, u64, u64), SyncError> {
    // 1. Stream all unseen local ops in paginated `LAN_OP_CHUNK_SIZE` chunks.
    let mut ops_sent = 0u64;
    loop {
        let rows = db.read_local_ops_since(cursor, LAN_OP_CHUNK_SIZE + 1)?;
        let has_more = rows.len() > LAN_OP_CHUNK_SIZE;
        let page: Vec<(i64, SyncOp)> = rows.into_iter().take(LAN_OP_CHUNK_SIZE).collect();
        if let Some((last_seq, _)) = page.last() {
            cursor = *last_seq;
        }
        let max_seq = u64::try_from(cursor).unwrap_or(0);
        let mut op_seqs = Vec::with_capacity(page.len());
        let mut ops = Vec::with_capacity(page.len());
        for (s, o) in page {
            op_seqs.push(s);
            ops.push(o);
        }
        ops_sent = ops_sent.saturating_add(u64::try_from(ops.len()).unwrap_or(0));

        let chunk = LanOpChunk {
            max_seq,
            has_more,
            ops,
            op_seqs,
        };
        let mut frame = Vec::new();
        frame.push(FRAME_TAG_OP_CHUNK);
        frame.extend_from_slice(&serde_json::to_vec(&chunk)?);
        chan.send_encrypted(&frame)?;

        if !has_more {
            break;
        }
    }

    // 2. Stream missing blobs ONLY when the RECEIVER is in `BlobSyncMode::Eager`!
    let mut blobs_sent = 0u64;
    if peer_wants_blobs {
        for meta in local_blobs {
            if peer_blob_set.contains(&meta.hash) {
                continue;
            }
            let (_, bytes) = db.get_blob(meta.hash)?;
            send_binary_blob_chunks(chan, meta, &bytes)?;
            blobs_sent = blobs_sent.saturating_add(1);
        }
    }
    chan.send_encrypted(&[FRAME_TAG_BLOBS_DONE])?;
    Ok((ops_sent, blobs_sent, u64::try_from(cursor).unwrap_or(0)))
}

fn send_binary_blob_chunks<S: Read + Write>(
    chan: &mut PqLanChannel<S>,
    meta: &skra_storage::BlobMeta,
    bytes: &[u8],
) -> Result<(), SyncError> {
    let total_size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let mime_b = meta.mime_type.as_bytes();
    let name_b = meta.original_name.as_deref().unwrap_or("").as_bytes();
    let mime_len = u16::try_from(mime_b.len())
        .map_err(|_| SyncError::LanProtocol("blob mime_type too long".to_owned()))?;
    let name_len = u16::try_from(name_b.len())
        .map_err(|_| SyncError::LanProtocol("blob original_name too long".to_owned()))?;

    let mut offset = 0usize;
    loop {
        let end = offset.saturating_add(LAN_BLOB_CHUNK_BYTES).min(bytes.len());
        let slice = &bytes[offset..end];
        let mut frame =
            Vec::with_capacity(1 + 32 + 8 + 8 + 2 + 2 + mime_b.len() + name_b.len() + slice.len());
        frame.push(FRAME_TAG_BLOB_CHUNK);
        frame.extend_from_slice(meta.hash.as_bytes());
        frame.extend_from_slice(&total_size.to_be_bytes());
        frame.extend_from_slice(&u64::try_from(offset).unwrap_or(u64::MAX).to_be_bytes());
        frame.extend_from_slice(&mime_len.to_be_bytes());
        frame.extend_from_slice(&name_len.to_be_bytes());
        frame.extend_from_slice(mime_b);
        frame.extend_from_slice(name_b);
        frame.extend_from_slice(slice);
        chan.send_encrypted(&frame)?;

        offset = end;
        if offset >= bytes.len() {
            break;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn recv_lan_delta<S: Read + Write>(
    chan: &mut PqLanChannel<S>,
    policy: SyncPolicy,
) -> Result<ReceivedLanDelta, SyncError> {
    let mut ops = Vec::new();
    let mut op_seqs = Vec::new();
    let mut all_chunks_have_seqs = true;
    let mut max_seq = 0u64;
    let mut op_chunks = 0usize;

    // 1. Read paginated op chunks until `has_more == false`, enforcing hard session caps.
    loop {
        op_chunks = op_chunks.saturating_add(1);
        if op_chunks > MAX_LAN_OP_CHUNKS {
            return Err(SyncError::LanProtocol(format!(
                "LAN session exceeded maximum of {MAX_LAN_OP_CHUNKS} op chunks"
            )));
        }
        let frame = chan.recv_encrypted()?;
        let (&tag, body) = frame
            .split_first()
            .ok_or_else(|| SyncError::LanProtocol("empty LAN op frame".to_owned()))?;
        if tag != FRAME_TAG_OP_CHUNK {
            return Err(SyncError::LanProtocol(format!(
                "expected op chunk frame (0x01), got 0x{tag:02x}"
            )));
        }
        let chunk: LanOpChunk = serde_json::from_slice(body)?;
        if chunk.has_more && chunk.ops.is_empty() {
            return Err(SyncError::LanProtocol(
                "rejected empty LAN op chunk with has_more=true".to_owned(),
            ));
        }
        if i64::try_from(chunk.max_seq).is_err() {
            return Err(SyncError::LanProtocol(
                "LAN op chunk max_seq exceeds i64::MAX".to_owned(),
            ));
        }
        if ops.len().saturating_add(chunk.ops.len()) > MAX_LAN_SESSION_OPS {
            return Err(SyncError::LanProtocol(format!(
                "LAN session exceeded maximum of {MAX_LAN_SESSION_OPS} ops"
            )));
        }
        if !chunk.ops.is_empty() {
            max_seq = max_seq.max(chunk.max_seq);
        }
        if chunk.op_seqs.len() == chunk.ops.len() {
            op_seqs.extend(chunk.op_seqs);
        } else {
            all_chunks_have_seqs = false;
        }
        ops.extend(chunk.ops);
        if !chunk.has_more {
            break;
        }
    }
    if !all_chunks_have_seqs {
        op_seqs.clear();
    }

    // 2. Read raw binary blob chunks until `FRAME_TAG_BLOBS_DONE` (zero header-driven prealloc!).
    let mut in_flight: HashMap<BlobHash, (u64, String, Option<String>, Vec<u8>)> = HashMap::new();
    let mut session_blob_bytes = 0usize;
    loop {
        let frame = chan.recv_encrypted()?;
        let (&tag, body) = frame
            .split_first()
            .ok_or_else(|| SyncError::LanProtocol("empty LAN blob frame".to_owned()))?;
        if tag == FRAME_TAG_BLOBS_DONE {
            break;
        }
        if tag != FRAME_TAG_BLOB_CHUNK {
            return Err(SyncError::LanProtocol(format!(
                "expected blob chunk (0x02) or done (0x03), got 0x{tag:02x}"
            )));
        }
        if policy.blob_mode == BlobSyncMode::Lazy {
            return Err(SyncError::LanProtocol(
                "rejected unexpected LAN blob frame while receiver is in Lazy blob mode".to_owned(),
            ));
        }
        if body.len() < 32 + 8 + 8 + 2 + 2 {
            return Err(SyncError::LanProtocol(
                "truncated LAN blob chunk header".to_owned(),
            ));
        }
        let hash = BlobHash::from_slice(&body[0..32])?;
        let total_size = u64::from_be_bytes([
            body[32], body[33], body[34], body[35], body[36], body[37], body[38], body[39],
        ]);
        let max_u64 = u64::try_from(policy.max_object_bytes).unwrap_or(u64::MAX);
        if total_size > max_u64 {
            return Err(SyncError::ObjectTooLarge {
                max_bytes: policy.max_object_bytes,
            });
        }
        let offset = u64::from_be_bytes([
            body[40], body[41], body[42], body[43], body[44], body[45], body[46], body[47],
        ]);
        let mime_len = usize::from(u16::from_be_bytes([body[48], body[49]]));
        let name_len = usize::from(u16::from_be_bytes([body[50], body[51]]));
        let hdr_end = 52usize.saturating_add(mime_len).saturating_add(name_len);
        if body.len() < hdr_end {
            return Err(SyncError::LanProtocol(
                "truncated LAN blob metadata".to_owned(),
            ));
        }
        let mime = std::str::from_utf8(&body[52..52 + mime_len])
            .map_err(|_| SyncError::LanProtocol("invalid UTF-8 blob mime".to_owned()))?
            .to_owned();
        let name_s = std::str::from_utf8(&body[52 + mime_len..hdr_end])
            .map_err(|_| SyncError::LanProtocol("invalid UTF-8 blob name".to_owned()))?;
        let orig_name = if name_s.is_empty() {
            None
        } else {
            Some(name_s.to_owned())
        };
        let chunk_data = &body[hdr_end..];
        if chunk_data.is_empty() && total_size > 0 {
            return Err(SyncError::LanProtocol(
                "rejected zero-byte LAN blob chunk for non-empty blob".to_owned(),
            ));
        }
        session_blob_bytes = session_blob_bytes.saturating_add(chunk_data.len());
        if session_blob_bytes > MAX_LAN_SESSION_BLOB_BYTES {
            return Err(SyncError::ObjectTooLarge {
                max_bytes: MAX_LAN_SESSION_BLOB_BYTES,
            });
        }

        let in_flight_len = in_flight.len();
        let entry = match in_flight.entry(hash) {
            Entry::Vacant(v) => {
                if in_flight_len >= MAX_LAN_IN_FLIGHT_BLOBS {
                    return Err(SyncError::LanProtocol(format!(
                        "LAN session exceeded maximum of {MAX_LAN_IN_FLIGHT_BLOBS} in-flight blobs"
                    )));
                }
                // Lazy allocation bounded by received chunk size (never `total_size` from untrusted header!).
                let init_cap = chunk_data.len().min(LAN_BLOB_CHUNK_BYTES);
                v.insert((total_size, mime, orig_name, Vec::with_capacity(init_cap)))
            }
            Entry::Occupied(o) => {
                let existing = o.into_mut();
                if existing.0 == 0 && total_size == 0 {
                    return Err(SyncError::LanProtocol(
                        "rejected duplicate zero-length LAN blob chunk".to_owned(),
                    ));
                }
                if total_size != existing.0 {
                    return Err(SyncError::LanProtocol(
                        "inconsistent total_size across LAN blob chunks".to_owned(),
                    ));
                }
                existing
            }
        };

        let expected_off = u64::try_from(entry.3.len()).unwrap_or(u64::MAX);
        if offset != expected_off
            || expected_off.saturating_add(u64::try_from(chunk_data.len()).unwrap_or(u64::MAX))
                > entry.0
        {
            return Err(SyncError::LanProtocol(
                "out-of-order or oversized LAN blob chunk".to_owned(),
            ));
        }
        entry.3.extend_from_slice(chunk_data);
    }

    // Verify completeness AND BLAKE3 digest of every received blob BEFORE touching SQLite!
    let mut blobs = Vec::with_capacity(in_flight.len());
    for (hash, (expected_total, mime, orig_name, data)) in in_flight {
        if u64::try_from(data.len()).unwrap_or(u64::MAX) != expected_total {
            return Err(SyncError::LanProtocol(
                "incomplete LAN blob received".to_owned(),
            ));
        }
        let computed = BlobHash::from_bytes(*blake3::hash(&data).as_bytes());
        if computed != hash {
            return Err(SyncError::BlobHashMismatch);
        }
        blobs.push((hash, mime, orig_name, data));
    }

    Ok(ReceivedLanDelta {
        ops,
        op_seqs,
        max_seq,
        blobs,
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_lan_delta(
    db: &Database,
    peer_node: &NodeId,
    known_peer_seq: u64,
    pre_delta_observed_local_seq: u64,
    post_delta_observed_local_seq: u64,
    peer_delta: ReceivedLanDelta,
    policy: SyncPolicy,
    approval: SyncApproval,
    ops_sent: u64,
    blobs_sent: u64,
) -> Result<LanSyncReport, SyncError> {
    // Filter out individual LAN ops whose `op_seq` already falls inside an out-of-order BYO
    // batch recorded in `_skra_sync_applied_batches` so checkpoint-compacted superseded `op_id`s
    // never produce spurious `CellLww` conflicts on subsequent LAN catch-up.
    let received_any_ops = !peer_delta.ops.is_empty();
    let max_hlc = peer_delta.ops.iter().map(|o| o.hlc.clone()).max();
    let ooo_ranges = db.applied_batch_op_seq_ranges(peer_node)?;
    let effective_ops: Vec<SyncOp> =
        if !ooo_ranges.is_empty() && peer_delta.op_seqs.len() == peer_delta.ops.len() {
            peer_delta
                .ops
                .into_iter()
                .zip(peer_delta.op_seqs)
                .filter(|&(_, op_seq)| {
                    !(op_seq > 0
                        && ooo_ranges
                            .iter()
                            .any(|&(lo, hi)| op_seq >= lo && op_seq <= hi))
                })
                .map(|(op, _)| op)
                .collect()
        } else {
            peer_delta.ops
        };

    // Enforce ADR-0003 shields BEFORE persisting any peer state or applying ops!
    let total_eff_deletions = check_incoming_shields(db, &effective_ops, &policy, approval, false)?;

    // Record the local op_seq the peer had ALREADY observed BEFORE producing `peer_delta`
    // (clamped to local MAX(op_seq)) so UpdateVsDelete causal tracking is exact without
    // poisoning `_skra_sync_peers` on rejected handshakes/batches.
    if pre_delta_observed_local_seq > 0 {
        db.update_peer_observed_local_op_seq(peer_node, pre_delta_observed_local_seq)?;
    }

    let mut snapshot_created = None;
    let pending_count = db.pending_sync_ops_count()?;
    let has_schema_op = effective_ops.iter().any(|o| o.kind == SyncOpKind::SchemaOp);
    let snap_thresh_u64 = u64::try_from(policy.snapshot_op_threshold).unwrap_or(u64::MAX);
    if !effective_ops.is_empty()
        && (approval.allow_mass_deletion
            || has_schema_op
            || effective_ops.len().saturating_add(pending_count) >= policy.snapshot_op_threshold
            || total_eff_deletions >= snap_thresh_u64)
    {
        snapshot_created = Some(db.create_sync_snapshot("lan")?);
    }

    // Persist verified blobs locally first (without falsely marking BYO-Storage `remote_present`!).
    let mut blobs_received = 0u64;
    for (_hash, mime, orig_name, data) in peer_delta.blobs {
        let _ = db.put_blob(&mime, orig_name.as_deref(), &data, None)?;
        blobs_received = blobs_received.saturating_add(1);
    }

    let apply_res = db.apply_remote_ops(&effective_ops)?;

    // Now that `peer_delta` has been applied, record any local ops confirmed delivered to the
    // responder during THIS exchange so future rounds remember the peer history and causal floor.
    if post_delta_observed_local_seq > pre_delta_observed_local_seq {
        db.update_peer_observed_local_op_seq(peer_node, post_delta_observed_local_seq)?;
    }

    // Advance isolated LAN watermark ONLY when ops were actually delivered and seq > known_peer_seq,
    // and never blindly accept `max_seq > i64::MAX`!
    if received_any_ops
        && peer_delta.max_seq > known_peer_seq
        && i64::try_from(peer_delta.max_seq).is_ok()
    {
        db.update_peer_lan_watermark(peer_node, peer_delta.max_seq, max_hlc.as_ref())?;
    }

    Ok(LanSyncReport {
        peer_node_id: peer_node.clone(),
        ops_sent,
        ops_applied: apply_res.applied_ops,
        ops_skipped_duplicate: apply_res.skipped_duplicates,
        ops_deferred: apply_res.deferred_ops,
        conflicts_recorded: apply_res.conflicts_recorded,
        quarantined_cells: apply_res.quarantined_cells,
        blobs_sent,
        blobs_received,
        snapshot_created,
    })
}
