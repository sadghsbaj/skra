//! Embedded typography (OFL-1.1 Inter & JetBrains Mono) and unified GPUI `AssetSource`
//! chaining Skra's assets with `gpui_kit::assets::Assets`.

use std::borrow::Cow;

use gpui_kit::{App, AssetSource, Result, SharedString};

/// Canonical UI font family bundled with Skra Desktop.
pub const DEFAULT_UI_FONT_FAMILY: &str = "Inter";

/// Canonical monospace font family bundled with Skra Desktop.
pub const DEFAULT_MONO_FONT_FAMILY: &str = "JetBrains Mono";

const INTER_REGULAR: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
const INTER_MEDIUM: &[u8] = include_bytes!("../assets/fonts/Inter-Medium.ttf");
const INTER_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/Inter-SemiBold.ttf");
const INTER_BOLD: &[u8] = include_bytes!("../assets/fonts/Inter-Bold.ttf");

const JETBRAINS_MONO_REGULAR: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.otf");
const JETBRAINS_MONO_MEDIUM: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Medium.otf");
const JETBRAINS_MONO_BOLD: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Bold.otf");

gpui_kit::assets::icon_assets!(
    SkraLucideIcons,
    [
        X,
        Check,
        ChevronDown,
        ChevronRight,
        ChevronLeft,
        ChevronsUpDown,
        Plus,
        Search,
        CircleCheck,
        Info,
        TriangleAlert,
        CircleAlert,
        Copy,
        Download,
        Folder,
        Trash,
    ]
);

/// Unified asset source for `skra-desktop` serving Skra's curated Lucide SVG set with
/// fallback to `gpui_kit::assets::Assets` for built-in component assets.
#[derive(Clone, Copy, Debug, Default)]
pub struct SkraAssets;

/// Rewrites a Lucide SVG's `stroke-width="2"` attribute for weighted icon paths of the form
/// `"icons@2.25/x.svg"`, `"icons@2.5/x.svg"`, or `"icons@2.75/x.svg"`.
fn load_weighted_lucide_icon(path: &str) -> Result<Option<Cow<'static, [u8]>>> {
    let Some(rest) = path.strip_prefix("icons@") else {
        return Ok(None);
    };
    let Some((weight, filename)) = rest.split_once('/') else {
        return Ok(None);
    };
    if !matches!(weight, "2.25" | "2.5" | "2.75") {
        return Ok(None);
    }
    let base_path = format!("icons/{filename}");
    let Some(raw) = SkraLucideIcons.load(&base_path)? else {
        return Ok(None);
    };
    let Ok(svg_text) = core::str::from_utf8(raw.as_ref()) else {
        return Ok(None);
    };
    let replacement = format!("stroke-width=\"{weight}\"");
    let patched = svg_text.replacen("stroke-width=\"2\"", &replacement, 1);
    Ok(Some(Cow::Owned(patched.into_bytes())))
}

impl AssetSource for SkraAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(weighted) = load_weighted_lucide_icon(path)? {
            return Ok(Some(weighted));
        }
        if let Some(bytes) = SkraLucideIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = SkraLucideIcons.list(path)?;
        for extra in gpui_kit::assets::Assets.list(path)? {
            if !items.contains(&extra) {
                items.push(extra);
            }
        }
        Ok(items)
    }
}

/// Returns the static font byte payloads embedded in the desktop binary.
#[must_use]
pub fn bundled_font_payloads() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(INTER_REGULAR),
        Cow::Borrowed(INTER_MEDIUM),
        Cow::Borrowed(INTER_SEMIBOLD),
        Cow::Borrowed(INTER_BOLD),
        Cow::Borrowed(JETBRAINS_MONO_REGULAR),
        Cow::Borrowed(JETBRAINS_MONO_MEDIUM),
        Cow::Borrowed(JETBRAINS_MONO_BOLD),
    ]
}

/// Registers Skra's embedded Inter and JetBrains Mono font families with GPUI's text system.
///
/// Must be called during application startup in both `skra-desktop` and `skra-desktop-preview`
/// because GPUI's `AssetSource` does not auto-register font files.
///
/// # Errors
/// Returns an error if the platform text system fails to parse any embedded font face.
pub fn register_bundled_fonts(cx: &App) -> Result<()> {
    cx.text_system().add_fonts(bundled_font_payloads())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_fonts_have_valid_sfnt_or_otf_headers() {
        let payloads = bundled_font_payloads();
        assert_eq!(payloads.len(), 7);
        for bytes in payloads {
            assert!(bytes.len() > 10_000, "embedded font looks truncated");
            let magic = &bytes[0..4];
            assert!(
                magic == [0x00, 0x01, 0x00, 0x00] || magic == b"OTTO" || magic == b"true",
                "unexpected font header magic: {magic:02X?}"
            );
        }
    }
}
