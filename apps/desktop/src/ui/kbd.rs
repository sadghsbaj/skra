//! Cross-platform keyboard shortcut model (`Shortcut`) and shared `kbd` component.
//!
//! Renders OS-idiomatic shortcut hints consistently across `DropdownMenu`, `Tooltip`,
//! Command Palette, and inline hint surfaces:
//! - macOS: symbolic glyphs (`⌃ ⌥ ⇧ ⌘`) in canonical order
//! - Linux & Windows: calm abbreviated labels (`Ctrl`, `Alt`, `Shift`) in canonical order
//! - `KbdVariant::Menu`: quiet, box-free tabular text (zero visual noise in dense menus)
//! - `KbdVariant::Tooltip`: subtle miniature keycaps over dark/inverted tooltip bubbles
//! - `KbdVariant::Inline`: flat monochrome keycaps for Command Palette & settings

use gpui_kit::component::h_flex;
use gpui_kit::{
    Div, FontWeight, Hsla, ParentElement as _, SharedString, Styled as _, div, hsla, px,
};

use crate::theme::squircle::{SquircleStyle, scale_alpha, squircle_box};
use crate::theme::{SkraTheme, tabular_nums};

/// Compact modifier bitmask for [`Shortcut`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyModifiers(u8);

impl KeyModifiers {
    /// No modifier keys.
    pub const NONE: Self = Self(0);
    /// Platform primary command modifier (`⌘` on macOS, `Ctrl` on Linux/Windows).
    pub const PRIMARY: Self = Self(1 << 0);
    /// Explicit Control key (`⌃` on macOS, `Ctrl` on Linux/Windows).
    pub const CTRL: Self = Self(1 << 1);
    /// Option / Alt key (`⌥` on macOS, `Alt` on Linux/Windows).
    pub const ALT: Self = Self(1 << 2);
    /// Shift key (`⇧` on macOS, `Shift` on Linux/Windows).
    pub const SHIFT: Self = Self(1 << 3);

    /// Combines two modifier sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns whether all bits in `flag` are set.
    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }
}

/// Logical key token rendered according to [`ShortcutPlatform`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyToken {
    /// Single printable character or short key name (uppercased cleanly).
    Char(SharedString),
    /// Return / Enter (`↵`).
    Enter,
    /// Escape (`⎋` on macOS, `Esc` on Linux/Windows).
    Escape,
    /// Backspace (`⌫`).
    Backspace,
    /// Forward Delete (`⌦` on macOS, `Del` on Linux/Windows).
    Delete,
    /// Tab (`⇥` on macOS, `Tab` on Linux/Windows).
    Tab,
    /// Space bar.
    Space,
    /// Arrow Up (`↑`).
    ArrowUp,
    /// Arrow Down (`↓`).
    ArrowDown,
    /// Arrow Left (`←`).
    ArrowLeft,
    /// Arrow Right (`→`).
    ArrowRight,
}

impl KeyToken {
    /// Formats this key token for the given [`ShortcutPlatform`].
    #[must_use]
    pub fn label(&self, platform: ShortcutPlatform) -> SharedString {
        match self {
            Self::Char(c) => SharedString::from(c.to_uppercase()),
            Self::Enter => "↵".into(),
            Self::Escape => match platform {
                ShortcutPlatform::MacOs => "⎋".into(),
                ShortcutPlatform::Standard => "Esc".into(),
            },
            Self::Backspace => "⌫".into(),
            Self::Delete => match platform {
                ShortcutPlatform::MacOs => "⌦".into(),
                ShortcutPlatform::Standard => "Del".into(),
            },
            Self::Tab => match platform {
                ShortcutPlatform::MacOs => "⇥".into(),
                ShortcutPlatform::Standard => "Tab".into(),
            },
            Self::Space => "Space".into(),
            Self::ArrowUp => "↑".into(),
            Self::ArrowDown => "↓".into(),
            Self::ArrowLeft => "←".into(),
            Self::ArrowRight => "→".into(),
        }
    }
}

/// Target platform convention for shortcut glyph formatting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutPlatform {
    /// macOS symbolic notation (`⌃⌥⇧⌘K`).
    MacOs,
    /// Linux & Windows text notation (`Ctrl+Shift+K`).
    Standard,
}

impl ShortcutPlatform {
    /// Returns the compile-time host platform convention.
    #[must_use]
    pub const fn host() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Standard
        }
    }
}

/// Typed, cross-platform keyboard shortcut (with optional 2-step chord such as `G` then `I`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    /// Modifier keys held with `key`.
    pub modifiers: KeyModifiers,
    /// Primary key.
    pub key: KeyToken,
    /// Optional follow-up key for two-step chords.
    pub chord_next: Option<KeyToken>,
}

