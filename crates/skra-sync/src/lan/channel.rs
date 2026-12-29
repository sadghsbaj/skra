//! Authenticated, forward-secret Hybrid Post-Quantum (`X25519 + ML-KEM-768`) framed LAN
//! transport channel with strict monotonic counters and fail-closed error poisoning.

use std::io::{Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use fips203::ml_kem_768;
use fips203::traits::{Decaps, Encaps, KeyGen, SerDes};
use rand_core::{OsRng, RngCore};
use skra_model::{DatabaseId, NodeId};
use subtle::ConstantTimeEq;
use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey};
use zeroize::Zeroizing;

use crate::crypto::{AEAD_TAG_LEN, SyncKey};
use crate::error::SyncError;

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

/// Authenticated, forward-secret Hybrid PQ (`X25519 + ML-KEM-768`) framed LAN session.
///
/// Fails closed (`poisoned = true`) on ANY I/O or AEAD failure so a partial write or
/// authentication error can NEVER cause nonce reuse or silent stream desynchronization.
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
    poisoned: bool,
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
            poisoned: false,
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
            poisoned: false,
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
    /// Advances `send_seq` BEFORE `write_raw_frame` and poisons the channel on ANY I/O or AEAD
    /// error so a partial write can NEVER cause AEAD nonce reuse.
    ///
    /// # Errors
    /// Returns [`SyncError::LanProtocol`], [`SyncError::ObjectTooLarge`], [`SyncError::Crypto`],
    /// or [`SyncError::Io`].
    pub fn send_encrypted(&mut self, plaintext: &[u8]) -> Result<(), SyncError> {
        if self.poisoned {
            return Err(SyncError::LanProtocol(
                "LAN channel poisoned after prior error".to_owned(),
            ));
        }
        let max_pt = MAX_LAN_FRAME_BYTES.saturating_sub(AEAD_TAG_LEN);
        if plaintext.len() > max_pt {
            return Err(SyncError::ObjectTooLarge {
                max_bytes: MAX_LAN_FRAME_BYTES,
            });
        }
        let seq = self.send_seq;
        let Some(next_seq) = seq.checked_add(1) else {
            self.poisoned = true;
            return Err(SyncError::Crypto("LAN frame counter overflow".to_owned()));
        };
        let nonce = build_frame_nonce(self.send_dir, seq, &self.session_salt);
        let aad = build_frame_aad(self.send_dir, seq, self.db_id);
        let cipher = XChaCha20Poly1305::new(self.send_key.as_ref().into());
        let Ok(ct) = cipher.encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        ) else {
            self.poisoned = true;
            return Err(SyncError::Crypto("LAN frame encryption failed".to_owned()));
        };
        // Burn the nonce BEFORE writing to the stream so partial writes can never reuse it.
        self.send_seq = next_seq;
        if let Err(err) = write_raw_frame(&mut self.stream, &ct) {
            self.poisoned = true;
            return Err(err);
        }
        Ok(())
    }

    /// Reads and authenticates the next encrypted message frame, rejecting replays/tampering
    /// and poisoning the channel on ANY I/O or AEAD error.
    ///
    /// # Errors
    /// Returns [`SyncError::LanProtocol`], [`SyncError::Crypto`], or [`SyncError::Io`].
    pub fn recv_encrypted(&mut self) -> Result<Vec<u8>, SyncError> {
        if self.poisoned {
            return Err(SyncError::LanProtocol(
                "LAN channel poisoned after prior error".to_owned(),
            ));
        }
        let seq = self.recv_seq;
        let Some(next_seq) = seq.checked_add(1) else {
            self.poisoned = true;
            return Err(SyncError::Crypto("LAN frame counter overflow".to_owned()));
        };
        let ct = match read_raw_frame_bounded(&mut self.stream, MAX_LAN_FRAME_BYTES) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.poisoned = true;
                return Err(err);
            }
        };
        let nonce = build_frame_nonce(self.recv_dir, seq, &self.session_salt);
        let aad = build_frame_aad(self.recv_dir, seq, self.db_id);
        let cipher = XChaCha20Poly1305::new(self.recv_key.as_ref().into());
        let Ok(pt) = cipher.decrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &ct,
                aad: &aad,
            },
        ) else {
            self.poisoned = true;
            return Err(SyncError::Crypto(
                "LAN frame authentication failed".to_owned(),
            ));
        };
        self.recv_seq = next_seq;
        Ok(pt)
    }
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
