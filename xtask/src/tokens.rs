//! Pure-Rust OKLCH design token parser, sRGB gamut-mapped converter, and deterministic
//! code generator for CSS (`schemas/generated/tokens.css`), Jetpack Compose
//! (`schemas/generated/SkraTokens.kt`), and native Rust/GPUI (`schemas/generated/tokens.rs`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use serde::Deserialize;

const TOKENS_JSON_REL: &str = "schemas/tokens/design-tokens.json";
const GENERATED_CSS_REL: &str = "schemas/generated/tokens.css";
const GENERATED_KT_REL: &str = "schemas/generated/SkraTokens.kt";
const GENERATED_RS_REL: &str = "schemas/generated/tokens.rs";

/// Deserialized root schema for `schemas/tokens/design-tokens.json`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DesignTokens {
    color: ColorTokens,
    density: DensityProfiles,
    spacing_dp: BTreeMap<String, u32>,
    radius_dp: BTreeMap<String, u32>,
    elevation_dp: BTreeMap<String, u32>,
    typography: BTreeMap<String, TypographyToken>,
    motion: MotionTokens,
    breakpoints_dp: BTreeMap<String, u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DensityProfiles {
    desktop: BTreeMap<String, u32>,
    touch: BTreeMap<String, u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ColorTokens {
    light: BTreeMap<String, String>,
    dark: BTreeMap<String, String>,
    light_high_contrast: BTreeMap<String, String>,
    dark_high_contrast: BTreeMap<String, String>,
    chart_series_light: Vec<String>,
    chart_series_dark: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TypographyToken {
    size_sp: u32,
    line_height_sp: u32,
    weight: u32,
    tracking_sp: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MotionTokens {
    spatial: BTreeMap<String, SpringToken>,
    effects: BTreeMap<String, SpringToken>,
    reduced_motion_duration_ms: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpringToken {
    stiffness: f64,
    damping_ratio: f64,
    duration_ms_fallback: u32,
}

/// Parsed OKLCH color (`l` in `[0, 1]`, `c >= 0`, `h` in degrees).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OklchColor {
    pub(crate) l: f64,
    pub(crate) c: f64,
    pub(crate) h: f64,
}

/// 8-bit sRGB color triplet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Srgb8 {
    pub(crate) r: u8,
    pub(crate) g: u8,
    pub(crate) b: u8,
}

impl Srgb8 {
    /// Formats as `#RRGGBB` uppercase hex.
    #[cfg(test)]
    pub(crate) fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// Formats as Kotlin/Compose `0xFFRRGGBB` literal.
    pub(crate) fn to_compose_argb_hex(self) -> String {
        format!("0xFF{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// Formats as Rust `0x00RR_GGBB` (`u32`) literal for `gpui::rgb(...)`.
    pub(crate) fn to_rust_rgb_hex(self) -> String {
        format!("0x00{:02X}_{:02X}{:02X}", self.r, self.g, self.b)
    }
}

/// Parses an `oklch(L C H)` color literal.
pub(crate) fn parse_oklch(raw: &str) -> Result<OklchColor, String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix("oklch(")
        .and_then(|s| s.strip_suffix(')'))
        .ok_or_else(|| format!("expected `oklch(L C H)` color token, got `{raw}`"))?;
    let parts: Vec<&str> = inner.split_whitespace().collect();
    if parts.len() != 3 {
        return Err(format!(
            "expected 3 numeric components in `{raw}`, found {}",
            parts.len()
        ));
    }

    let l_str = parts[0];
    let l = if let Some(pct) = l_str.strip_suffix('%') {
        pct.parse::<f64>()
            .map_err(|e| format!("invalid OKLCH lightness `{l_str}` in `{raw}`: {e}"))?
            / 100.0
    } else {
        l_str
            .parse::<f64>()
            .map_err(|e| format!("invalid OKLCH lightness `{l_str}` in `{raw}`: {e}"))?
    };

    let c: f64 = parts[1]
        .parse()
        .map_err(|e| format!("invalid OKLCH chroma `{}` in `{raw}`: {e}", parts[1]))?;
    let h_str = parts[2].strip_suffix("deg").unwrap_or(parts[2]);
    let h: f64 = h_str
        .parse()
        .map_err(|e| format!("invalid OKLCH hue `{}` in `{raw}`: {e}", parts[2]))?;

    if !l.is_finite() || !c.is_finite() || !h.is_finite() {
        return Err(format!("non-finite OKLCH component in `{raw}`"));
    }
    if !(0.0..=1.0).contains(&l) {
        return Err(format!("OKLCH lightness {l} out of [0, 1] in `{raw}`"));
    }
    if c < 0.0 {
        return Err(format!("OKLCH chroma {c} must be non-negative in `{raw}`"));
    }

    let h_norm = h.rem_euclid(360.0);
    Ok(OklchColor { l, c, h: h_norm })
}

/// Converts `OKLab` `(lightness, a_axis, b_axis)` to linear sRGB `(red, green, blue)` using
/// Björn Ottosson's exact matrices.
fn oklab_to_linear_srgb(lightness: f64, a_axis: f64, b_axis: f64) -> (f64, f64, f64) {
    let l_root = lightness + 0.396_337_777_4 * a_axis + 0.215_803_757_3 * b_axis;
    let m_root = lightness - 0.105_561_345_8 * a_axis - 0.063_854_172_8 * b_axis;
    let s_root = lightness - 0.089_484_177_5 * a_axis - 1.291_485_548_0 * b_axis;

    let l3 = l_root * l_root * l_root;
    let m3 = m_root * m_root * m_root;
    let s3 = s_root * s_root * s_root;

    let red = 4.076_741_662_1 * l3 - 3.307_711_591_3 * m3 + 0.230_969_929_2 * s3;
    let green = -1.268_438_004_6 * l3 + 2.609_757_401_1 * m3 - 0.341_319_396_5 * s3;
    let blue = -0.004_196_086_3 * l3 - 0.703_418_614_7 * m3 + 1.707_614_701_0 * s3;
    (red, green, blue)
}

fn in_srgb_gamut(r: f64, g: f64, b: f64) -> bool {
    const EPS: f64 = 1e-7;
    (-EPS..=1.0 + EPS).contains(&r)
        && (-EPS..=1.0 + EPS).contains(&g)
        && (-EPS..=1.0 + EPS).contains(&b)
}

/// Applies the exact IEC 61966-2-1 sRGB gamma transfer function.
fn linear_to_srgb_channel(linear: f64) -> u8 {
    let clamped = linear.clamp(0.0, 1.0);
    let encoded = if clamped <= 0.003_130_8 {
        12.92 * clamped
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    let scaled = (encoded * 255.0).round().clamp(0.0, 255.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let byte = scaled as u8;
    byte
}

/// Converts [`OklchColor`] into gamut-mapped 8-bit sRGB using deterministic binary-search
/// chroma reduction whenever the requested color lies outside the sRGB gamut.
pub(crate) fn oklch_to_srgb8(color: OklchColor) -> Srgb8 {
    if color.l <= 0.0 {
        return Srgb8 { r: 0, g: 0, b: 0 };
    }
    if color.l >= 1.0 {
        return Srgb8 {
            r: 255,
            g: 255,
            b: 255,
        };
    }

    let h_rad = color.h.to_radians();
    let cos_h = h_rad.cos();
    let sin_h = h_rad.sin();

    let (mut r, mut g, mut b) = oklab_to_linear_srgb(color.l, color.c * cos_h, color.c * sin_h);
    if !in_srgb_gamut(r, g, b) && color.c > 0.0 {
        let mut lo = 0.0_f64;
        // Max sRGB chroma in OKLCH is ~0.37; capping the upper bracket at 0.5 prevents
        // extreme chroma values (e.g. `1e9`) from collapsing to gray in 40 bisection steps.
        let mut hi = color.c.min(0.5);
        for _ in 0..40 {
            let mid = f64::midpoint(lo, hi);
            let (mr, mg, mb) = oklab_to_linear_srgb(color.l, mid * cos_h, mid * sin_h);
            if in_srgb_gamut(mr, mg, mb) {
                lo = mid;
                r = mr;
                g = mg;
                b = mb;
            } else {
                hi = mid;
            }
        }
        // If even lo == 0.0 was never updated (only possible due to tiny floating rounding),
        // recompute cleanly at lo.
        if !in_srgb_gamut(r, g, b) {
            (r, g, b) = oklab_to_linear_srgb(color.l, lo * cos_h, lo * sin_h);
        }
    }

    Srgb8 {
        r: linear_to_srgb_channel(r),
        g: linear_to_srgb_channel(g),
        b: linear_to_srgb_channel(b),
    }
}

/// Generates or verifies (`check_only = true`) `schemas/generated/tokens.css` and
/// `schemas/generated/SkraTokens.kt` from `schemas/tokens/design-tokens.json`.
pub(crate) fn run_codegen_tokens(
    workspace_root: &Path,
    check_only: bool,
    out_dir_override: Option<&Path>,
) -> Result<(), String> {
    let source_path = workspace_root.join(TOKENS_JSON_REL);
    let raw = fs::read_to_string(&source_path)
        .map_err(|e| format!("failed to read {}: {e}", source_path.display()))?;
    let tokens: DesignTokens = serde_json::from_str(&raw)
        .map_err(|e| format!("failed to parse {}: {e}", source_path.display()))?;

    validate_tokens(&tokens)?;

    let css_out = render_css(&tokens)?;
    let kt_out = render_kotlin(&tokens)?;
    let rs_out = render_rust(&tokens)?;

    let (css_path, kt_path, rs_path) = match out_dir_override {
        Some(dir) => (
            dir.join("tokens.css"),
            dir.join("SkraTokens.kt"),
            dir.join("tokens.rs"),
        ),
        None => (
            workspace_root.join(GENERATED_CSS_REL),
            workspace_root.join(GENERATED_KT_REL),
            workspace_root.join(GENERATED_RS_REL),
        ),
    };

    if check_only {
        verify_file_matches(&css_path, &css_out)?;
        verify_file_matches(&kt_path, &kt_out)?;
        verify_file_matches(&rs_path, &rs_out)?;
        Ok(())
    } else {
        write_generated(&css_path, &css_out)?;
        write_generated(&kt_path, &kt_out)?;
        write_generated(&rs_path, &rs_out)?;
        println!(
            "Generated {}, {}, and {}",
            css_path.display(),
            kt_path.display(),
            rs_path.display()
        );
        Ok(())
    }
}

/// CI / Tier-1 drift check wrapper.
pub(crate) fn check_tokens_codegen(workspace_root: &Path) -> Result<(), String> {
    run_codegen_tokens(workspace_root, true, None)
}

fn validate_tokens(tokens: &DesignTokens) -> Result<(), String> {
    if tokens.color.light.is_empty()
        || tokens.color.dark.is_empty()
        || tokens.color.light_high_contrast.is_empty()
        || tokens.color.dark_high_contrast.is_empty()
    {
        return Err(
            "color.light, color.dark, color.lightHighContrast, and color.darkHighContrast must not be empty"
                .to_owned(),
        );
    }
    let light_keys: Vec<&String> = tokens.color.light.keys().collect();
    for (label, map) in [
        ("color.dark", &tokens.color.dark),
        ("color.lightHighContrast", &tokens.color.light_high_contrast),
        ("color.darkHighContrast", &tokens.color.dark_high_contrast),
    ] {
        let keys: Vec<&String> = map.keys().collect();
        if keys != light_keys {
            return Err(format!(
                "color.light and {label} must define identical token keys"
            ));
        }
    }
    if tokens.density.desktop.is_empty() || tokens.density.touch.is_empty() {
        return Err("density.desktop and density.touch must not be empty".to_owned());
    }
    let desktop_keys: Vec<&String> = tokens.density.desktop.keys().collect();
    let touch_keys: Vec<&String> = tokens.density.touch.keys().collect();
    if desktop_keys != touch_keys {
        return Err("density.desktop and density.touch must define identical keys".to_owned());
    }
    if tokens.color.chart_series_light.len() != tokens.color.chart_series_dark.len()
        || tokens.color.chart_series_light.is_empty()
    {
        return Err(
            "color.chartSeriesLight and color.chartSeriesDark must have identical non-zero length"
                .to_owned(),
        );
    }
    for (k, v) in tokens
        .color
        .light
        .iter()
        .chain(tokens.color.dark.iter())
        .chain(tokens.color.light_high_contrast.iter())
        .chain(tokens.color.dark_high_contrast.iter())
    {
        parse_oklch(v).map_err(|e| format!("invalid color token `{k}`: {e}"))?;
    }
    for (idx, v) in tokens
        .color
        .chart_series_light
        .iter()
        .chain(tokens.color.chart_series_dark.iter())
        .enumerate()
    {
        parse_oklch(v).map_err(|e| format!("invalid chart series token #{idx}: {e}"))?;
    }
    for (name, ty) in &tokens.typography {
        if ty.size_sp == 0 {
            return Err(format!("typography.{name}.sizeSp must be > 0"));
        }
        if ty.line_height_sp == 0 {
            return Err(format!("typography.{name}.lineHeightSp must be > 0"));
        }
        if ty.weight == 0 {
            return Err(format!("typography.{name}.weight must be > 0"));
        }
        if !ty.tracking_sp.is_finite() {
            return Err(format!("typography.{name}.trackingSp must be finite"));
        }
    }
    for (group, map) in [
        ("spatial", &tokens.motion.spatial),
        ("effects", &tokens.motion.effects),
    ] {
        for (name, sp) in map {
            if !sp.stiffness.is_finite() || sp.stiffness <= 0.0 {
                return Err(format!(
                    "motion.{group}.{name}.stiffness must be finite and > 0, got {}",
                    sp.stiffness
                ));
            }
            if !sp.damping_ratio.is_finite() || sp.damping_ratio <= 0.0 {
                return Err(format!(
                    "motion.{group}.{name}.dampingRatio must be finite and > 0, got {}",
                    sp.damping_ratio
                ));
            }
        }
    }
    Ok(())
}

fn verify_file_matches(path: &Path, expected: &str) -> Result<(), String> {
    let actual = fs::read_to_string(path).map_err(|e| {
        format!(
            "missing or unreadable generated token file {} ({e}); run `cargo xtask codegen-tokens`",
            path.display()
        )
    })?;
    if actual != expected {
        return Err(format!(
            "token codegen drift detected in {}; run `cargo xtask codegen-tokens`",
            path.display()
        ));
    }
    Ok(())
}

fn write_generated(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("failed to write {}: {e}", path.display()))
}

fn camel_to_kebab(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    for (i, ch) in input.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn camel_to_pascal(input: &str) -> String {
    let mut chars = input.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(input.len());
    out.push(first.to_ascii_uppercase());
    out.extend(chars);
    out
}

fn camel_to_screaming_snake(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    for (i, ch) in input.chars().enumerate() {
        if ch.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        if ch == '-' {
            out.push('_');
        } else {
            out.push(ch.to_ascii_uppercase());
        }
    }
    out
}

fn format_f64_clean(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{v:.1}")
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

fn render_css(tokens: &DesignTokens) -> Result<String, String> {
    let mut out = String::with_capacity(8_192);
    out.push_str("/* Generated by `cargo xtask codegen-tokens` from schemas/tokens/design-tokens.json — DO NOT EDIT. */\n\n");
    out.push_str(":root {\n");
    out.push_str("  color-scheme: light dark;\n\n");
    write_css_light_colors(&mut out, tokens)?;
    write_css_scales_and_motion(&mut out, tokens);
    out.push_str("}\n\n");

    // Dark scheme via OS preference (unless explicitly forced light).
    out.push_str("@media (prefers-color-scheme: dark) {\n");
    out.push_str("  :root:not([data-theme=\"light\"]) {\n");
    write_dark_css_overrides(&mut out, tokens, "    ")?;
    out.push_str("  }\n");
    out.push_str("}\n\n");

    // Explicit dark theme override.
    out.push_str(":root[data-theme=\"dark\"] {\n");
    write_dark_css_overrides(&mut out, tokens, "  ")?;
    out.push_str("}\n\n");

    // High-contrast light & dark overrides.
    out.push_str("@media (prefers-contrast: more) {\n");
    out.push_str("  :root:not([data-contrast=\"standard\"]) {\n");
    write_css_color_map(&mut out, &tokens.color.light_high_contrast, "    ")?;
    out.push_str("  }\n");
    out.push_str("  :root[data-theme=\"dark\"]:not([data-contrast=\"standard\"]) {\n");
    write_css_color_map(&mut out, &tokens.color.dark_high_contrast, "    ")?;
    out.push_str("  }\n");
    out.push_str("}\n\n");
    out.push_str(":root[data-contrast=\"high\"] {\n");
    write_css_color_map(&mut out, &tokens.color.light_high_contrast, "  ")?;
    out.push_str("}\n\n");
    out.push_str(":root[data-theme=\"dark\"][data-contrast=\"high\"] {\n");
    write_css_color_map(&mut out, &tokens.color.dark_high_contrast, "  ")?;
    out.push_str("}\n\n");

    // Reduced-motion accessibility fallback.
    out.push_str("@media (prefers-reduced-motion: reduce) {\n");
    out.push_str("  :root {\n");
    for name in tokens.motion.spatial.keys() {
        let key = camel_to_kebab(name);
        let _ = writeln!(
            out,
            "    --skra-motion-spatial-{key}-duration: var(--skra-motion-reduced-duration);"
        );
    }
    for name in tokens.motion.effects.keys() {
        let key = camel_to_kebab(name);
        let _ = writeln!(
            out,
            "    --skra-motion-effects-{key}-duration: var(--skra-motion-reduced-duration);"
        );
    }
    out.push_str("  }\n");
    out.push_str("}\n");

    Ok(out)
}

fn write_css_light_colors(out: &mut String, tokens: &DesignTokens) -> Result<(), String> {
    out.push_str("  /* Semantic Colors (Light, OKLCH) */\n");
    for (name, raw) in &tokens.color.light {
        let _ = parse_oklch(raw)?;
        let _ = writeln!(
            out,
            "  --skra-color-{}: {};",
            camel_to_kebab(name),
            raw.trim()
        );
    }
    out.push_str("\n  /* Chart Series Palette (Light, OKLCH) */\n");
    for (idx, raw) in tokens.color.chart_series_light.iter().enumerate() {
        let _ = parse_oklch(raw)?;
        let _ = writeln!(out, "  --skra-chart-series-{}: {};", idx + 1, raw.trim());
    }
    Ok(())
}

fn write_css_scales_and_motion(out: &mut String, tokens: &DesignTokens) {
    out.push_str("\n  /* Platform Density Profiles */\n");
    for (profile, map) in [
        ("desktop", &tokens.density.desktop),
        ("touch", &tokens.density.touch),
    ] {
        for (name, dp) in map {
            let _ = writeln!(
                out,
                "  --skra-density-{profile}-{}: {dp}px;",
                camel_to_kebab(name)
            );
        }
    }
    out.push_str("\n  /* Spacing Scale */\n");
    for (name, dp) in &tokens.spacing_dp {
        let _ = writeln!(out, "  --skra-space-{}: {dp}px;", camel_to_kebab(name));
    }
    out.push_str("\n  /* Corner Radii */\n");
    for (name, dp) in &tokens.radius_dp {
        let _ = writeln!(out, "  --skra-radius-{}: {dp}px;", camel_to_kebab(name));
    }
    out.push_str("\n  /* Elevation */\n");
    for (name, dp) in &tokens.elevation_dp {
        let _ = writeln!(out, "  --skra-elevation-{}: {dp}px;", camel_to_kebab(name));
    }
    out.push_str("\n  /* Typography Scale */\n");
    for (name, ty) in &tokens.typography {
        let key = camel_to_kebab(name);
        let _ = writeln!(out, "  --skra-type-{key}-size: {}px;", ty.size_sp);
        let _ = writeln!(
            out,
            "  --skra-type-{key}-line-height: {}px;",
            ty.line_height_sp
        );
        let _ = writeln!(out, "  --skra-type-{key}-weight: {};", ty.weight);
        let _ = writeln!(
            out,
            "  --skra-type-{key}-tracking: {}px;",
            format_f64_clean(ty.tracking_sp)
        );
    }
    out.push_str("\n  /* Motion Physics (Spatial & Effects Springs) */\n");
    for (group, map) in [
        ("spatial", &tokens.motion.spatial),
        ("effects", &tokens.motion.effects),
    ] {
        for (name, sp) in map {
            let key = camel_to_kebab(name);
            let _ = writeln!(
                out,
                "  --skra-motion-{group}-{key}-stiffness: {};",
                format_f64_clean(sp.stiffness)
            );
            let _ = writeln!(
                out,
                "  --skra-motion-{group}-{key}-damping: {};",
                format_f64_clean(sp.damping_ratio)
            );
            let _ = writeln!(
                out,
                "  --skra-motion-{group}-{key}-duration: {}ms;",
                sp.duration_ms_fallback
            );
        }
    }
    let _ = writeln!(
        out,
        "  --skra-motion-reduced-duration: {}ms;",
        tokens.motion.reduced_motion_duration_ms
    );
    out.push_str("\n  /* Responsive Breakpoints */\n");
    for (name, dp) in &tokens.breakpoints_dp {
        let _ = writeln!(out, "  --skra-breakpoint-{}: {dp}px;", camel_to_kebab(name));
    }
}

fn write_css_color_map(
    out: &mut String,
    map: &BTreeMap<String, String>,
    indent: &str,
) -> Result<(), String> {
    for (name, raw) in map {
        let _ = parse_oklch(raw)?;
        let _ = writeln!(
            out,
            "{indent}--skra-color-{}: {};",
            camel_to_kebab(name),
            raw.trim()
        );
    }
    Ok(())
}

fn write_dark_css_overrides(
    out: &mut String,
    tokens: &DesignTokens,
    indent: &str,
) -> Result<(), String> {
    write_css_color_map(out, &tokens.color.dark, indent)?;
    for (idx, raw) in tokens.color.chart_series_dark.iter().enumerate() {
        let _ = parse_oklch(raw)?;
        let _ = writeln!(
            out,
            "{indent}--skra-chart-series-{}: {};",
            idx + 1,
            raw.trim()
        );
    }
    Ok(())
}

fn render_kotlin(tokens: &DesignTokens) -> Result<String, String> {
    let mut out = String::with_capacity(8_192);
    out.push_str("// Generated by `cargo xtask codegen-tokens` from schemas/tokens/design-tokens.json — DO NOT EDIT.\n\n");
    out.push_str("package dev.skra.tokens\n\n");
    out.push_str("import androidx.compose.ui.graphics.Color\n");
    out.push_str("import androidx.compose.ui.unit.Dp\n");
    out.push_str("import androidx.compose.ui.unit.TextUnit\n");
    out.push_str("import androidx.compose.ui.unit.dp\n");
    out.push_str("import androidx.compose.ui.unit.sp\n\n");

    write_kotlin_colors(&mut out, tokens)?;
    write_kotlin_dimensions_and_typography(&mut out, tokens);
    write_kotlin_motion_and_breakpoints(&mut out, tokens);
    Ok(out)
}

fn write_kotlin_colors(out: &mut String, tokens: &DesignTokens) -> Result<(), String> {
    out.push_str("object SkraColors {\n");
    for (object_name, map) in [
        ("Light", &tokens.color.light),
        ("Dark", &tokens.color.dark),
        ("LightHighContrast", &tokens.color.light_high_contrast),
        ("DarkHighContrast", &tokens.color.dark_high_contrast),
    ] {
        let _ = writeln!(out, "    object {object_name} {{");
        for (name, raw) in map {
            let srgb = oklch_to_srgb8(parse_oklch(raw)?);
            let _ = writeln!(
                out,
                "        val {}: Color = Color({})",
                camel_to_pascal(name),
                srgb.to_compose_argb_hex()
            );
        }
        out.push_str("    }\n\n");
    }

    for (idx_group, (list_name, series)) in [
        ("ChartSeriesLight", &tokens.color.chart_series_light),
        ("ChartSeriesDark", &tokens.color.chart_series_dark),
    ]
    .into_iter()
    .enumerate()
    {
        let _ = writeln!(out, "    val {list_name}: List<Color> = listOf(");
        for (idx, raw) in series.iter().enumerate() {
            let srgb = oklch_to_srgb8(parse_oklch(raw)?);
            let comma = if idx + 1 == series.len() { "" } else { "," };
            let _ = writeln!(out, "        Color({}){comma}", srgb.to_compose_argb_hex());
        }
        if idx_group == 0 {
            out.push_str("    )\n\n");
        } else {
            out.push_str("    )\n");
        }
    }
    out.push_str("}\n\n");
    Ok(())
}

fn write_kotlin_dimensions_and_typography(out: &mut String, tokens: &DesignTokens) {
    for (obj_name, map) in [
        ("SkraDensityDesktop", &tokens.density.desktop),
        ("SkraDensityTouch", &tokens.density.touch),
        ("SkraSpacing", &tokens.spacing_dp),
        ("SkraRadius", &tokens.radius_dp),
        ("SkraElevation", &tokens.elevation_dp),
    ] {
        let _ = writeln!(out, "object {obj_name} {{");
        for (name, dp) in map {
            let _ = writeln!(out, "    val {}: Dp = {dp}.dp", camel_to_pascal(name));
        }
        out.push_str("}\n\n");
    }

    out.push_str("data class SkraTextToken(\n");
    out.push_str("    val size: TextUnit,\n");
    out.push_str("    val lineHeight: TextUnit,\n");
    out.push_str("    val weight: Int,\n");
    out.push_str("    val tracking: TextUnit,\n");
    out.push_str(")\n\n");

    out.push_str("object SkraTypography {\n");
    for (name, ty) in &tokens.typography {
        let _ = writeln!(
            out,
            "    val {}: SkraTextToken = SkraTextToken(size = {}.sp, lineHeight = {}.sp, weight = {}, tracking = {}f.sp)",
            camel_to_pascal(name),
            ty.size_sp,
            ty.line_height_sp,
            ty.weight,
            format_f64_clean(ty.tracking_sp)
        );
    }
    out.push_str("}\n\n");
}

fn write_kotlin_motion_and_breakpoints(out: &mut String, tokens: &DesignTokens) {
    out.push_str("data class SkraSpringToken(\n");
    out.push_str("    val stiffness: Float,\n");
    out.push_str("    val dampingRatio: Float,\n");
    out.push_str("    val durationMsFallback: Int,\n");
    out.push_str(")\n\n");

    out.push_str("object SkraMotion {\n");
    for (group_name, map) in [
        ("Spatial", &tokens.motion.spatial),
        ("Effects", &tokens.motion.effects),
    ] {
        let _ = writeln!(out, "    object {group_name} {{");
        for (name, sp) in map {
            let _ = writeln!(
                out,
                "        val {}: SkraSpringToken = SkraSpringToken(stiffness = {}f, dampingRatio = {}f, durationMsFallback = {})",
                camel_to_pascal(name),
                format_f64_clean(sp.stiffness),
                format_f64_clean(sp.damping_ratio),
                sp.duration_ms_fallback
            );
        }
        out.push_str("    }\n\n");
    }
    let _ = writeln!(
        out,
        "    const val ReducedMotionDurationMs: Int = {}",
        tokens.motion.reduced_motion_duration_ms
    );
    out.push_str("}\n\n");

    out.push_str("object SkraBreakpoints {\n");
    for (name, dp) in &tokens.breakpoints_dp {
        let _ = writeln!(out, "    val {}: Dp = {dp}.dp", camel_to_pascal(name));
    }
    out.push_str("}\n");
}

fn render_rust(tokens: &DesignTokens) -> Result<String, String> {
    let mut out = String::with_capacity(8_192);
    out.push_str("// Generated by `cargo xtask codegen-tokens` from schemas/tokens/design-tokens.json — DO NOT EDIT.\n\n");
    out.push_str("#![allow(dead_code, missing_docs)]\n\n");

    write_rust_colors(&mut out, tokens)?;
    write_rust_scales_and_motion(&mut out, tokens);
    Ok(out)
}

fn write_rust_colors(out: &mut String, tokens: &DesignTokens) -> Result<(), String> {
    out.push_str("pub mod colors {\n");
    for (mod_name, map) in [
        ("light", &tokens.color.light),
        ("dark", &tokens.color.dark),
        ("light_high_contrast", &tokens.color.light_high_contrast),
        ("dark_high_contrast", &tokens.color.dark_high_contrast),
    ] {
        let _ = writeln!(out, "    pub mod {mod_name} {{");
        for (name, raw) in map {
            let srgb = oklch_to_srgb8(parse_oklch(raw)?);
            let _ = writeln!(
                out,
                "        pub const {}: u32 = {};",
                camel_to_screaming_snake(name),
                srgb.to_rust_rgb_hex()
            );
        }
        out.push_str("    }\n\n");
    }

    for (idx_group, (const_name, series)) in [
        ("CHART_SERIES_LIGHT", &tokens.color.chart_series_light),
        ("CHART_SERIES_DARK", &tokens.color.chart_series_dark),
    ]
    .into_iter()
    .enumerate()
    {
        let _ = writeln!(
            out,
            "    pub const {const_name}: [u32; {}] = [",
            series.len()
        );
        for raw in series {
            let srgb = oklch_to_srgb8(parse_oklch(raw)?);
            let _ = writeln!(out, "        {},", srgb.to_rust_rgb_hex());
        }
        if idx_group == 0 {
            out.push_str("    ];\n\n");
        } else {
            out.push_str("    ];\n");
        }
    }
    out.push_str("}\n\n");
    Ok(())
}

fn write_rust_scales_and_motion(out: &mut String, tokens: &DesignTokens) {
    for (mod_name, map) in [
        ("density_desktop", &tokens.density.desktop),
        ("density_touch", &tokens.density.touch),
        ("spacing", &tokens.spacing_dp),
        ("radius", &tokens.radius_dp),
        ("elevation", &tokens.elevation_dp),
        ("breakpoints", &tokens.breakpoints_dp),
    ] {
        let _ = writeln!(out, "pub mod {mod_name} {{");
        for (name, dp) in map {
            let _ = writeln!(
                out,
                "    pub const {}: f32 = {dp}.0;",
                camel_to_screaming_snake(name)
            );
        }
        out.push_str("}\n\n");
    }

    out.push_str("#[derive(Clone, Copy, Debug, PartialEq)]\n");
    out.push_str("pub struct TextToken {\n");
    out.push_str("    pub size_px: f32,\n");
    out.push_str("    pub line_height_px: f32,\n");
    out.push_str("    pub weight: u16,\n");
    out.push_str("    pub tracking_px: f32,\n");
    out.push_str("}\n\n");

    out.push_str("pub mod typography {\n");
    out.push_str("    use super::TextToken;\n\n");
    for (name, ty) in &tokens.typography {
        let _ = writeln!(
            out,
            "    pub const {}: TextToken = TextToken {{ size_px: {}.0, line_height_px: {}.0, weight: {}, tracking_px: {} }};",
            camel_to_screaming_snake(name),
            ty.size_sp,
            ty.line_height_sp,
            ty.weight,
            format_f64_clean(ty.tracking_sp)
        );
    }
    out.push_str("}\n\n");

    out.push_str("#[derive(Clone, Copy, Debug, PartialEq)]\n");
    out.push_str("pub struct SpringToken {\n");
    out.push_str("    pub stiffness: f32,\n");
    out.push_str("    pub damping_ratio: f32,\n");
    out.push_str("    pub duration_ms_fallback: u32,\n");
    out.push_str("}\n\n");

    out.push_str("pub mod motion {\n");
    for (group_name, map) in [
        ("spatial", &tokens.motion.spatial),
        ("effects", &tokens.motion.effects),
    ] {
        let _ = writeln!(out, "    pub mod {group_name} {{");
        out.push_str("        use super::super::SpringToken;\n\n");
        for (name, sp) in map {
            let _ = writeln!(
                out,
                "        pub const {}: SpringToken = SpringToken {{ stiffness: {}, damping_ratio: {}, duration_ms_fallback: {} }};",
                camel_to_screaming_snake(name),
                format_f64_clean(sp.stiffness),
                format_f64_clean(sp.damping_ratio),
                sp.duration_ms_fallback
            );
        }
        out.push_str("    }\n\n");
    }
    let _ = writeln!(
        out,
        "    pub const REDUCED_MOTION_DURATION_MS: u32 = {};",
        tokens.motion.reduced_motion_duration_ms
    );
    out.push_str("}\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oklch_converts_black_white_and_neutral_gray_exactly() -> Result<(), String> {
        assert_eq!(
            oklch_to_srgb8(parse_oklch("oklch(0 0 0)")?).to_hex(),
            "#000000"
        );
        assert_eq!(
            oklch_to_srgb8(parse_oklch("oklch(1 0 0)")?).to_hex(),
            "#FFFFFF"
        );
        assert_eq!(
            oklch_to_srgb8(parse_oklch("oklch(1 0 0)")?).to_compose_argb_hex(),
            "0xFFFFFFFF"
        );
        assert_eq!(
            oklch_to_srgb8(parse_oklch("oklch(0 0 0)")?).to_compose_argb_hex(),
            "0xFF000000"
        );

        let gray = oklch_to_srgb8(parse_oklch("oklch(0.5 0 0)")?);
        assert_eq!(gray.r, gray.g);
        assert_eq!(gray.g, gray.b);
        // L=0.5 in OKLab corresponds to linear ~0.125 -> sRGB ~99.
        assert!((96..=103).contains(&gray.r), "unexpected gray: {gray:?}");
        Ok(())
    }

    #[test]
    fn oklch_converts_reference_primary_hues_accurately() -> Result<(), String> {
        // Pure sRGB red (#FF0000) has OKLCH approx (0.627955, 0.257683, 29.233885).
        let red = oklch_to_srgb8(parse_oklch("oklch(0.627955 0.257683 29.233885)")?);
        assert!(red.r >= 253 && red.g <= 2 && red.b <= 2, "red={red:?}");

        // Pure sRGB green (#00FF00) has OKLCH approx (0.86644, 0.294827, 142.495339).
        let green = oklch_to_srgb8(parse_oklch("oklch(0.86644 0.294827 142.495339)")?);
        assert!(
            green.r <= 2 && green.g >= 253 && green.b <= 2,
            "green={green:?}"
        );

        // Pure sRGB blue (#0000FF) has OKLCH approx (0.452014, 0.313214, 264.052021).
        let blue = oklch_to_srgb8(parse_oklch("oklch(0.452014 0.313214 264.052021)")?);
        assert!(blue.r <= 2 && blue.g <= 2 && blue.b >= 253, "blue={blue:?}");
        Ok(())
    }

    #[test]
    fn out_of_gamut_chroma_reduction_preserves_dominant_hue() -> Result<(), String> {
        // Very high chroma green/cyan way outside sRGB gamut.
        let clamped_green = oklch_to_srgb8(parse_oklch("oklch(0.70 0.40 145)")?);
        assert!(
            clamped_green.g > clamped_green.r && clamped_green.g > clamped_green.b,
            "expected green dominance after chroma reduction, got {clamped_green:?}"
        );

        let clamped_blue = oklch_to_srgb8(parse_oklch("oklch(0.55 0.40 250)")?);
        assert!(
            clamped_blue.b > clamped_blue.r && clamped_blue.b > clamped_blue.g,
            "expected blue dominance after chroma reduction, got {clamped_blue:?}"
        );

        // Extreme chroma must not collapse to neutral gray during bisection (F-030).
        let extreme_green = oklch_to_srgb8(parse_oklch("oklch(0.70 1000000000 145)")?);
        assert!(
            extreme_green.g > extreme_green.r && extreme_green.g > extreme_green.b,
            "expected green dominance on extreme chroma, got {extreme_green:?}"
        );
        assert_eq!(extreme_green, clamped_green);
        Ok(())
    }

    #[test]
    fn validate_tokens_rejects_non_positive_springs_and_zero_font_size() -> Result<(), String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .ok_or_else(|| "missing workspace root".to_owned())?;
        let raw = fs::read_to_string(root.join(TOKENS_JSON_REL)).map_err(|e| e.to_string())?;

        let mut bad_spring: DesignTokens = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if let Some(sp) = bad_spring.motion.spatial.get_mut("fast") {
            sp.stiffness = 0.0;
        }
        assert!(validate_tokens(&bad_spring).is_err());

        let mut bad_damping: DesignTokens =
            serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if let Some(sp) = bad_damping.motion.effects.get_mut("default") {
            sp.damping_ratio = -0.5;
        }
        assert!(validate_tokens(&bad_damping).is_err());

        let mut bad_typo: DesignTokens = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if let Some(ty) = bad_typo.typography.get_mut("bodyMedium") {
            ty.size_sp = 0;
        }
        assert!(validate_tokens(&bad_typo).is_err());
        Ok(())
    }

    #[test]
    fn parse_oklch_rejects_malformed_inputs() {
        for bad in [
            "#1A5F7A",
            "oklch(0.5 0.1)",
            "oklch(1.5 0.1 200)",
            "oklch(0.5 -0.1 200)",
            "oklch(NaN 0.1 200)",
            "rgb(10, 20, 30)",
        ] {
            assert!(parse_oklch(bad).is_err(), "should fail: {bad}");
        }
    }

    #[test]
    fn workspace_design_tokens_generate_deterministically() -> Result<(), String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .ok_or_else(|| "missing workspace root".to_owned())?;
        let raw = fs::read_to_string(root.join(TOKENS_JSON_REL)).map_err(|e| e.to_string())?;
        let tokens: DesignTokens = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        validate_tokens(&tokens)?;

        let css1 = render_css(&tokens)?;
        let css2 = render_css(&tokens)?;
        assert_eq!(css1, css2);
        assert!(css1.contains("--skra-color-primary: oklch("));
        assert!(css1.contains("@media (prefers-color-scheme: dark)"));
        assert!(css1.contains("@media (prefers-contrast: more)"));
        assert!(css1.contains("--skra-density-desktop-row-height-dp:"));
        assert!(css1.contains("@media (prefers-reduced-motion: reduce)"));

        let kt1 = render_kotlin(&tokens)?;
        let kt2 = render_kotlin(&tokens)?;
        assert_eq!(kt1, kt2);
        assert!(kt1.contains("package dev.skra.tokens"));
        assert!(kt1.contains("object LightHighContrast"));
        assert!(kt1.contains("object DarkHighContrast"));
        assert!(kt1.contains("object SkraDensityDesktop"));
        assert!(kt1.contains("object SkraDensityTouch"));
        assert!(kt1.contains("val ChartSeriesLight: List<Color>"));
        assert!(kt1.contains("object Spatial"));
        assert!(kt1.contains("object Effects"));

        let rs1 = render_rust(&tokens)?;
        let rs2 = render_rust(&tokens)?;
        assert_eq!(rs1, rs2);
        assert!(rs1.contains("pub mod colors"));
        assert!(rs1.contains("pub mod light_high_contrast"));
        assert!(rs1.contains("pub mod dark_high_contrast"));
        assert!(rs1.contains("pub mod density_desktop"));
        assert!(rs1.contains("pub mod density_touch"));
        assert!(rs1.contains("pub const CHART_SERIES_LIGHT:"));
        assert!(rs1.contains("pub mod spatial"));
        assert!(rs1.contains("pub mod effects"));
        Ok(())
    }
}
