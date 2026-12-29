//! Authenticated Hybrid Post-Quantum LAN-P2P sync protocol (`X25519` + NIST FIPS 203
//! `ML-KEM-768` + pre-KEM `SyncKey`-bound `ClientHello` authenticator + mutual transcript MAC +
//! directional `XChaCha20-Poly1305` framing with strict monotonic counters and fail-closed
//! channel poisoning).

mod channel;
mod protocol;

pub use channel::PqLanChannel;
pub use protocol::{LanSyncReport, sync_lan_initiator, sync_lan_responder};
