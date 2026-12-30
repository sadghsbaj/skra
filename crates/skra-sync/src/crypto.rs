//! Post-quantum-safe symmetric E2EE envelopes (`XChaCha20-Poly1305` + `BLAKE3-KDF`),
//! `Argon2id` recovery key wrapping, QR/copy-code device pairing, and blind mDNS discovery tags.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), constant-time tag comparison via `subtle`,
//! and automatic secret zeroization on drop via `zeroize`.

use core::fmt;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand_core::{OsRng, RngCore};
use skra_model::{DatabaseId, NodeId};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::SyncError;

/// Fixed 4-byte magic prefix for versioned Skra E2EE envelopes.
pub const ENVELOPE_MAGIC: [u8; 4] = *b"SKRA";
/// Current E2EE envelope wire format version.
pub const ENVELOPE_VERSION: u16 = 1;
/// Fixed header size: magic (4) + version (2) + `suite_id` (2) + `XChaCha20` nonce (24) = 32 bytes.
pub const ENVELOPE_HEADER_LEN: usize = 32;
/// Poly1305 authentication tag size in bytes.
pub const AEAD_TAG_LEN: usize = 16;

const RECOVERY_MAGIC: [u8; 4] = *b"SKRR";
const RECOVERY_VERSION: u16 = 1;
const RECOVERY_HEADER_LEN: usize = 4 + 2 + 4 + 4 + 4 + 16 + 24; // 58 bytes
const RECOVERY_PREFIX: &str = "skra-recovery-v1:";
const PAIRING_PREFIX: &str = "skra-pair-v1:";
const PAIRING_VERSION: u8 = 1;

/// Crypto-agile cipher suite identifier carried in every envelope header (ADR-0003 §4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum CryptoSuite {
    /// `XChaCha20-Poly1305` (256-bit key, 192-bit nonce) with `BLAKE3` domain-separated KDF
    /// (128-bit post-quantum security against Grover's algorithm).
    XChaCha20Poly1305Blake3 = 1,
}

impl CryptoSuite {
    /// Parses a persisted 16-bit crypto suite identifier.
    #[must_use]
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(Self::XChaCha20Poly1305Blake3),
            _ => None,
        }
    }
}

/// Logical object class bound into both KDF context and AEAD Associated Data (AAD).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EnvelopeKind {
    /// Append-only OpLog batch (`ops/<node>/<seq>.enc`).
    OpBatch = 1,
    /// Immutable content-addressed attachment blob (`blobs/<2hex>/<64hex>.enc`).
    Blob = 2,
    /// Compacted checkpoint snapshot (`checkpoints/<id>.enc`).
    Checkpoint = 3,
}

impl EnvelopeKind {
    const fn domain_label(self) -> &'static str {
        match self {
            Self::OpBatch => "op-batch",
            Self::Blob => "blob",
            Self::Checkpoint => "checkpoint",
        }
    }
}

/// 256-bit per-database master encryption key (stored in OS keychain / Android Keystore).
///
/// Automatically zeroized on drop, compares in constant time, and redacts raw key bytes in `Debug`.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SyncKey([u8; 32]);

