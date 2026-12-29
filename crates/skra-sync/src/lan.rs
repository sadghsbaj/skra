//! Authenticated Hybrid Post-Quantum LAN-P2P sync protocol (`X25519` + NIST FIPS 203
//! `ML-KEM-768` + pre-KEM `SyncKey`-bound `ClientHello` authenticator + mutual transcript MAC +
//! directional `XChaCha20-Poly1305` framing with strict monotonic frame counters).
//!
//! Security properties:
//! - Zero cleartext `db_id` or `node_id` on the wire (uses hourly rotating blind tag + exchanges
//!   `node_id` strictly inside post-handshake encrypted frames).
//! - Unauthenticated peers are rejected BEFORE ML-KEM-768 encapsulation (zero KEM CPU `DoS` and
//!   zero `db_id` existence oracle).
//! - Strict pre-handshake frame size caps (`<= 1,302 B`) prevent pre-auth memory allocation `DoS`.
//! - Paginated op streaming (no 5,000-op ceiling) + raw binary chunked blob transfer (no JSON
//!   array bloat, handles attachments up to `MAX_SYNC_OBJECT_BYTES`).
//! - Uses isolated `last_lan_op_seq` peer watermarks so LAN sync and BYO-Storage compose cleanly.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use fips203::ml_kem_768;
use fips203::traits::{Decaps, Encaps, KeyGen, SerDes};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use skra_model::{BlobHash, DatabaseId, NodeId, SyncOp, SyncOpKind, SyncShieldAlert};
use skra_storage::Database;
use subtle::ConstantTimeEq;
use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey};
use zeroize::Zeroizing;

use crate::crypto::{AEAD_TAG_LEN, SyncKey};
use crate::engine::{BlobManifestRef, check_incoming_shields};
use crate::error::{BlobSyncMode, SyncApproval, SyncError, SyncPolicy};

const LAN_MAGIC: [u8; 4] = *b"SKLP";
const LAN_PROTO_VERSION: u16 = 2;
const MAX_LAN_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MLKEM768_EK_LEN: usize = 1_184;
const MLKEM768_CT_LEN: usize = 1_088;
const BLIND_TAG_LEN: usize = 16;

// Fixed exact pre-handshake wire sizes (eliminates pre-auth 16 MiB allocation DoS!).
const CLIENT_HELLO_BODY_LEN: usize = 4 + 2 + BLIND_TAG_LEN + 32 + 32 + MLKEM768_EK_LEN;
const CLIENT_HELLO_LEN: usize = CLIENT_HELLO_BODY_LEN + 32; // 1,302 bytes
const SERVER_HELLO_BODY_LEN: usize = 4 + 2 + 32 + 32 + MLKEM768_CT_LEN;
const SERVER_HELLO_LEN: usize = SERVER_HELLO_BODY_LEN + 32; // 1,190 bytes
const CLIENT_FINISH_LEN: usize = 32;

const DIR_C2S: u8 = 0x01;
const DIR_S2C: u8 = 0x02;

const FRAME_TAG_OP_CHUNK: u8 = 0x01;
const FRAME_TAG_BLOB_CHUNK: u8 = 0x02;
const FRAME_TAG_BLOBS_DONE: u8 = 0x03;

const LAN_OP_CHUNK_SIZE: usize = 1_000;
const LAN_BLOB_CHUNK_BYTES: usize = 2 * 1024 * 1024;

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

/// Authenticated, forward-secret Hybrid PQ (`X25519 + ML-KEM-768`) framed LAN session.
pub struct PqLanChannel<S: Read + Write> {
    stream: S,
    db_id: DatabaseId,
    peer_node_id: NodeId,
    send_key: Zeroizing<[u8; 32]>,
    recv_key: Zeroizing<[u8; 32]>,
    session_salt: Zeroizing<[u8; 15]>,
    send_dir: u8,
    recv_dir: u8,
    send_seq: u64,
    recv_seq: u64,
}

