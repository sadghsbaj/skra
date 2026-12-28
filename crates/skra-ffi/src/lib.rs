//! Coarse-grained FFI facade for native Android (Kotlin / Jetpack Compose via `UniFFI`).
//!
//! All calls crossing the FFI boundary must be coarse-grained (batched viewport windows
//! or high-level commands) rather than per-cell lookups.

/// Semantic FFI protocol version exposed to native clients.
pub const FFI_PROTOCOL_VERSION: u32 = 1;

/// Returns the current FFI protocol version.
#[must_use]
pub const fn protocol_version() -> u32 {
    FFI_PROTOCOL_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_positive() {
        assert!(protocol_version() >= 1);
    }
}