impl SyncKey {
    /// Generates a fresh cryptographically secure 256-bit random key from OS entropy.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(bytes.as_mut());
        Self(*bytes)
    }

    /// Constructs a [`SyncKey`] from 32 raw bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Returns a reference to the raw 32-byte key material.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Encodes the key as unpadded URL-safe Base64 wrapped in [`Zeroizing`] so secret key
    /// material is scrubbed from heap memory on drop.
    #[must_use]
    pub fn to_base64(&self) -> Zeroizing<String> {
        let mut out = Zeroizing::new(String::with_capacity(43));
        URL_SAFE_NO_PAD.encode_string(self.0, &mut out);
        out
    }

    /// Decodes a [`SyncKey`] from URL-safe Base64.
    ///
    /// # Errors
    /// Returns [`SyncError::Crypto`] if Base64 decoding fails or length is not 32 bytes.
    pub fn from_base64(encoded: &str) -> Result<Self, SyncError> {
        let trimmed = encoded.trim();
        // 32 bytes in unpadded base64url is always exactly 43 characters.
        if trimmed.len() != 43 {
            return Err(SyncError::Crypto(
                "sync key base64 must be exactly 43 characters (32 bytes)".to_owned(),
            ));
        }
        let raw = Zeroizing::new(
            URL_SAFE_NO_PAD
                .decode(trimmed)
                .map_err(|e| SyncError::Crypto(format!("invalid base64 sync key: {e}")))?,
        );
        if raw.len() != 32 {
            return Err(SyncError::Crypto(
                "sync key must be exactly 32 bytes".to_owned(),
            ));
        }
        let mut bytes = Zeroizing::new([0u8; 32]);
        bytes.copy_from_slice(&raw);
        Ok(Self(*bytes))
    }

    /// Safely reads a Base64-encoded [`SyncKey`] from a regular file (capped at 1 KiB, scrubbed
    /// on drop via [`Zeroizing`]). Returns `(key, insecure_permissions)` where `insecure_permissions`
    /// is `true` on Unix if group/other permission bits (`0o077`) are set.
    ///
    /// Opens directly with `O_NOFOLLOW | O_NONBLOCK` on Unix and validates metadata via `fstat`
    /// on the opened file descriptor to prevent TOCTOU symlink swaps and FIFO hangs.
    ///
    /// # Errors
    /// Returns [`SyncError::Io`] or [`SyncError::Crypto`] if the path is not a regular file,
    /// exceeds 1 KiB, or does not contain a valid key.
    pub fn read_from_file(path: &std::path::Path) -> Result<(Self, bool), SyncError> {
        use std::io::Read as _;

        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.custom_flags(
                crate::backend::libc_o_nofollow() | crate::backend::libc_o_nonblock(),
            );
        }
        #[cfg(not(unix))]
        {
            let pre_meta = std::fs::symlink_metadata(path)?;
            if pre_meta.file_type().is_symlink() || !pre_meta.is_file() {
                return Err(SyncError::Crypto(
                    "sync key path must be a regular file (not a symlink or FIFO)".to_owned(),
                ));
            }
        }

        #[expect(
            clippy::disallowed_methods,
            reason = "reads sync key file with O_NOFOLLOW | O_NONBLOCK, fstat regular-file check, and 1 KiB cap"
        )]
        let file = opts.open(path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(SyncError::Crypto(
                "sync key path must be a regular file (not a symlink or FIFO)".to_owned(),
            ));
        }
        if meta.len() > 1_024 {
            return Err(SyncError::Crypto(
                "sync key file exceeds maximum 1 KiB size".to_owned(),
            ));
        }
        #[cfg(unix)]
        let insecure_perms = {
            use std::os::unix::fs::PermissionsExt as _;
            (meta.permissions().mode() & 0o077) != 0
        };
        #[cfg(not(unix))]
        let insecure_perms = false;

        let mut buf = Zeroizing::new(String::with_capacity(1_025));
        file.take(1_025).read_to_string(&mut buf)?;
        if buf.len() > 1_024 {
            return Err(SyncError::Crypto(
                "sync key file exceeds maximum 1 KiB size".to_owned(),
            ));
        }
        let key = Self::from_base64(&buf)?;
        Ok((key, insecure_perms))
    }

    /// Safely writes this key as Base64 to a brand-new file (`O_EXCL`, mode `0600` on Unix)
    /// using [`Zeroizing`] buffers so no plaintext key lingers in heap memory.
    ///
    /// # Errors
    /// Returns [`SyncError::Io`] if the file already exists or cannot be written.
    pub fn write_to_new_file(&self, path: &std::path::Path) -> Result<(), SyncError> {
        use std::io::Write as _;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "writes new sync key exclusively with create_new(true) and Unix mode 0600"
        )]
        let mut f = opts.open(path)?;
        let encoded = self.to_base64();
        f.write_all(encoded.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        Ok(())
    }

    /// Derives a domain-separated 256-bit subkey bound to `db_id` and `purpose` via `BLAKE3`.
    #[must_use]
    pub fn derive_subkey(&self, db_id: DatabaseId, purpose: &str) -> Zeroizing<[u8; 32]> {
        let context = format!("skra-sync-v1:{purpose}:{}", db_id.to_hex32());
        Zeroizing::new(blake3::derive_key(&context, &self.0))
    }
}

impl fmt::Debug for SyncKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SyncKey([REDACTED])")
    }
}