impl<S: Read + Write> PqLanChannel<S> {
    /// Runs the initiator (client) side of the authenticated Hybrid `X25519 + ML-KEM-768` handshake.
    ///
    /// Exchanges `local_node_id` strictly inside the first encrypted post-handshake frame so
    /// neither `db_id` nor `node_id` is ever exposed in cleartext on the LAN.
    ///
    /// # Errors
    /// Returns [`SyncError::LanProtocol`] or [`SyncError::Crypto`] if handshake, MAC, or self-sync check fails.
    pub fn handshake_initiator(
        mut stream: S,
        db_id: DatabaseId,
        local_node_id: &NodeId,
        sync_key: &SyncKey,
    ) -> Result<Self, SyncError> {
        let mut client_nonce = [0u8; 32];
        OsRng.fill_bytes(&mut client_nonce);

        let x_secret = EphemeralSecret::random_from_rng(OsRng);
        let x_pub = X25519PublicKey::from(&x_secret);

        let (ek, dk) = ml_kem_768::KG::try_keygen_with_rng(&mut OsRng)
            .map_err(|_| SyncError::Crypto("ML-KEM-768 keygen failed".to_owned()))?;
        let ek_bytes = ek.into_bytes();

        let blind_tag = compute_blind_tag_bytes(db_id, sync_key, current_epoch_hour());
        let mut client_hello = Vec::with_capacity(CLIENT_HELLO_LEN);
        client_hello.extend_from_slice(&LAN_MAGIC);
        client_hello.extend_from_slice(&LAN_PROTO_VERSION.to_be_bytes());
        client_hello.extend_from_slice(&blind_tag);
        client_hello.extend_from_slice(&client_nonce);
        client_hello.extend_from_slice(x_pub.as_bytes());
        client_hello.extend_from_slice(&ek_bytes);

        // Pre-KEM SyncKey authenticator prevents unauthenticated KEM CPU DoS & db_id oracle!
        let ch_auth = compute_client_hello_auth(db_id, sync_key, &client_hello);
        client_hello.extend_from_slice(&ch_auth);

        write_raw_frame(&mut stream, &client_hello)?;

        // Read bounded ServerHello (max 1,190 B!).
        let server_hello = read_raw_frame_bounded(&mut stream, SERVER_HELLO_LEN)?;
        if server_hello.len() != SERVER_HELLO_LEN || server_hello[0..4] != LAN_MAGIC {
            return Err(SyncError::LanProtocol("invalid ServerHello".to_owned()));
        }
        let ver = u16::from_be_bytes([server_hello[4], server_hello[5]]);
        if ver != LAN_PROTO_VERSION {
            return Err(SyncError::LanProtocol(format!(
                "unsupported LAN protocol version {ver}"
            )));
        }
        let mut srv_x_bytes = [0u8; 32];
        srv_x_bytes.copy_from_slice(&server_hello[38..70]);
        let mut ct_bytes = [0u8; MLKEM768_CT_LEN];
        ct_bytes.copy_from_slice(&server_hello[70..70 + MLKEM768_CT_LEN]);

        let sh_without_mac = &server_hello[..SERVER_HELLO_BODY_LEN];
        let provided_server_mac = &server_hello[SERVER_HELLO_BODY_LEN..];

        // Hybrid X25519 (with contributory check!) + ML-KEM-768 decapsulation.
        let x_shared = x_secret.diffie_hellman(&X25519PublicKey::from(srv_x_bytes));
        if !x_shared.was_contributory() {
            return Err(SyncError::Crypto(
                "rejected low-order X25519 point".to_owned(),
            ));
        }
        let x_ss = Zeroizing::new(*x_shared.as_bytes());

        let ct = ml_kem_768::CipherText::try_from_bytes(ct_bytes)
            .map_err(|_| SyncError::Crypto("invalid ML-KEM-768 ciphertext".to_owned()))?;
        let kem_ss = Zeroizing::new(
            dk.try_decaps(&ct)
                .map_err(|_| SyncError::Crypto("ML-KEM-768 decapsulation failed".to_owned()))?
                .into_bytes(),
        );

        let transcript_hash = hash_transcript(&client_hello, sh_without_mac);
        let master = derive_lan_master_secret(db_id, sync_key, &x_ss, &kem_ss, &transcript_hash);
        let expected_server_mac = compute_auth_mac(&master, b"server-auth", &transcript_hash, &[]);
        if !bool::from(provided_server_mac.ct_eq(&expected_server_mac)) {
            return Err(SyncError::Crypto(
                "LAN peer server authentication failed (wrong SyncKey or MITM)".to_owned(),
            ));
        }

        let client_mac = compute_auth_mac(
            &master,
            b"client-auth",
            &transcript_hash,
            &expected_server_mac,
        );
        write_raw_frame(&mut stream, &client_mac)?;

        let (c2s_key, s2c_key, session_salt) = derive_session_keys(&master);
        let mut chan = Self {
            stream,
            db_id,
            peer_node_id: local_node_id.clone(),
            send_key: c2s_key,
            recv_key: s2c_key,
            session_salt,
            send_dir: DIR_C2S,
            recv_dir: DIR_S2C,
            send_seq: 0,
            recv_seq: 0,
        };

        // Exchange node IDs strictly INSIDE the encrypted channel and reject self-sync!
        chan.send_encrypted(local_node_id.as_str().as_bytes())?;
        let peer_bytes = chan.recv_encrypted()?;
        let peer_str = std::str::from_utf8(&peer_bytes)
            .map_err(|_| SyncError::LanProtocol("invalid UTF-8 peer node_id".to_owned()))?;
        let peer_node_id = NodeId::new(peer_str)
            .ok_or_else(|| SyncError::LanProtocol("invalid peer node_id".to_owned()))?;
        if peer_node_id == *local_node_id {
            return Err(SyncError::LanProtocol(
                "refusing LAN self-sync with identical node_id".to_owned(),
            ));
        }
        chan.peer_node_id = peer_node_id;
        Ok(chan)
    }

