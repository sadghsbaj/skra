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
    FfiInlineCalcResult, FfiInlineCalcStatus, FfiLocale, FfiPairingInfo, FfiQueryContext,
    FfiSyncBlobMode, FfiSyncSummary, FfiViewportClass,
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

/// Evaluates a numeric field input string as either a plain locale-formatted number or a
/// bounded exact-`Decimal` inline arithmetic expression (`+`, `-`, `*`, `/`, `()`).
#[uniffi::export]
#[allow(clippy::needless_pass_by_value)]
#[must_use]
pub fn evaluate_inline_calc(
    input: String,
    locale: FfiLocale,
    target_scale: u8,
) -> FfiInlineCalcResult {
    FfiInlineCalcResult::from_render(skra_render::evaluate_inline_calc(
        &input,
        locale.into_model(),
        target_scale,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_positive() {
        assert_eq!(protocol_version(), FFI_PROTOCOL_VERSION);
        assert!(protocol_version() >= 1);
    }

    #[test]
    fn evaluate_inline_calc_handles_en_and_de_inputs() {
        let de_expr = evaluate_inline_calc("=120*1,19".to_owned(), FfiLocale::De, 2);
        assert_eq!(
            de_expr,
            FfiInlineCalcResult {
                status: FfiInlineCalcStatus::Evaluated,
                canonical_value: Some("142.80".to_owned()),
                formatted_preview: Some("142,80".to_owned()),
                error_code: None,
            }
        );

        let en_expr = evaluate_inline_calc("1,200.50 + 19.50".to_owned(), FfiLocale::En, 2);
        assert_eq!(
            en_expr,
            FfiInlineCalcResult {
                status: FfiInlineCalcStatus::Evaluated,
                canonical_value: Some("1220.00".to_owned()),
                formatted_preview: Some("1,220.00".to_owned()),
                error_code: None,
            }
        );

        let plain_de = evaluate_inline_calc("-1.200,50".to_owned(), FfiLocale::De, 2);
        assert_eq!(
            plain_de,
            FfiInlineCalcResult {
                status: FfiInlineCalcStatus::PlainNumber,
                canonical_value: Some("-1200.50".to_owned()),
                formatted_preview: None,
                error_code: None,
            }
        );

        let empty = evaluate_inline_calc("   ".to_owned(), FfiLocale::En, 2);
        assert_eq!(
            empty,
            FfiInlineCalcResult {
                status: FfiInlineCalcStatus::Empty,
                canonical_value: None,
                formatted_preview: None,
                error_code: None,
            }
        );

        let div_zero = evaluate_inline_calc("10/0".to_owned(), FfiLocale::En, 2);
        assert_eq!(
            div_zero,
            FfiInlineCalcResult {
                status: FfiInlineCalcStatus::Error,
                canonical_value: None,
                formatted_preview: None,
                error_code: Some("division_by_zero".to_owned()),
            }
        );
    }
}