impl PartialEq for SyncKey {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl Eq for SyncKey {}

/// Encrypts `plaintext` into a versioned, crypto-agile `XChaCha20-Poly1305` envelope bound to
/// `(db_id, kind, canonical_path)` via both BLAKE3 subkey derivation and AEAD AAD.
///
/// # Errors
/// Returns [`SyncError::Crypto`] if AEAD encryption fails.
pub fn encrypt_envelope(
    db_id: DatabaseId,
    key: &SyncKey,
    kind: EnvelopeKind,
    canonical_path: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>, SyncError> {
    let subkey = key.derive_subkey(db_id, kind.domain_label());
    let cipher = XChaCha20Poly1305::new(subkey.as_ref().into());

    let mut nonce_bytes = [0u8; 24];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from_slice(&nonce_bytes);

    let suite = CryptoSuite::XChaCha20Poly1305Blake3;
    let aad = build_envelope_aad(ENVELOPE_VERSION, suite as u16, db_id, kind, canonical_path);

    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| SyncError::Crypto("envelope AEAD encryption failed".to_owned()))?;

    let mut out = Vec::with_capacity(ENVELOPE_HEADER_LEN + ciphertext.len());
    out.extend_from_slice(&ENVELOPE_MAGIC);
    out.extend_from_slice(&ENVELOPE_VERSION.to_be_bytes());
    out.extend_from_slice(&(suite as u16).to_be_bytes());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Verifies header, crypto suite, AAD (`db_id`, `kind`, `canonical_path`), and Poly1305 tag,
/// returning the decrypted plaintext bytes.
///
/// # Errors
/// Returns [`SyncError::EnvelopeInvalid`] on bad magic/version/suite/truncation or
/// [`SyncError::Crypto`] on authentication failure (wrong key, tampered bytes, or swapped path).
pub fn decrypt_envelope(
    db_id: DatabaseId,
    key: &SyncKey,
    kind: EnvelopeKind,
    canonical_path: &str,
    envelope: &[u8],
) -> Result<Vec<u8>, SyncError> {
    if envelope.len() < ENVELOPE_HEADER_LEN + AEAD_TAG_LEN {
        return Err(SyncError::EnvelopeInvalid(
            "envelope truncated below minimum header + tag size".to_owned(),
        ));
    }
    if envelope[0..4] != ENVELOPE_MAGIC {
        return Err(SyncError::EnvelopeInvalid(
            "invalid envelope magic bytes".to_owned(),
        ));
    }
    let version = u16::from_be_bytes([envelope[4], envelope[5]]);
    if version != ENVELOPE_VERSION {
        return Err(SyncError::EnvelopeInvalid(format!(
            "unsupported envelope version {version}"
        )));
    }
    let suite_raw = u16::from_be_bytes([envelope[6], envelope[7]]);
    let Some(suite) = CryptoSuite::from_u16(suite_raw) else {
        return Err(SyncError::EnvelopeInvalid(format!(
            "unsupported crypto suite id {suite_raw}"
        )));
    };
    let nonce = XNonce::from_slice(&envelope[8..32]);
    let ciphertext = &envelope[32..];

    match suite {
        CryptoSuite::XChaCha20Poly1305Blake3 => {
            let subkey = key.derive_subkey(db_id, kind.domain_label());
            let cipher = XChaCha20Poly1305::new(subkey.as_ref().into());
            let aad = build_envelope_aad(version, suite_raw, db_id, kind, canonical_path);
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: ciphertext,
                        aad: &aad,
                    },
                )
                .map_err(|_| {
                    SyncError::Crypto(
                        "envelope authentication failed (wrong key, corrupted chunk, or path mismatch)"
                            .to_owned(),
                    )
                })
        }
    }
}

fn build_envelope_aad(
    version: u16,
    suite_id: u16,
    db_id: DatabaseId,
    kind: EnvelopeKind,
    canonical_path: &str,
) -> Vec<u8> {
    let path_bytes = canonical_path.as_bytes();
    let path_len = u32::try_from(path_bytes.len()).unwrap_or(u32::MAX);
    let mut aad = Vec::with_capacity(4 + 2 + 2 + 16 + 1 + 4 + path_bytes.len());
    aad.extend_from_slice(&ENVELOPE_MAGIC);
    aad.extend_from_slice(&version.to_be_bytes());
    aad.extend_from_slice(&suite_id.to_be_bytes());
    aad.extend_from_slice(db_id.as_bytes());
    aad.push(kind as u8);
    aad.extend_from_slice(&path_len.to_be_bytes());
    aad.extend_from_slice(path_bytes);
    aad
}

