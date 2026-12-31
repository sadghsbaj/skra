//! Motion grammar primitives derived from `schemas/generated/tokens.rs` (Spec 09 §5, Spec 10 §4).
//!
//! - Standard transitions (tabs, views, settings): crisp Cubic-Bezier curves (180–260 ms).
//! - Targeted physics (drawers, collapsibles, drag settle, hold-to-delete): Spring configs
//!   derived from generated `SpringToken`s.
//! - Every helper explicitly honors `reduced_motion` (short 120–150 ms opacity-only fades or
//!   zero-displacement immediate transitions).

use std::time::Duration;

use gpui_kit::SpringConfig;

use crate::theme::palette::generated::{SpringToken, motion};

/// Standard Cubic-Bezier view/tab transition duration (220 ms) when full motion is active.
pub const STANDARD_TRANSITION_MS: u64 = 220;

/// Calm opacity-only fade duration (150 ms) used for validation/transition states under
/// `Reduced Motion` (Spec 10 §4).
pub const REDUCED_FADE_MS: u64 = 150;

/// Validation pulse duration (400 ms, 1–2 subtle ring pulses on failed commit, Spec 10 §4).
pub const VALIDATION_PULSE_MS: u64 = 400;

/// Shift-free inline calculation preview pill fade/slide duration (120 ms, Spec 10 §3).
pub const CALC_PILL_MS: u64 = 120;

/// Stagger delay per item (35 ms) for small collapsible groups / dashboard cards (4–8 items).
pub const STAGGER_STEP_MS: u64 = 35;

/// Converts a generated [`SpringToken`] (`stiffness`, `damping_ratio`) into a physical GPUI
/// [`SpringConfig`] (`mass = 1.0`, `damping = 2 * zeta * sqrt(k)`).
#[must_use]
pub fn spring_from_token(token: SpringToken) -> SpringConfig {
    let k = if token.stiffness.is_finite() {
        token.stiffness.clamp(1.0, 10_000.0)
    } else {
        300.0
    };
    let zeta = if token.damping_ratio.is_finite() {
        token.damping_ratio.clamp(0.1, 2.0)
    } else {
        0.85
    };
    let damping = 2.0 * zeta * k.sqrt();
    SpringConfig::new(k, damping, 1.0)
}

/// Default spatial spring (drawers, split panes, drag settle).
#[must_use]
pub fn spatial_default() -> SpringConfig {
    spring_from_token(motion::spatial::DEFAULT)
}

/// Snappy spatial spring (small collapsible sections, toggles).
#[must_use]
pub fn spatial_fast() -> SpringConfig {
    spring_from_token(motion::spatial::FAST)
}

/// Tactile, visibly lively spring (`stiffness = 300`, `damping_ratio = 0.68`) for larger
/// drawers and expressive demos (automatically bypassed when `cx.reduce_motion()` is active).
#[must_use]
pub fn spatial_expressive() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 300.0,
        damping_ratio: 0.68,
        duration_ms_fallback: 320,
    })
}

/// Crisp precision spring (`stiffness = 560`, `damping_ratio = 0.84`, ~195 ms settle with
/// sub-1% micro-settle) for `SegmentedControl` pills, `Switch` thumbs, `Slider` jumps, and
/// `Checkbox` vertex morphs.
#[must_use]
pub fn spatial_control() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 560.0,
        damping_ratio: 0.84,
        duration_ms_fallback: 195,
    })
}

/// Fast critically-damped retraction spring (`stiffness = 980`, `damping_ratio = 1.0`, ~105 ms,
/// zero undershoot) for snappy uncheck/exit transitions.
#[must_use]
pub fn spatial_exit() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 980.0,
        damping_ratio: 1.0,
        duration_ms_fallback: 110,
    })
}

/// Snappy critically-damped overlay spring (`stiffness = 640`, `damping_ratio = 0.92`, ~160 ms,
/// zero bounce) for `DropdownMenu`, `Select`, and `Morph Submenu` height/slide transitions.
#[must_use]
pub fn spatial_overlay() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 640.0,
        damping_ratio: 0.92,
        duration_ms_fallback: 160,
    })
}

/// Smooth stack spring (`stiffness = 460`, `damping_ratio = 0.86`, ~220 ms) for `Toast`
/// entrance and stack reflow transitions.
#[must_use]
pub fn spatial_toast() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 460.0,
        damping_ratio: 0.86,
        duration_ms_fallback: 220,
    })
}

/// Default effects spring (color, glow, subtle highlight pulse).
#[must_use]
pub fn effects_default() -> SpringConfig {
    spring_from_token(motion::effects::DEFAULT)
}

