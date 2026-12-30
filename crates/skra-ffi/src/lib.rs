//! Coarse-grained FFI facade for native Android (Kotlin / Jetpack Compose via `UniFFI`).
//!
//! All calls crossing the FFI boundary are coarse-grained (batched viewport windows,
//! full Dashboard Render-IR envelopes, or high-level commands) rather than per-cell lookups.
//! Errors carry typed [`FfiErrorCode`] enums and structured [`FfiErrorParam`] lists for native
//! client localization (`strings.xml` / TypeScript i18n).

uniffi::setup_scaffolding!();

pub mod dto;
pub mod error;
pub mod exchange_ops;
mod fs_guard;
pub mod session;
pub mod sync_ops;

pub use dto::{
    FfiChartTheme, FfiCommandBatchResult, FfiConflictResolution, FfiExportFormat, FfiImportFormat,
    FfiLocale, FfiPairingInfo, FfiQueryContext, FfiSyncBlobMode, FfiSyncSummary, FfiViewportClass,
};
pub use error::{FfiError, FfiErrorCode, FfiErrorParam};
pub use session::{FfiCancelToken, SkraSession};
pub use sync_ops::{
    decode_pairing_payload_to_key_file, encode_pairing_payload_from_key_file,
    generate_sync_key_file,
};

/// Semantic FFI protocol version exposed to native clients.
pub const FFI_PROTOCOL_VERSION: u32 = 1;

/// Returns the current FFI protocol version.
#[uniffi::export]
#[must_use]
pub fn protocol_version() -> u32 {
    FFI_PROTOCOL_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_positive() {
        assert_eq!(protocol_version(), FFI_PROTOCOL_VERSION);
        assert!(protocol_version() >= 1);
    }
}