/// Configurable `Argon2id` cost parameters for passphrase-based recovery envelopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Argon2Params {
    /// Memory cost in KiB (production default: 65,536 KiB = 64 MiB).
    pub m_cost_kib: u32,
    /// Time cost / iterations (production default: 3).
    pub t_cost: u32,
    /// Parallelism lanes (production default: 1).
    pub p_cost: u32,
}

impl Argon2Params {
    /// OWASP / ADR-0003 recommended production defaults (`m=64 MiB, t=3, p=1`).
    #[must_use]
    pub const fn production() -> Self {
        Self {
            m_cost_kib: 65_536,
            t_cost: 3,
            p_cost: 1,
        }
    }

    /// Lightweight parameters for fast automated tests (`m=1 MiB, t=1, p=1`).
    #[must_use]
    pub const fn fast_for_tests() -> Self {
        Self {
            m_cost_kib: 1_024,
            t_cost: 1,
            p_cost: 1,
        }
    }

    fn validate(self) -> Result<Params, SyncError> {
        // Upper bounds prevent unauthenticated recovery-envelope DoS (max 128 MiB, t<=6,
        // p<=4, work product m*t <= 512 MiB-iterations — safe even on budget Android devices).
        let work = u64::from(self.m_cost_kib).saturating_mul(u64::from(self.t_cost));
        if !(1_024..=131_072).contains(&self.m_cost_kib)
            || !(1..=6).contains(&self.t_cost)
            || !(1..=4).contains(&self.p_cost)
            || work > 524_288
        {
            return Err(SyncError::Crypto(format!(
                "Argon2id parameters out of safe bounds: m={}, t={}, p={}",
                self.m_cost_kib, self.t_cost, self.p_cost
            )));
        }
        Params::new(self.m_cost_kib, self.t_cost, self.p_cost, Some(32))
            .map_err(|e| SyncError::Crypto(format!("invalid Argon2id params: {e}")))
    }
}

impl Default for Argon2Params {
    fn default() -> Self {
        Self::production()
    }
}

/// Wraps `(db_id, sync_key)` in a passphrase-protected `Argon2id` + `XChaCha20-Poly1305`
/// recovery string (`skra-recovery-v1:...`) for disaster recovery from BYO cloud storage.
///
/// # Errors
/// Returns [`SyncError::Crypto`] if passphrase is empty, parameters are invalid, or KDF/AEAD fails.
pub fn encrypt_recovery_envelope(
    db_id: DatabaseId,
    sync_key: &SyncKey,
    passphrase: &str,
    params: Argon2Params,
) -> Result<String, SyncError> {
    if passphrase.is_empty() {
        return Err(SyncError::Crypto(
            "recovery passphrase cannot be empty".to_owned(),
        ));
    }
    let argon_params = params.validate()?;

    let mut salt = [0u8; 16];
    let mut nonce_bytes = [0u8; 24];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce_bytes);

    let mut kek = Zeroizing::new([0u8; 32]);
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon_params);
    argon
        .hash_password_into(passphrase.as_bytes(), &salt, kek.as_mut())
        .map_err(|e| SyncError::Crypto(format!("Argon2id derivation failed: {e}")))?;

    let mut header = Vec::with_capacity(RECOVERY_HEADER_LEN);
    header.extend_from_slice(&RECOVERY_MAGIC);
    header.extend_from_slice(&RECOVERY_VERSION.to_be_bytes());
    header.extend_from_slice(&params.m_cost_kib.to_be_bytes());
    header.extend_from_slice(&params.t_cost.to_be_bytes());
    header.extend_from_slice(&params.p_cost.to_be_bytes());
    header.extend_from_slice(&salt);
    header.extend_from_slice(&nonce_bytes);

    let mut plaintext = Zeroizing::new([0u8; 48]);
    plaintext[..16].copy_from_slice(db_id.as_bytes());
    plaintext[16..48].copy_from_slice(sync_key.as_bytes());

    let cipher = XChaCha20Poly1305::new(kek.as_ref().into());
    let ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext.as_ref(),
                aad: &header,
            },
        )
        .map_err(|_| SyncError::Crypto("recovery envelope encryption failed".to_owned()))?;

    let mut full = Vec::with_capacity(header.len() + ct.len());
    full.extend_from_slice(&header);
    full.extend_from_slice(&ct);
    Ok(format!("{RECOVERY_PREFIX}{}", URL_SAFE_NO_PAD.encode(full)))
}