    /// Runs the responder (server) side of the authenticated Hybrid `X25519 + ML-KEM-768` handshake.
    ///
    /// # Errors
    /// Returns [`SyncError::LanProtocol`] or [`SyncError::Crypto`] on bad peer, MAC, or self-sync.
    #[allow(clippy::too_many_lines)]
    pub fn handshake_responder(
        mut stream: S,
        db_id: DatabaseId,
        local_node_id: &NodeId,
        sync_key: &SyncKey,
    ) -> Result<Self, SyncError> {
        // Bounded read prevents 16 MiB pre-handshake allocation DoS!
        let client_hello = read_raw_frame_bounded(&mut stream, CLIENT_HELLO_LEN)?;
        if client_hello.len() != CLIENT_HELLO_LEN || client_hello[0..4] != LAN_MAGIC {
            return Err(SyncError::LanProtocol("invalid ClientHello".to_owned()));
        }
        let ver = u16::from_be_bytes([client_hello[4], client_hello[5]]);
        if ver != LAN_PROTO_VERSION {
            return Err(SyncError::LanProtocol(format!(
                "unsupported LAN protocol version {ver}"
            )));
        }

        // Authenticate ClientHello BEFORE executing X25519 / ML-KEM-768 (zero CPU DoS & zero db_id oracle!).
        let ch_body = &client_hello[..CLIENT_HELLO_BODY_LEN];
        let provided_ch_auth = &client_hello[CLIENT_HELLO_BODY_LEN..];
        let expected_ch_auth = compute_client_hello_auth(db_id, sync_key, ch_body);
        if !bool::from(provided_ch_auth.ct_eq(&expected_ch_auth)) {
            return Err(SyncError::Crypto(
                "LAN ClientHello authentication failed (wrong SyncKey, db_id, or MITM)".to_owned(),
            ));
        }

        // Verify hourly rotating blind tag within [hour - 1, hour, hour + 1] window.
        let provided_blind = &client_hello[6..6 + BLIND_TAG_LEN];
        let cur_hour = current_epoch_hour();
        let blind_ok = [
            cur_hour.saturating_sub(1),
            cur_hour,
            cur_hour.saturating_add(1),
        ]
        .iter()
        .any(|&h| {
            let expected = compute_blind_tag_bytes(db_id, sync_key, h);
            bool::from(provided_blind.ct_eq(&expected))
        });
        if !blind_ok {
            return Err(SyncError::Crypto(
                "LAN ClientHello blind tag outside valid time window".to_owned(),
            ));
        }

        let x_offset = 6 + BLIND_TAG_LEN + 32;
        let mut cli_x_bytes = [0u8; 32];
        cli_x_bytes.copy_from_slice(&client_hello[x_offset..x_offset + 32]);
        let ek_offset = x_offset + 32;
        let mut ek_bytes = [0u8; MLKEM768_EK_LEN];
        ek_bytes.copy_from_slice(&client_hello[ek_offset..ek_offset + MLKEM768_EK_LEN]);

        // Ephemeral X25519 (with contributory check!) + ML-KEM-768 encapsulation.
        let mut server_nonce = [0u8; 32];
        OsRng.fill_bytes(&mut server_nonce);
        let x_secret = EphemeralSecret::random_from_rng(OsRng);
        let x_pub = X25519PublicKey::from(&x_secret);
        let x_shared = x_secret.diffie_hellman(&X25519PublicKey::from(cli_x_bytes));
        if !x_shared.was_contributory() {
            return Err(SyncError::Crypto(
                "rejected low-order X25519 point".to_owned(),
            ));
        }
        let x_ss = Zeroizing::new(*x_shared.as_bytes());

        let ek = ml_kem_768::EncapsKey::try_from_bytes(ek_bytes)
            .map_err(|_| SyncError::Crypto("invalid ML-KEM-768 encapsulation key".to_owned()))?;
        let (kem_ss_raw, ct) = ek
            .try_encaps_with_rng(&mut OsRng)
            .map_err(|_| SyncError::Crypto("ML-KEM-768 encapsulation failed".to_owned()))?;
        let kem_ss = Zeroizing::new(kem_ss_raw.into_bytes());
        let ct_bytes = ct.into_bytes();

        let mut server_hello = Vec::with_capacity(SERVER_HELLO_LEN);
        server_hello.extend_from_slice(&LAN_MAGIC);
        server_hello.extend_from_slice(&LAN_PROTO_VERSION.to_be_bytes());
        server_hello.extend_from_slice(&server_nonce);
        server_hello.extend_from_slice(x_pub.as_bytes());
        server_hello.extend_from_slice(&ct_bytes);

        let transcript_hash = hash_transcript(&client_hello, &server_hello);
        let master = derive_lan_master_secret(db_id, sync_key, &x_ss, &kem_ss, &transcript_hash);
        let server_mac = compute_auth_mac(&master, b"server-auth", &transcript_hash, &[]);
        server_hello.extend_from_slice(&server_mac);
        write_raw_frame(&mut stream, &server_hello)?;

        // Verify ClientFinish MAC (bounded to exact 32 bytes).
        let client_finish = read_raw_frame_bounded(&mut stream, CLIENT_FINISH_LEN)?;
        if client_finish.len() != CLIENT_FINISH_LEN {
            return Err(SyncError::LanProtocol(
                "invalid ClientFinish length".to_owned(),
            ));
        }
        let expected_client_mac =
            compute_auth_mac(&master, b"client-auth", &transcript_hash, &server_mac);
        if !bool::from(client_finish.as_slice().ct_eq(&expected_client_mac)) {
            return Err(SyncError::Crypto(
                "LAN peer client authentication failed (wrong SyncKey or MITM)".to_owned(),
            ));
        }

        let (c2s_key, s2c_key, session_salt) = derive_session_keys(&master);
        let mut chan = Self {
            stream,
            db_id,
            peer_node_id: local_node_id.clone(),
            send_key: s2c_key,
            recv_key: c2s_key,
            session_salt,
            send_dir: DIR_S2C,
            recv_dir: DIR_C2S,
            send_seq: 0,
            recv_seq: 0,
        };

        // Exchange node IDs strictly INSIDE the encrypted channel and reject self-sync!
        let peer_bytes = chan.recv_encrypted()?;
        chan.send_encrypted(local_node_id.as_str().as_bytes())?;
        let peer_str = std::str::from_utf8(&peer_bytes)
            .map_err(|_| SyncError::LanProtocol("invalid UTF-8 peer node_id".to_owned()))?;
        let peer_node_id = NodeId::new(peer_str)
            .ok_or_else(|| SyncError::LanProtocol("invalid peer node_id".to_owned()))?;
        if peer_node_id == *local_node_id {
            return Err(SyncError::LanProtocol(
                "refusing LAN self-sync with identical node_id".to_owned(),
            ));
        }
        chan.peer_node_id = peer_node_id;
        Ok(chan)
    }