impl Shortcut {
    /// Creates a `Primary + <char>` shortcut (`⌘K` on macOS, `Ctrl+K` on Linux/Windows).
    #[must_use]
    pub fn primary(key: impl Into<SharedString>) -> Self {
        Self {
            modifiers: KeyModifiers::PRIMARY,
            key: KeyToken::Char(key.into()),
            chord_next: None,
        }
    }

    /// Creates a `Primary + Shift + <char>` shortcut.
    #[must_use]
    pub fn primary_shift(key: impl Into<SharedString>) -> Self {
        Self {
            modifiers: KeyModifiers::PRIMARY.union(KeyModifiers::SHIFT),
            key: KeyToken::Char(key.into()),
            chord_next: None,
        }
    }

    /// Creates a single-key shortcut without modifiers (e.g. `Delete`, `Escape`).
    #[must_use]
    pub const fn key_only(key: KeyToken) -> Self {
        Self {
            modifiers: KeyModifiers::NONE,
            key,
            chord_next: None,
        }
    }

    /// Appends a second chord step (e.g. `G` then `I`).
    #[must_use]
    pub fn then(mut self, next: KeyToken) -> Self {
        self.chord_next = Some(next);
        self
    }

    /// Formats the primary step into ordered display tokens for `platform`.
    #[must_use]
    pub fn primary_tokens(&self, platform: ShortcutPlatform) -> Vec<SharedString> {
        let mut out = Vec::with_capacity(5);
        match platform {
            ShortcutPlatform::MacOs => {
                if self.modifiers.contains(KeyModifiers::CTRL) {
                    out.push("⌃".into());
                }
                if self.modifiers.contains(KeyModifiers::ALT) {
                    out.push("⌥".into());
                }
                if self.modifiers.contains(KeyModifiers::SHIFT) {
                    out.push("⇧".into());
                }
                if self.modifiers.contains(KeyModifiers::PRIMARY) {
                    out.push("⌘".into());
                }
            }
            ShortcutPlatform::Standard => {
                if self.modifiers.contains(KeyModifiers::PRIMARY)
                    || self.modifiers.contains(KeyModifiers::CTRL)
                {
                    out.push("Ctrl".into());
                }
                if self.modifiers.contains(KeyModifiers::ALT) {
                    out.push("Alt".into());
                }
                if self.modifiers.contains(KeyModifiers::SHIFT) {
                    out.push("Shift".into());
                }
            }
        }
        out.push(self.key.label(platform));
        out
    }

    /// Formats a plain accessible string for `platform` (e.g. `Ctrl+D` or `⌘D`).
    #[must_use]
    pub fn format(&self, platform: ShortcutPlatform) -> String {
        let sep = match platform {
            ShortcutPlatform::MacOs => "",
            ShortcutPlatform::Standard => "+",
        };
        let mut s = self
            .primary_tokens(platform)
            .iter()
            .map(SharedString::as_ref)
            .collect::<Vec<_>>()
            .join(sep);
        if let Some(next) = &self.chord_next {
            s.push(' ');
            s.push_str(next.label(platform).as_ref());
        }
        s
    }
}

/// Visual presentation context for [`kbd`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KbdVariant {
    /// Quiet, box-free tabular text for `DropdownMenu` / `Select` rows.
    Menu,
    /// Subtle miniature keycaps for `Tooltip` popups (uses `tooltip_fg` polarity).
    Tooltip {
        /// Foreground text color of the hosting tooltip bubble.
        fg: Hsla,
    },
    /// Flat monochrome keycaps for Command Palette, settings, and inline hints.
    #[default]
    Inline,
}

/// Renders a cross-platform [`Shortcut`] using Skra's calm, unified keycap system.
#[must_use]
pub fn kbd(theme: &SkraTheme, shortcut: &Shortcut, variant: KbdVariant, disabled: bool) -> Div {
    let platform = ShortcutPlatform::host();
    match variant {
        KbdVariant::Menu => render_menu_shortcut(theme, shortcut, platform, disabled),
        KbdVariant::Tooltip { fg } => render_tooltip_caps(theme, shortcut, platform, fg),
        KbdVariant::Inline => render_inline_caps(theme, shortcut, platform, disabled),
    }
}