/// Unwraps a passphrase-protected recovery string (`skra-recovery-v1:...`), returning
/// `(db_id, sync_key)`.
///
/// # Errors
/// Returns [`SyncError::EnvelopeInvalid`] on format errors or [`SyncError::Crypto`] on wrong passphrase.
pub fn decrypt_recovery_envelope(
    recovery_code: &str,
    passphrase: &str,
) -> Result<(DatabaseId, SyncKey), SyncError> {
    let body = recovery_code
        .trim()
        .strip_prefix(RECOVERY_PREFIX)
        .ok_or_else(|| {
            SyncError::EnvelopeInvalid("missing `skra-recovery-v1:` prefix".to_owned())
        })?;
    // Exact decoded size is 122 bytes (58 header + 48 payload + 16 tag) -> 163 base64url chars.
    if body.len() != 163 {
        return Err(SyncError::EnvelopeInvalid(
            "unexpected recovery envelope length".to_owned(),
        ));
    }
    let raw = URL_SAFE_NO_PAD
        .decode(body)
        .map_err(|e| SyncError::EnvelopeInvalid(format!("invalid recovery base64: {e}")))?;
    if raw.len() != RECOVERY_HEADER_LEN + 48 + AEAD_TAG_LEN {
        return Err(SyncError::EnvelopeInvalid(
            "unexpected recovery envelope length".to_owned(),
        ));
    }
    if raw[0..4] != RECOVERY_MAGIC {
        return Err(SyncError::EnvelopeInvalid(
            "invalid recovery magic".to_owned(),
        ));
    }
    let version = u16::from_be_bytes([raw[4], raw[5]]);
    if version != RECOVERY_VERSION {
        return Err(SyncError::EnvelopeInvalid(format!(
            "unsupported recovery version {version}"
        )));
    }
    let params = Argon2Params {
        m_cost_kib: u32::from_be_bytes([raw[6], raw[7], raw[8], raw[9]]),
        t_cost: u32::from_be_bytes([raw[10], raw[11], raw[12], raw[13]]),
        p_cost: u32::from_be_bytes([raw[14], raw[15], raw[16], raw[17]]),
    };
    let argon_params = params.validate()?;
    let salt = &raw[18..34];
    let nonce = XNonce::from_slice(&raw[34..58]);
    let header = &raw[0..RECOVERY_HEADER_LEN];
    let ct = &raw[RECOVERY_HEADER_LEN..];

    let mut kek = Zeroizing::new([0u8; 32]);
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon_params);
    argon
        .hash_password_into(passphrase.as_bytes(), salt, kek.as_mut())
        .map_err(|e| SyncError::Crypto(format!("Argon2id derivation failed: {e}")))?;

    let cipher = XChaCha20Poly1305::new(kek.as_ref().into());
    let pt = Zeroizing::new(
        cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ct,
                    aad: header,
                },
            )
            .map_err(|_| {
                SyncError::Crypto(
                    "recovery decryption failed (wrong passphrase or corrupted)".to_owned(),
                )
            })?,
    );
    let db_id = DatabaseId::from_slice(&pt[0..16])?;
    let mut key_bytes = Zeroizing::new([0u8; 32]);
    key_bytes.copy_from_slice(&pt[16..48]);
    Ok((db_id, SyncKey::from_bytes(*key_bytes)))
}

/// Zero-knowledge device-pairing payload encoded for QR codes or desktop copy-paste
/// (`skra-pair-v1:<base64url>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingPayload {
    /// Target database identifier.
    pub db_id: DatabaseId,
    /// Shared 256-bit E2EE master key.
    pub sync_key: SyncKey,
    /// Issuing device `NodeId`.
    pub issuer_node_id: NodeId,
    /// Creation timestamp (UTC ms).
    pub created_at_ms: i64,
}