    /// Returns the authenticated peer [`NodeId`].
    #[must_use]
    pub const fn peer_node_id(&self) -> &NodeId {
        &self.peer_node_id
    }

    /// Encrypts and writes an authenticated message frame with strict monotonic counter.
    /// Validates payload size BEFORE encrypting and advances `send_seq` ONLY after write succeeds.
    ///
    /// # Errors
    /// Returns [`SyncError::ObjectTooLarge`], [`SyncError::Crypto`], or [`SyncError::Io`].
    pub fn send_encrypted(&mut self, plaintext: &[u8]) -> Result<(), SyncError> {
        let max_pt = MAX_LAN_FRAME_BYTES.saturating_sub(AEAD_TAG_LEN);
        if plaintext.len() > max_pt {
            return Err(SyncError::ObjectTooLarge {
                max_bytes: MAX_LAN_FRAME_BYTES,
            });
        }
        let seq = self.send_seq;
        let next_seq = seq
            .checked_add(1)
            .ok_or_else(|| SyncError::Crypto("LAN frame counter overflow".to_owned()))?;
        let nonce = build_frame_nonce(self.send_dir, seq, &self.session_salt);
        let aad = build_frame_aad(self.send_dir, seq, self.db_id);
        let cipher = XChaCha20Poly1305::new(self.send_key.as_ref().into());
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| SyncError::Crypto("LAN frame encryption failed".to_owned()))?;
        write_raw_frame(&mut self.stream, &ct)?;
        self.send_seq = next_seq;
        Ok(())
    }

    /// Reads and authenticates the next encrypted message frame, rejecting replays/tampering.
    ///
    /// # Errors
    /// Returns [`SyncError::Crypto`] or [`SyncError::Io`] on MAC failure or EOF.
    pub fn recv_encrypted(&mut self) -> Result<Vec<u8>, SyncError> {
        let seq = self.recv_seq;
        let next_seq = seq
            .checked_add(1)
            .ok_or_else(|| SyncError::Crypto("LAN frame counter overflow".to_owned()))?;
        let ct = read_raw_frame_bounded(&mut self.stream, MAX_LAN_FRAME_BYTES)?;
        let nonce = build_frame_nonce(self.recv_dir, seq, &self.session_salt);
        let aad = build_frame_aad(self.recv_dir, seq, self.db_id);
        let cipher = XChaCha20Poly1305::new(self.recv_key.as_ref().into());
        let pt = cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &ct,
                    aad: &aad,
                },
            )
            .map_err(|_| SyncError::Crypto("LAN frame authentication failed".to_owned()))?;
        self.recv_seq = next_seq;
        Ok(pt)
    }
}