fn render_menu_shortcut(
    theme: &SkraTheme,
    shortcut: &Shortcut,
    platform: ShortcutPlatform,
    disabled: bool,
) -> Div {
    let p = theme.palette;
    let fg = if theme.is_high_contrast {
        scale_alpha(p.on_surface, if disabled { 0.50 } else { 1.0 })
    } else {
        scale_alpha(p.on_surface_variant, if disabled { 0.38 } else { 0.72 })
    };
    let plus_fg = scale_alpha(fg, 0.68);
    let tokens = shortcut.primary_tokens(platform);

    let mut row = h_flex()
        .flex_shrink_0()
        .items_center()
        .gap(theme.scaled(if platform == ShortcutPlatform::MacOs {
            1.5
        } else {
            1.0
        }))
        .font_features(tabular_nums())
        .text_size(theme.scaled(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg);

    for (idx, tok) in tokens.into_iter().enumerate() {
        if idx > 0 && platform == ShortcutPlatform::Standard {
            row = row.child(div().whitespace_nowrap().text_color(plus_fg).child("+"));
        }
        row = row.child(div().whitespace_nowrap().child(tok));
    }
    if let Some(next) = &shortcut.chord_next {
        row = row.child(
            div()
                .pl(theme.scaled(4.0))
                .whitespace_nowrap()
                .child(next.label(platform)),
        );
    }
    row
}

fn render_tooltip_caps(
    theme: &SkraTheme,
    shortcut: &Shortcut,
    platform: ShortcutPlatform,
    tooltip_fg: Hsla,
) -> Div {
    let hc = theme.is_high_contrast;
    let fill = if hc {
        scale_alpha(tooltip_fg, 0.18)
    } else {
        hsla(0.0, 0.0, 1.0, 0.12)
    };
    let text_color = if hc {
        tooltip_fg
    } else {
        scale_alpha(tooltip_fg, 0.86)
    };
    let mut style = SquircleStyle::filled(theme.scaled(4.5), fill);
    if hc {
        style = style.with_border(tooltip_fg, px(1.0));
    }

    render_cap_group(
        theme,
        shortcut,
        platform,
        style,
        text_color,
        (18.0, 4.5, 11.0, 3.0),
    )
}

fn render_inline_caps(
    theme: &SkraTheme,
    shortcut: &Shortcut,
    platform: ShortcutPlatform,
    disabled: bool,
) -> Div {
    let p = theme.palette;
    let hc = theme.is_high_contrast;
    let dim = if disabled { 0.42 } else { 1.0 };
    let (bg, border, fg) = if hc {
        (
            p.surface_container_high,
            p.outline,
            scale_alpha(p.on_surface, dim),
        )
    } else if theme.is_dark {
        (
            hsla(0.0, 0.0, 1.0, 0.065 * dim),
            hsla(0.0, 0.0, 1.0, 0.11 * dim),
            scale_alpha(p.on_surface_variant, dim),
        )
    } else {
        (
            hsla(0.0, 0.0, 0.0, 0.045 * dim),
            hsla(0.0, 0.0, 0.0, 0.10 * dim),
            scale_alpha(p.on_surface_variant, dim),
        )
    };
    let style = SquircleStyle::filled(theme.scaled(5.5), bg)
        .with_border(border, px(if hc { 1.25 } else { 1.0 }));

    render_cap_group(theme, shortcut, platform, style, fg, (20.0, 5.5, 11.5, 3.5))
}

fn render_cap_group(
    theme: &SkraTheme,
    shortcut: &Shortcut,
    platform: ShortcutPlatform,
    cap_style: SquircleStyle,
    fg: Hsla,
    metrics: (f32, f32, f32, f32),
) -> Div {
    let (h_px, px_px, font_px, gap_px) = metrics;
    let make_cap = |tok: SharedString| {
        squircle_box(cap_style)
            .h(theme.scaled(h_px))
            .min_w(theme.scaled(h_px))
            .px(theme.scaled(px_px))
            .flex()
            .items_center()
            .justify_center()
            .font_features(tabular_nums())
            .text_size(theme.scaled(font_px))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .whitespace_nowrap()
            .child(tok)
    };

    let mut row = h_flex()
        .flex_shrink_0()
        .items_center()
        .gap(theme.scaled(gap_px));
    for tok in shortcut.primary_tokens(platform) {
        row = row.child(make_cap(tok));
    }
    if let Some(next) = &shortcut.chord_next {
        row = row.child(
            div()
                .pl(theme.scaled(3.0))
                .child(make_cap(next.label(platform))),
        );
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_formats_canonical_order_for_macos_and_standard() {
        let sc = Shortcut {
            modifiers: KeyModifiers::PRIMARY
                .union(KeyModifiers::SHIFT)
                .union(KeyModifiers::ALT),
            key: KeyToken::Char("k".into()),
            chord_next: None,
        };
        assert_eq!(sc.format(ShortcutPlatform::MacOs), "⌥⇧⌘K");
        assert_eq!(sc.format(ShortcutPlatform::Standard), "Ctrl+Alt+Shift+K");

        let del = Shortcut::key_only(KeyToken::Delete);
        assert_eq!(del.format(ShortcutPlatform::MacOs), "⌦");
        assert_eq!(del.format(ShortcutPlatform::Standard), "Del");

        let chord = Shortcut::key_only(KeyToken::Char("g".into())).then(KeyToken::Char("i".into()));
        assert_eq!(chord.format(ShortcutPlatform::Standard), "G I");
    }
}