impl PairingPayload {
    /// Encodes this pairing payload into a compact, checksummed `skra-pair-v1:...` string
    /// wrapped in [`Zeroizing`] so the embedded 256-bit key is scrubbed on drop.
    #[must_use]
    pub fn encode(&self) -> Zeroizing<String> {
        let node_bytes = self.issuer_node_id.as_str().as_bytes();
        let node_len = u8::try_from(node_bytes.len()).unwrap_or(0);
        let mut buf = Zeroizing::new(Vec::with_capacity(
            1 + 16 + 32 + 8 + 1 + usize::from(node_len) + 16,
        ));
        buf.push(PAIRING_VERSION);
        buf.extend_from_slice(self.db_id.as_bytes());
        buf.extend_from_slice(self.sync_key.as_bytes());
        buf.extend_from_slice(&self.created_at_ms.to_be_bytes());
        buf.push(node_len);
        buf.extend_from_slice(&node_bytes[..usize::from(node_len)]);

        let mac_key = Zeroizing::new(blake3::derive_key(
            "skra-pair-checksum-v1",
            self.sync_key.as_bytes(),
        ));
        let tag = blake3::keyed_hash(&mac_key, &buf);
        buf.extend_from_slice(&tag.as_bytes()[..16]);
        let mut out = Zeroizing::new(String::with_capacity(
            PAIRING_PREFIX.len() + 200.max(buf.len().div_ceil(3).saturating_mul(4)),
        ));
        out.push_str(PAIRING_PREFIX);
        URL_SAFE_NO_PAD.encode_string(&*buf, &mut out);
        out
    }

    /// Decodes and verifies a `skra-pair-v1:...` string in constant time.
    ///
    /// # Errors
    /// Returns [`SyncError::InvalidPairingCode`] on format, length, UTF-8, or checksum errors.
    pub fn decode(raw_code: &str) -> Result<Self, SyncError> {
        let body = raw_code
            .trim()
            .strip_prefix(PAIRING_PREFIX)
            .ok_or_else(|| {
                SyncError::InvalidPairingCode("missing `skra-pair-v1:` prefix".to_owned())
            })?;
        // Bounded pre-decode check: min 74 B (99 b64 chars), max 138 B (184 b64 chars for 64B NodeId).
        if !(99..=184).contains(&body.len()) {
            return Err(SyncError::InvalidPairingCode(
                "pairing code length out of bounds".to_owned(),
            ));
        }
        let raw = Zeroizing::new(
            URL_SAFE_NO_PAD
                .decode(body)
                .map_err(|e| SyncError::InvalidPairingCode(format!("invalid base64: {e}")))?,
        );
        if raw.len() < 74 {
            return Err(SyncError::InvalidPairingCode(
                "pairing code too short".to_owned(),
            ));
        }
        if raw[0] != PAIRING_VERSION {
            return Err(SyncError::InvalidPairingCode(format!(
                "unsupported pairing version {}",
                raw[0]
            )));
        }
        let node_len = usize::from(raw[57]);
        let expected_len = 58 + node_len + 16;
        if raw.len() != expected_len {
            return Err(SyncError::InvalidPairingCode(
                "pairing code length mismatch".to_owned(),
            ));
        }

        let db_id = DatabaseId::from_slice(&raw[1..17])
            .map_err(|e| SyncError::InvalidPairingCode(e.to_string()))?;
        let mut key_bytes = Zeroizing::new([0u8; 32]);
        key_bytes.copy_from_slice(&raw[17..49]);
        let sync_key = SyncKey::from_bytes(*key_bytes);

        let payload_without_tag = &raw[..58 + node_len];
        let provided_tag = &raw[58 + node_len..];
        let mac_key = Zeroizing::new(blake3::derive_key(
            "skra-pair-checksum-v1",
            sync_key.as_bytes(),
        ));
        let expected_hash = blake3::keyed_hash(&mac_key, payload_without_tag);
        if !bool::from(provided_tag.ct_eq(&expected_hash.as_bytes()[..16])) {
            return Err(SyncError::InvalidPairingCode(
                "pairing checksum verification failed".to_owned(),
            ));
        }

        let created_at_ms = i64::from_be_bytes([
            raw[49], raw[50], raw[51], raw[52], raw[53], raw[54], raw[55], raw[56],
        ]);
        if created_at_ms <= 0 {
            return Err(SyncError::InvalidPairingCode(
                "pairing code timestamp must be positive".to_owned(),
            ));
        }
        let node_str = std::str::from_utf8(&raw[58..58 + node_len])
            .map_err(|_| SyncError::InvalidPairingCode("invalid UTF-8 node_id".to_owned()))?;
        let issuer_node_id = NodeId::new(node_str)
            .ok_or_else(|| SyncError::InvalidPairingCode("invalid issuer node_id".to_owned()))?;

        Ok(Self {
            db_id,
            sync_key,
            issuer_node_id,
            created_at_ms,
        })
    }