#[derive(Serialize, Deserialize)]
struct LanHelloMsg {
    known_peer_lan_seq: u64,
    local_blob_hashes: Vec<BlobHash>,
    has_local_ops: bool,
}

#[derive(Serialize, Deserialize)]
struct LanOpChunk {
    max_seq: u64,
    has_more: bool,
    ops: Vec<SyncOp>,
    #[serde(default)]
    blob_refs: Vec<BlobManifestRef>,
}

struct ReceivedLanDelta {
    ops: Vec<SyncOp>,
    max_seq: u64,
    blob_refs: Vec<BlobManifestRef>,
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

    let my_hello = LanHelloMsg {
        known_peer_lan_seq: known_peer_seq,
        local_blob_hashes,
        has_local_ops,
    };
    let peer_hello: LanHelloMsg = if initiator {
        chan.send_encrypted(&serde_json::to_vec(&my_hello)?)?;
        serde_json::from_slice(&chan.recv_encrypted()?)?
    } else {
        let ph: LanHelloMsg = serde_json::from_slice(&chan.recv_encrypted()?)?;
        chan.send_encrypted(&serde_json::to_vec(&my_hello)?)?;
        ph
    };

    // Reject out-of-range peer sequence instead of wrapping to 0!
    let peer_after_i64 = i64::try_from(peer_hello.known_peer_lan_seq).map_err(|_| {
        SyncError::LanProtocol("peer known_peer_lan_seq exceeds i64::MAX".to_owned())
    })?;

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