/// Critically-damped micro-transition spring (`k = 720, ζ = 1.0`, ~`115 ms`, zero overshoot)
/// for every interactive color, border, opacity, and hover/press/focus state change.
#[must_use]
pub fn effects_transition() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 720.0,
        damping_ratio: 1.0,
        duration_ms_fallback: 115,
    })
}

/// Returns the effective transition duration, honoring `reduced_motion`.
#[must_use]
pub const fn transition_duration(full_ms: u64, reduced_motion: bool) -> Duration {
    if reduced_motion {
        Duration::from_millis(motion::REDUCED_MOTION_DURATION_MS as u64)
    } else {
        Duration::from_millis(full_ms)
    }
}

/// Returns the effective validation attention duration (400 ms pulse vs. 150 ms calm fade).
#[must_use]
pub const fn validation_feedback_duration(reduced_motion: bool) -> Duration {
    if reduced_motion {
        Duration::from_millis(REDUCED_FADE_MS)
    } else {
        Duration::from_millis(VALIDATION_PULSE_MS)
    }
}

/// Standard `ease-out-cubic` (`1 - (1 - t)^3`) clamped to `0.0..=1.0`.
#[must_use]
pub fn ease_out_cubic(t: f32) -> f32 {
    if !t.is_finite() {
        return 0.0;
    }
    let c = t.clamp(0.0, 1.0);
    let inv = 1.0 - c;
    1.0 - inv * inv * inv
}

/// Crisp `ease-in-out-cubic` clamped to `0.0..=1.0`.
#[must_use]
pub fn ease_in_out_cubic(t: f32) -> f32 {
    if !t.is_finite() {
        return 0.0;
    }
    let c = t.clamp(0.0, 1.0);
    if c < 0.5 {
        4.0 * c * c * c
    } else {
        1.0 - (-2.0 * c + 2.0).powi(3) * 0.5
    }
}

/// Evaluates the subtle validation ring pulse intensity (`0.0..=1.0`) over normalized progress `t`.
///
/// - Under full motion: **two** smooth decaying ring pulses (`sin(t * TAU).abs()`) peaking at
///   `t = 0.25` and `t = 0.75` and decaying cleanly to `0.0` at `t = 1.0` (the caller then rests
///   on the calm static error border).
/// - Under `reduced_motion`: single calm monotonic fade-in (`0.0 -> 1.0`) for the static error
///   border with zero oscillation.
#[must_use]
pub fn validation_pulse_alpha(t: f32, reduced_motion: bool) -> f32 {
    if !t.is_finite() {
        return 0.0;
    }
    let c = t.clamp(0.0, 1.0);
    if reduced_motion {
        return ease_out_cubic(c);
    }
    let wave = (c * core::f32::consts::TAU).sin().abs();
    let envelope = 1.0 - 0.35 * c;
    (wave * envelope).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubic_curves_and_reduced_motion_durations_behave_deterministically() {
        assert!((ease_out_cubic(0.0) - 0.0).abs() < f32::EPSILON);
        assert!((ease_out_cubic(1.0) - 1.0).abs() < f32::EPSILON);
        assert!(ease_out_cubic(0.5) > 0.5);

        assert!((ease_in_out_cubic(0.0) - 0.0).abs() < f32::EPSILON);
        assert!((ease_in_out_cubic(0.5) - 0.5).abs() < 1e-6);
        assert!((ease_in_out_cubic(1.0) - 1.0).abs() < f32::EPSILON);

        assert_eq!(
            transition_duration(STANDARD_TRANSITION_MS, false),
            Duration::from_millis(220)
        );
        assert_eq!(
            transition_duration(STANDARD_TRANSITION_MS, true),
            Duration::from_millis(u64::from(motion::REDUCED_MOTION_DURATION_MS))
        );
        assert_eq!(
            validation_feedback_duration(false),
            Duration::from_millis(400)
        );
        assert_eq!(
            validation_feedback_duration(true),
            Duration::from_millis(150)
        );
    }

    #[test]
    fn reduced_motion_pulse_is_monotonic_without_oscillation() {
        let samples = [0.0_f32, 0.25, 0.5, 0.75, 1.0];
        let mut prev = -1.0_f32;
        for t in samples {
            let val = validation_pulse_alpha(t, true);
            assert!(val >= prev, "reduced motion fade must be monotonic");
            prev = val;
        }
        assert!(validation_pulse_alpha(0.25, false) > 0.85);
        assert!(validation_pulse_alpha(0.5, false) < 1e-5);
        assert!(validation_pulse_alpha(0.75, false) > 0.65);
        assert!(validation_pulse_alpha(1.0, false) < 1e-5);
    }
}