    /// Decodes a pairing code AND enforces an expiry window (`max_age_ms`) and small future-skew
    /// bound (5 minutes) against `now_ms`.
    ///
    /// # Errors
    /// Returns [`SyncError::InvalidPairingCode`] if malformed, expired, or too far in the future.
    pub fn decode_with_max_age(
        raw_code: &str,
        now_ms: i64,
        max_age_ms: i64,
    ) -> Result<Self, SyncError> {
        let parsed = Self::decode(raw_code)?;
        let future_skew_ms = 5 * 60 * 1_000i64;
        if parsed.created_at_ms > now_ms.saturating_add(future_skew_ms) {
            return Err(SyncError::InvalidPairingCode(
                "pairing code timestamp is too far in the future".to_owned(),
            ));
        }
        if now_ms.saturating_sub(parsed.created_at_ms) > max_age_ms {
            return Err(SyncError::InvalidPairingCode(
                "pairing code has expired".to_owned(),
            ));
        }
        Ok(parsed)
    }
}

/// Computes an anonymous, hourly-rotating blind discovery tag for local Wi-Fi `mdns-sd`
/// announcements so database names and static identifiers are never broadcast in plaintext.
#[must_use]
pub fn blind_discovery_tag(db_id: DatabaseId, key: &SyncKey, epoch_hour: u64) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let subkey = key.derive_subkey(db_id, "mdns-discovery");
    let mut input = Vec::with_capacity(7 + 8);
    input.extend_from_slice(b"mdns-v1");
    input.extend_from_slice(&epoch_hour.to_be_bytes());
    let mac = blake3::keyed_hash(&subkey, &input);
    let mut hex = String::with_capacity(32);
    for &b in &mac.as_bytes()[..16] {
        hex.push(char::from(HEX[usize::from(b >> 4)]));
        hex.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    hex
}

/// Computes the 3-hour sliding window `[epoch_hour - 1, epoch_hour, epoch_hour + 1]` of blind
/// discovery tags so devices with minor clock skew across hour boundaries still discover each other.
#[must_use]
pub fn blind_discovery_tags_window(
    db_id: DatabaseId,
    key: &SyncKey,
    epoch_hour: u64,
) -> [String; 3] {
    [
        blind_discovery_tag(db_id, key, epoch_hour.saturating_sub(1)),
        blind_discovery_tag(db_id, key, epoch_hour),
        blind_discovery_tag(db_id, key, epoch_hour.saturating_add(1)),
    ]
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    fn sync_key_read_from_file_enforces_size_and_roundtrip() {
        let Ok(tmp) = tempfile::TempDir::new() else {
            return;
        };
        let key = SyncKey::generate();
        let key_path = tmp.path().join("sync.key");
        assert!(key.write_to_new_file(&key_path).is_ok());

        let loaded = SyncKey::read_from_file(&key_path);
        assert!(loaded.is_ok());
        if let Ok((loaded_key, insecure)) = loaded {
            assert_eq!(loaded_key, key);
            assert!(!insecure);
        }

        let big_path = tmp.path().join("big.key");
        if std::fs::write(&big_path, vec![b'a'; 1_025]).is_ok() {
            assert!(matches!(
                SyncKey::read_from_file(&big_path),
                Err(SyncError::Crypto(_))
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn sync_key_read_from_file_rejects_symlink_and_fifo_without_blocking() {
        let Ok(tmp) = tempfile::TempDir::new() else {
            return;
        };
        let key = SyncKey::generate();
        let real_path = tmp.path().join("real.key");
        assert!(key.write_to_new_file(&real_path).is_ok());

        let link_path = tmp.path().join("link.key");
        if std::os::unix::fs::symlink(&real_path, &link_path).is_ok() {
            assert!(
                SyncKey::read_from_file(&link_path).is_err(),
                "symlink key path must be rejected by O_NOFOLLOW"
            );
        }

        let fifo_path = tmp.path().join("fifo.key");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status();
        if matches!(status, Ok(s) if s.success()) {
            assert!(
                matches!(
                    SyncKey::read_from_file(&fifo_path),
                    Err(SyncError::Crypto(_))
                ),
                "FIFO key path must be rejected without blocking"
            );
        }
    }
}