    if initiator {
        // Initiator sends paginated ops + chunked binary blobs first, then receives responder's delta.
        let (ops_sent, blobs_sent) = send_lan_delta(
            chan,
            db,
            peer_after_i64,
            &local_blobs,
            &peer_blob_set,
            policy,
        )?;
        let peer_delta = recv_lan_delta(chan, policy)?;
        apply_lan_delta(
            db,
            &peer_node,
            known_peer_seq,
            peer_delta,
            policy,
            approval,
            ops_sent,
            blobs_sent,
        )
    } else {
        // Responder receives, verifies shields + blob hashes, and applies BEFORE sending its delta
        // so a shield rejection aborts symmetrically on both sides!
        let peer_delta = recv_lan_delta(chan, policy)?;
        let mut report = apply_lan_delta(
            db,
            &peer_node,
            known_peer_seq,
            peer_delta,
            policy,
            approval,
            0,
            0,
        )?;
        let (ops_sent, blobs_sent) = send_lan_delta(
            chan,
            db,
            peer_after_i64,
            &local_blobs,
            &peer_blob_set,
            policy,
        )?;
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
    policy: SyncPolicy,
) -> Result<(u64, u64), SyncError> {
    let all_blob_refs: Vec<BlobManifestRef> = local_blobs
        .iter()
        .map(|m| BlobManifestRef {
            hash: m.hash,
            mime_type: m.mime_type.clone(),
            original_name: m.original_name.clone(),
            size_bytes: m.size_bytes,
        })
        .collect();

    // 1. Stream all unseen local ops in paginated `LAN_OP_CHUNK_SIZE` chunks (no 5,000-op ceiling!).
    let mut ops_sent = 0u64;
    let mut first_chunk = true;
    loop {
        let rows = db.read_local_ops_since(cursor, LAN_OP_CHUNK_SIZE + 1)?;
        let has_more = rows.len() > LAN_OP_CHUNK_SIZE;
        let page: Vec<(i64, SyncOp)> = rows.into_iter().take(LAN_OP_CHUNK_SIZE).collect();
        if let Some((last_seq, _)) = page.last() {
            cursor = *last_seq;
        }
        let max_seq = u64::try_from(cursor).unwrap_or(0);
        let ops: Vec<SyncOp> = page.into_iter().map(|(_, o)| o).collect();
        ops_sent = ops_sent.saturating_add(u64::try_from(ops.len()).unwrap_or(0));

        let chunk = LanOpChunk {
            max_seq,
            has_more,
            ops,
            blob_refs: if first_chunk {
                first_chunk = false;
                all_blob_refs.clone()
            } else {
                Vec::new()
            },
        };
        let mut frame = Vec::new();
        frame.push(FRAME_TAG_OP_CHUNK);
        frame.extend_from_slice(&serde_json::to_vec(&chunk)?);
        chan.send_encrypted(&frame)?;

        if !has_more {
            break;
        }
    }

    // 2. Stream missing eager blobs in raw binary chunks (`<= 2 MiB` each — zero JSON expansion!).
    let mut blobs_sent = 0u64;
    if policy.blob_mode == BlobSyncMode::Eager {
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
    Ok((ops_sent, blobs_sent))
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
    let mut max_seq = 0u64;
    let mut blob_refs = Vec::new();

    // 1. Read paginated op chunks until `has_more == false`.
    loop {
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
        if !chunk.ops.is_empty() {
            max_seq = max_seq.max(chunk.max_seq);
        }
        ops.extend(chunk.ops);
        blob_refs.extend(chunk.blob_refs);
        if !chunk.has_more {
            break;
        }
    }

    // 2. Read raw binary blob chunks until `FRAME_TAG_BLOBS_DONE`.
    let mut in_flight: HashMap<BlobHash, (u64, String, Option<String>, Vec<u8>)> = HashMap::new();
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

        let entry = in_flight.entry(hash).or_insert_with(|| {
            (
                total_size,
                mime,
                orig_name,
                Vec::with_capacity(usize::try_from(total_size).unwrap_or(0)),
            )
        });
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
        max_seq,
        blob_refs,
        blobs,
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_lan_delta(
    db: &Database,
    peer_node: &NodeId,
    known_peer_seq: u64,
    peer_delta: ReceivedLanDelta,
    policy: SyncPolicy,
    approval: SyncApproval,
    ops_sent: u64,
    blobs_sent: u64,
) -> Result<LanSyncReport, SyncError> {
    // Enforce ADR-0003 shields BEFORE applying ops!
    check_incoming_shields(db, &peer_delta.ops, &policy, approval, false)?;

    let mut snapshot_created = None;
    let pending_count = db.pending_sync_ops_count()?;
    let has_schema_op = peer_delta
        .ops
        .iter()
        .any(|o| o.kind == SyncOpKind::SchemaOp);
    if !peer_delta.ops.is_empty()
        && (has_schema_op
            || peer_delta.ops.len().saturating_add(pending_count) >= policy.snapshot_op_threshold)
    {
        snapshot_created = Some(db.create_sync_snapshot("lan")?);
    }

    // Persist verified blobs locally first (without falsely marking BYO-Storage `remote_present`!).
    let mut blobs_received = 0u64;
    for (_hash, mime, orig_name, data) in peer_delta.blobs {
        let _ = db.put_blob(&mime, orig_name.as_deref(), &data, None)?;
        blobs_received = blobs_received.saturating_add(1);
    }
    // Note: we do NOT call `record_remote_blob_manifest` (`remote_present = 1`) for LAN-only
    // transfers because those blobs may not exist on BYO cloud storage!
    let _ = peer_delta.blob_refs;

    let apply_res = db.apply_remote_ops(&peer_delta.ops)?;

    // Advance isolated LAN watermark ONLY when ops were actually delivered and seq > known_peer_seq,
    // and never blindly accept `max_seq > i64::MAX`!
    let max_hlc = peer_delta.ops.iter().map(|o| &o.hlc).max();
    if !peer_delta.ops.is_empty()
        && peer_delta.max_seq > known_peer_seq
        && i64::try_from(peer_delta.max_seq).is_ok()
    {
        db.update_peer_lan_watermark(peer_node, peer_delta.max_seq, max_hlc)?;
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

fn current_epoch_hour() -> u64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    secs / 3_600
}

fn compute_blind_tag_bytes(
    db_id: DatabaseId,
    sync_key: &SyncKey,
    epoch_hour: u64,
) -> [u8; BLIND_TAG_LEN] {
    let subkey = sync_key.derive_subkey(db_id, "mdns-discovery");
    let mut input = Vec::with_capacity(7 + 8);
    input.extend_from_slice(b"mdns-v1");
    input.extend_from_slice(&epoch_hour.to_be_bytes());
    let mac = blake3::keyed_hash(&subkey, &input);
    let mut out = [0u8; BLIND_TAG_LEN];
    out.copy_from_slice(&mac.as_bytes()[..BLIND_TAG_LEN]);
    out
}

fn compute_client_hello_auth(db_id: DatabaseId, sync_key: &SyncKey, ch_body: &[u8]) -> [u8; 32] {
    let auth_key = sync_key.derive_subkey(db_id, "lan-ch-auth");
    let mut h = blake3::Hasher::new_keyed(&auth_key);
    h.update(b"skra-lan-ch-auth-v2");
    h.update(ch_body);
    *h.finalize().as_bytes()
}

fn hash_transcript(client_hello: &[u8], server_hello_no_mac: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"skra-lan-transcript-v2");
    let ch_len = u32::try_from(client_hello.len()).unwrap_or(u32::MAX);
    let sh_len = u32::try_from(server_hello_no_mac.len()).unwrap_or(u32::MAX);
    h.update(&ch_len.to_be_bytes());
    h.update(client_hello);
    h.update(&sh_len.to_be_bytes());
    h.update(server_hello_no_mac);
    *h.finalize().as_bytes()
}

fn derive_lan_master_secret(
    db_id: DatabaseId,
    sync_key: &SyncKey,
    x25519_ss: &[u8; 32],
    mlkem_ss: &[u8; 32],
    transcript_hash: &[u8; 32],
) -> Zeroizing<[u8; 32]> {
    let auth_key = sync_key.derive_subkey(db_id, "lan-auth");
    let mut h = blake3::Hasher::new_keyed(&auth_key);
    h.update(b"skra-lan-pq-hybrid-v2");
    h.update(x25519_ss);
    h.update(mlkem_ss);
    h.update(transcript_hash);
    Zeroizing::new(*h.finalize().as_bytes())
}

fn compute_auth_mac(
    master: &[u8; 32],
    label: &[u8],
    transcript_hash: &[u8; 32],
    extra: &[u8],
) -> [u8; 32] {
    let mut h = blake3::Hasher::new_keyed(master);
    h.update(label);
    h.update(transcript_hash);
    h.update(extra);
    *h.finalize().as_bytes()
}

type SessionKeys = (
    Zeroizing<[u8; 32]>,
    Zeroizing<[u8; 32]>,
    Zeroizing<[u8; 15]>,
);

fn derive_session_keys(master: &[u8; 32]) -> SessionKeys {
    let c2s = Zeroizing::new(blake3::derive_key("skra-lan-session-c2s-v2", master));
    let s2c = Zeroizing::new(blake3::derive_key("skra-lan-session-s2c-v2", master));
    let salt_full = Zeroizing::new(blake3::derive_key("skra-lan-session-salt-v2", master));
    let mut salt = Zeroizing::new([0u8; 15]);
    salt.copy_from_slice(&salt_full[..15]);
    (c2s, s2c, salt)
}

fn build_frame_nonce(dir: u8, seq: u64, salt: &[u8; 15]) -> [u8; 24] {
    let mut nonce = [0u8; 24];
    nonce[0] = dir;
    nonce[1..9].copy_from_slice(&seq.to_be_bytes());
    nonce[9..24].copy_from_slice(salt);
    nonce
}

fn build_frame_aad(dir: u8, seq: u64, db_id: DatabaseId) -> [u8; 25] {
    let mut aad = [0u8; 25];
    aad[0] = dir;
    aad[1..9].copy_from_slice(&seq.to_be_bytes());
    aad[9..25].copy_from_slice(db_id.as_bytes());
    aad
}

fn write_raw_frame<W: Write>(stream: &mut W, payload: &[u8]) -> Result<(), SyncError> {
    if payload.len() > MAX_LAN_FRAME_BYTES {
        return Err(SyncError::ObjectTooLarge {
            max_bytes: MAX_LAN_FRAME_BYTES,
        });
    }
    let len = u32::try_from(payload.len())
        .map_err(|_| SyncError::LanProtocol("frame too large".to_owned()))?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(payload)?;
    stream.flush()?;
    Ok(())
}

fn read_raw_frame_bounded<R: Read>(stream: &mut R, max_len: usize) -> Result<Vec<u8>, SyncError> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = usize::try_from(u32::from_be_bytes(len_buf)).unwrap_or(usize::MAX);
    if len == 0 || len > max_len {
        return Err(SyncError::LanProtocol(format!(
            "invalid LAN frame length {len} (max {max_len})"
        )));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}
