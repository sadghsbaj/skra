//! Device-local desktop preferences, atomic `safe_io` persistence, OS accessibility/WM
//! signal adapters, and custom font validation/import.

pub mod fonts;
pub mod os;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use skra_storage::safe_io::{read_regular_file_bounded, write_atomic_file};
use uuid::Uuid;

/// Current serialized schema version of `preferences.json`.
pub const PREFERENCES_SCHEMA_VERSION: u32 = 1;

/// Upper bound when loading `preferences.json` into memory (256 KiB).
pub const MAX_PREFERENCES_FILE_BYTES: u64 = 256 * 1024;

/// Maximum number of recent `.skra` bundle entries retained in preferences.
pub const MAX_RECENT_BUNDLES: usize = 32;

/// Maximum UTF-8 byte length of sanitized display names and font family names.
pub const MAX_LABEL_LEN: usize = 128;

/// Minimum resizable sidebar width in logical pixels (Spec 09 §4).
pub const SIDEBAR_MIN_WIDTH_PX: f32 = 184.0;

/// Default sidebar width in logical pixels.
pub const SIDEBAR_DEFAULT_WIDTH_PX: f32 = 248.0;

/// Maximum resizable sidebar width in logical pixels (Spec 09 §4).
pub const SIDEBAR_MAX_WIDTH_PX: f32 = 360.0;

/// Light/Dark appearance preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppearancePref {
    /// Follow the operating system's Light/Dark mode.
    #[default]
    System,
    /// Force Light mode.
    Light,
    /// Force Dark mode.
    Dark,
}

/// Contrast level preference (Spec 07 §2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContrastPref {
    /// Follow the operating system's contrast preference.
    #[default]
    System,
    /// Standard Neutral Inverted contrast.
    Standard,
    /// Elevated contrast (mapped onto high-contrast tokens on desktop).
    Medium,
    /// High Contrast (WCAG AAA, explicit borders, forced opaque backdrop).
    High,
}

/// Motion preference (Spec 07 §2, Spec 09 §5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionPref {
    /// Follow the operating system's reduced-motion setting.
    #[default]
    System,
    /// Enable full Cubic-Bezier + targeted Spring animations.
    Full,
    /// Reduce motion to calm opacity fades / instant transitions.
    Reduced,
}

/// Explicit application UI scale steps independent of OS DPI (Spec 09 §2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiScale {
    /// Follow system 100% base scale (16 px root rem).
    #[default]
    System,
    /// Compact 85% scale.
    Pct85,
    /// Slightly compact 90% scale.
    Pct90,
    /// Explicit 100% scale.
    Pct100,
    /// Comfortable 110% scale.
    Pct110,
    /// Large 125% scale.
    Pct125,
}

impl UiScale {
    /// Ordered selectable presets for Settings and Gallery controls.
    pub const ALL: [Self; 6] = [
        Self::System,
        Self::Pct85,
        Self::Pct90,
        Self::Pct100,
        Self::Pct110,
        Self::Pct125,
    ];

    /// Numeric multiplier applied to the 16 px root font size (`Theme.font_size`).
    #[must_use]
    pub const fn factor(self) -> f32 {
        match self {
            Self::System | Self::Pct100 => 1.0,
            Self::Pct85 => 0.85,
            Self::Pct90 => 0.90,
            Self::Pct110 => 1.10,
            Self::Pct125 => 1.25,
        }
    }

    /// Concise human-readable label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Pct85 => "85 %",
            Self::Pct90 => "90 %",
            Self::Pct100 => "100 %",
            Self::Pct110 => "110 %",
            Self::Pct125 => "125 %",
        }
    }
}

/// Desktop window backdrop translucency preference (Spec 07 §3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowBackdropPref {
    /// Fully opaque surfaces (default; forced whenever effective contrast is High).
    #[default]
    Solid,
    /// Translucent/blurred OS window backdrop behind the sidebar; workspace stays solid.
    Sidebar,
    /// Translucent/blurred OS backdrop across the window chrome.
    FullWindow,
}

impl WindowBackdropPref {
    /// Concise German label for UI toggles.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Solid => "Solid",
            Self::Sidebar => "Sidebar",
            Self::FullWindow => "Fenster",
        }
    }
}

/// Desktop window titlebar / chrome mode (Spec 09 §3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowChromePref {
    /// Auto-detect: `Borderless` on Tiling WMs (Hyprland/Sway/Niri/i3), `Integrated` elsewhere.
    #[default]
    Auto,
    /// Integrated Skra header with platform window controls (no tabs in titlebar).
    Integrated,
    /// OS-drawn standard server-side titlebar.
    Native,
    /// Zero-height borderless window for tiling window managers.
    Borderless,
}

/// Font weight slot for Progressive Disclosure custom font imports (Spec 07 §2b).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontWeightSlot {
    /// Base / variable font file (required default slot).
    Regular,
    /// Optional 500 weight file.
    Medium,
    /// Optional 600 weight file.
    SemiBold,
    /// Optional 700 weight file.
    Bold,
    /// Optional italic face file.
    Italic,
}

/// Set of imported `.ttf`/`.otf` filenames relative to `<config_dir>/fonts/`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImportedFontSet {
    /// Display family name resolved for GPUI (`font_family(...)`).
    pub family_name: String,
    /// Base / variable font filename inside `<config_dir>/fonts/`.
    pub regular: Option<String>,
    /// Optional `Medium` font filename inside `<config_dir>/fonts/`.
    pub medium: Option<String>,
    /// Optional `SemiBold` font filename inside `<config_dir>/fonts/`.
    pub semibold: Option<String>,
    /// Optional `Bold` font filename inside `<config_dir>/fonts/`.
    pub bold: Option<String>,
    /// Optional `Italic` font filename inside `<config_dir>/fonts/`.
    pub italic: Option<String>,
}

impl ImportedFontSet {
    /// Returns deduplicated configured relative filenames in deterministic load order.
    #[must_use]
    pub fn file_names(&self) -> Vec<&str> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for name in [
            self.regular.as_deref(),
            self.medium.as_deref(),
            self.semibold.as_deref(),
            self.bold.as_deref(),
            self.italic.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if seen.insert(name) {
                out.push(name);
            }
        }
        out
    }
}

/// Font source selection for UI or monospace typography (Spec 07 §2b).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FontChoice {
    /// Use Skra's bundled default (`Inter` for UI, `JetBrains Mono` for mono).
    #[default]
    Bundled,
    /// Use the operating system default UI / monospace font.
    System,
    /// Use an installed system font family discovered via GPUI `all_font_names()`.
    Installed {
        /// Exact font family name.
        family: String,
    },
    /// Use user-imported `.ttf`/`.otf` font files stored under `<config_dir>/fonts/`.
    Imported {
        /// Imported font family and weight files.
        files: ImportedFontSet,
    },
}

/// Reorderable & toggleable sections in the desktop sidebar (Spec 09 §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarSectionId {
    /// Pinned favorite views & records.
    Favorites,
    /// Database tables.
    Tables,
    /// Cross-table dashboards.
    Dashboards,
    /// Typst report templates.
    Reports,
    /// QuickJS-ng scripts & automations.
    Scripts,
}

/// Configuration for a single sidebar section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarSectionPref {
    /// Section identifier.
    pub id: SidebarSectionId,
    /// Whether the user has enabled this section (still hidden if empty via Progressive Disclosure).
    pub visible: bool,
}

/// Reorderable & toggleable modules in the 24 px desktop status bar (Spec 09 §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusBarItemId {
    /// Optional database color indicator.
    DbColorDot,
    /// Active row / filter match count.
    RowCount,
    /// Last query latency readout.
    QueryLatency,
    /// Sync status dot.
    SyncStatus,
}

/// Configuration for a single status bar item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusBarItemPref {
    /// Status bar item identifier.
    pub id: StatusBarItemId,
    /// Whether this module is displayed.
    pub visible: bool,
}

/// Recently opened `.skra` bundle entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentBundleEntry {
    /// Canonical filesystem path to the `.skra` bundle directory.
    pub path: PathBuf,
    /// Cached display name for the Welcome screen.
    pub display_name: String,
    /// Last opened UTC timestamp in milliseconds.
    pub last_opened_ms: i64,
}

/// Strict opt-in external & AI integration flags (all `false` by default; Spec 09 §1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OptInIntegrations {
    /// Strict opt-in AI switch (default `false` — zero AI UI elements when `false`).
    pub ai_enabled: bool,
    /// Strict opt-in external HTTP/automation API switch (default `false`).
    pub external_api_enabled: bool,
}

/// Device-local desktop preferences stored in `<config_dir>/preferences.json` (never synced).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPreferences {
    /// Schema version for forward-compatible migrations.
    pub schema_version: u32,
    /// Light / Dark / System appearance.
    pub appearance: AppearancePref,
    /// System / Standard / Medium / High contrast.
    pub contrast: ContrastPref,
    /// System / Full / Reduced motion.
    pub motion: MotionPref,
    /// App-specific UI scale multiplier.
    pub ui_scale: UiScale,
    /// Window backdrop translucency (`Solid` default; forced solid on High Contrast).
    pub window_backdrop: WindowBackdropPref,
    /// Window titlebar / chrome style (`Auto` detects Hyprland/Sway/Niri/i3 -> `Borderless`).
    pub window_chrome: WindowChromePref,
    /// Primary UI font selection.
    pub ui_font: FontChoice,
    /// Monospace font selection (formulas, scripts, tabular numerals).
    pub mono_font: FontChoice,
    /// User's intended sidebar visibility (never overwritten by temporary narrow window clamps).
    pub sidebar_visible: bool,
    /// User's intended sidebar width (`184.0..=360.0` px).
    pub sidebar_width_px: f32,
    /// Ordered sidebar sections and visibility preferences.
    pub sidebar_sections: Vec<SidebarSectionPref>,
    /// Whether the 24 px bottom status bar is shown.
    pub status_bar_visible: bool,
    /// Ordered status bar items and visibility preferences.
    pub status_bar_items: Vec<StatusBarItemPref>,
    /// Recently opened `.skra` bundles (newest first, capped at `MAX_RECENT_BUNDLES`).
    pub recent_bundles: Vec<RecentBundleEntry>,
    /// Strict opt-in AI and external interface toggles (all off by default).
    pub integrations: OptInIntegrations,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            schema_version: PREFERENCES_SCHEMA_VERSION,
            appearance: AppearancePref::System,
            contrast: ContrastPref::System,
            motion: MotionPref::System,
            ui_scale: UiScale::System,
            window_backdrop: WindowBackdropPref::Solid,
            window_chrome: WindowChromePref::Auto,
            ui_font: FontChoice::Bundled,
            mono_font: FontChoice::Bundled,
            sidebar_visible: true,
            sidebar_width_px: SIDEBAR_DEFAULT_WIDTH_PX,
            sidebar_sections: default_sidebar_sections(),
            status_bar_visible: true,
            status_bar_items: default_status_bar_items(),
            recent_bundles: Vec::new(),
            integrations: OptInIntegrations::default(),
        }
    }
}

impl AppPreferences {
    /// Clamps numeric bounds, deduplicates & completes ordered lists, and strips control
    /// characters so hand-edited JSON can never produce non-finite dimensions or unbounded data.
    pub fn sanitize(&mut self) {
        self.schema_version = PREFERENCES_SCHEMA_VERSION;
        if !self.sidebar_width_px.is_finite() {
            self.sidebar_width_px = SIDEBAR_DEFAULT_WIDTH_PX;
        }
        self.sidebar_width_px = self
            .sidebar_width_px
            .clamp(SIDEBAR_MIN_WIDTH_PX, SIDEBAR_MAX_WIDTH_PX);

        self.sidebar_sections =
            dedup_and_complete(&self.sidebar_sections, &default_sidebar_sections(), |s| {
                s.id
            });
        self.status_bar_items =
            dedup_and_complete(&self.status_bar_items, &default_status_bar_items(), |s| {
                s.id
            });

        sanitize_font_choice(&mut self.ui_font);
        sanitize_font_choice(&mut self.mono_font);

        let mut seen_paths = HashSet::new();
        let mut clean_recent =
            Vec::with_capacity(self.recent_bundles.len().min(MAX_RECENT_BUNDLES));
        for entry in &self.recent_bundles {
            let path_str = entry.path.to_string_lossy();
            if path_str.trim().is_empty() || path_str.contains('\0') {
                continue;
            }
            if seen_paths.insert(entry.path.clone()) {
                clean_recent.push(RecentBundleEntry {
                    path: entry.path.clone(),
                    display_name: sanitize_label(&entry.display_name),
                    last_opened_ms: entry.last_opened_ms,
                });
                if clean_recent.len() >= MAX_RECENT_BUNDLES {
                    break;
                }
            }
        }
        self.recent_bundles = clean_recent;
    }
}

fn dedup_and_complete<T, K>(items: &[T], defaults: &[T], key_fn: impl Fn(&T) -> K) -> Vec<T>
where
    T: Copy,
    K: Eq + std::hash::Hash,
{
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(defaults.len());
    for item in items {
        if seen.insert(key_fn(item)) {
            out.push(*item);
        }
    }
    for def in defaults {
        if seen.insert(key_fn(def)) {
            out.push(*def);
        }
    }
    out
}

fn sanitize_font_choice(choice: &mut FontChoice) {
    match choice {
        FontChoice::Bundled | FontChoice::System => {}
        FontChoice::Installed { family } => {
            *family = sanitize_label(family);
        }
        FontChoice::Imported { files } => {
            files.family_name = sanitize_label(&files.family_name);
        }
    }
}

/// Strips control characters, trims whitespace, and caps UTF-8 byte length safely on a char
/// boundary at [`MAX_LABEL_LEN`].
#[must_use]
pub fn sanitize_label(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if out.len() + ch.len_utf8() > MAX_LABEL_LEN {
            break;
        }
        out.push(ch);
    }
    out
}

#[must_use]
fn default_sidebar_sections() -> Vec<SidebarSectionPref> {
    vec![
        SidebarSectionPref {
            id: SidebarSectionId::Favorites,
            visible: true,
        },
        SidebarSectionPref {
            id: SidebarSectionId::Tables,
            visible: true,
        },
        SidebarSectionPref {
            id: SidebarSectionId::Dashboards,
            visible: true,
        },
        SidebarSectionPref {
            id: SidebarSectionId::Reports,
            visible: true,
        },
        SidebarSectionPref {
            id: SidebarSectionId::Scripts,
            visible: true,
        },
    ]
}

#[must_use]
fn default_status_bar_items() -> Vec<StatusBarItemPref> {
    vec![
        StatusBarItemPref {
            id: StatusBarItemId::DbColorDot,
            visible: true,
        },
        StatusBarItemPref {
            id: StatusBarItemId::RowCount,
            visible: true,
        },
        StatusBarItemPref {
            id: StatusBarItemId::QueryLatency,
            visible: true,
        },
        StatusBarItemPref {
            id: StatusBarItemId::SyncStatus,
            visible: true,
        },
    ]
}

/// Outcome of loading [`AppPreferences`] from disk.
#[derive(Clone, Debug)]
pub struct PreferencesLoadOutcome {
    /// Loaded and sanitized preferences (or defaults if missing/corrupt/incompatible).
    pub prefs: AppPreferences,
    /// Set when an existing `preferences.json` was corrupt or from a newer schema version and
    /// backed up atomically before falling back to defaults.
    pub corrupt_backup: Option<PathBuf>,
}

/// Errors produced by [`PreferencesStore`].
#[derive(Debug, thiserror::Error)]
pub enum PreferencesError {
    /// Could not determine a platform configuration directory.
    #[error("unable to resolve platform configuration directory")]
    NoConfigDir,
    /// Failed serializing preferences JSON.
    #[error("failed serializing preferences: {0}")]
    Serialize(#[from] serde_json::Error),
    /// Underlying symlink-/FIFO-safe storage I/O error.
    #[error("preferences I/O error: {0}")]
    Storage(#[from] skra_storage::StorageError),
}

/// Ensures `dir`, if it already exists, is a real directory and NOT a symlink (protecting
/// read-path lookups whose leaf `O_NOFOLLOW` does not cover parent directory symlinks).
pub(crate) fn ensure_dir_not_symlink(dir: &Path) -> Result<(), skra_storage::StorageError> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(skra_storage::StorageError::InvalidState {
                    code: "symlink_not_allowed",
                });
            }
            if !meta.file_type().is_dir() {
                return Err(skra_storage::StorageError::InvalidState {
                    code: "expected_directory",
                });
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(skra_storage::StorageError::Io {
            path: dir.to_path_buf(),
            source: err,
        }),
    }
}

#[cfg(unix)]
pub(crate) fn set_owner_only_dir_perms(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
pub(crate) fn set_owner_only_dir_perms(_dir: &Path) {}

#[cfg(unix)]
fn set_owner_only_file_perms(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_owner_only_file_perms(_path: &Path) {}

/// Symlink-safe, crash-atomic persistence store for device-local desktop [`AppPreferences`].
#[derive(Clone, Debug)]
pub struct PreferencesStore {
    config_dir: PathBuf,
}

impl PreferencesStore {
    /// Resolves the platform-native Skra desktop config directory:
    /// - Linux: `$XDG_CONFIG_HOME/skra` or `$HOME/.config/skra`
    /// - Windows: `%APPDATA%\skra`
    /// - macOS: `~/Library/Application Support/skra`
    ///
    /// # Errors
    /// Returns [`PreferencesError::NoConfigDir`] if the OS reports no user config directory.
    pub fn default_platform() -> Result<Self, PreferencesError> {
        let base = dirs::config_dir().ok_or(PreferencesError::NoConfigDir)?;
        Ok(Self::from_dir(base.join("skra")))
    }

    /// Creates a store rooted at an explicit directory (ideal for tests and isolated profiles).
    #[must_use]
    pub fn from_dir(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
        }
    }

    /// Returns the configuration root directory (`<config_dir>`).
    #[must_use]
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// Returns the path to `preferences.json`.
    #[must_use]
    pub fn prefs_path(&self) -> PathBuf {
        self.config_dir.join("preferences.json")
    }

    /// Returns the directory where user-imported `.ttf`/`.otf` fonts are stored.
    #[must_use]
    pub fn fonts_dir(&self) -> PathBuf {
        self.config_dir.join("fonts")
    }

    /// Loads and sanitizes `preferences.json`.
    ///
    /// - Missing file (`NotFound`) cleanly returns defaults without creating a file.
    /// - Unsupported `schema_version` (`0` or `> PREFERENCES_SCHEMA_VERSION`) is backed up
    ///   atomically without overwriting the newer `preferences.json`, returning defaults.
    /// - Corrupt JSON is backed up atomically to `preferences.corrupt-<uuid>.json` and
    ///   `preferences.json` is replaced with clean defaults so repeated launches do not leak
    ///   duplicate backup files.
    /// - Symlinks (including `<config_dir>`), FIFOs, oversized files, or non-`NotFound` I/O
    ///   failures fail closed.
    ///
    /// # Errors
    /// Returns [`PreferencesError::Storage`] on symlink/FIFO/size-cap/permission errors.
    pub fn load_or_default(&self) -> Result<PreferencesLoadOutcome, PreferencesError> {
        ensure_dir_not_symlink(&self.config_dir)?;
        let path = self.prefs_path();
        let raw = match read_regular_file_bounded(&path, MAX_PREFERENCES_FILE_BYTES) {
            Ok(bytes) => bytes,
            Err(skra_storage::StorageError::NotFound(_)) => {
                return Ok(PreferencesLoadOutcome {
                    prefs: AppPreferences::default(),
                    corrupt_backup: None,
                });
            }
            Err(skra_storage::StorageError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                return Ok(PreferencesLoadOutcome {
                    prefs: AppPreferences::default(),
                    corrupt_backup: None,
                });
            }
            Err(err) => return Err(PreferencesError::Storage(err)),
        };

        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) {
            if let Some(ver) = value
                .get("schema_version")
                .and_then(serde_json::Value::as_u64)
                && (ver == 0 || ver > u64::from(PREFERENCES_SCHEMA_VERSION))
            {
                let backup_path = self
                    .config_dir
                    .join(format!("preferences.future-v{ver}-{}.json", Uuid::now_v7()));
                write_atomic_file(&backup_path, &raw)?;
                set_owner_only_file_perms(&backup_path);
                return Ok(PreferencesLoadOutcome {
                    prefs: AppPreferences::default(),
                    corrupt_backup: Some(backup_path),
                });
            }

            if let Ok(mut parsed) = serde_json::from_value::<AppPreferences>(value) {
                parsed.sanitize();
                return Ok(PreferencesLoadOutcome {
                    prefs: parsed,
                    corrupt_backup: None,
                });
            }
        }

        // Preserve corrupt bytes atomically, then reset preferences.json to clean defaults so
        // repeated launches without saving never leak unbounded duplicate backup files.
        let backup_path = self
            .config_dir
            .join(format!("preferences.corrupt-{}.json", Uuid::now_v7()));
        write_atomic_file(&backup_path, &raw)?;
        set_owner_only_file_perms(&backup_path);
        let defaults = AppPreferences::default();
        self.save(&defaults)?;
        Ok(PreferencesLoadOutcome {
            prefs: defaults,
            corrupt_backup: Some(backup_path),
        })
    }

    /// Persists `prefs` crash-atomically (`create_new` + `fsync` + `rename`, refusing symlinks)
    /// with owner-only Unix permissions (`0o700` dir, `0o600` file).
    ///
    /// # Errors
    /// Returns [`PreferencesError`] on serialization or safe-IO failures.
    pub fn save(&self, prefs: &AppPreferences) -> Result<(), PreferencesError> {
        ensure_dir_not_symlink(&self.config_dir)?;
        let mut clean = prefs.clone();
        clean.sanitize();
        let json = serde_json::to_vec_pretty(&clean)?;
        let path = self.prefs_path();
        write_atomic_file(&path, &json)?;
        set_owner_only_dir_perms(&self.config_dir);
        set_owner_only_file_perms(&path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_sanitize_clamp_and_dedup() {
        let dir = tempfile::tempdir();
        assert!(dir.is_ok());
        let Ok(dir) = dir else { return };

        let store = PreferencesStore::from_dir(dir.path().join("skra"));
        let initial = store.load_or_default();
        assert!(initial.is_ok());
        let Ok(initial) = initial else { return };
        assert!(initial.corrupt_backup.is_none());
        assert!(!initial.prefs.integrations.ai_enabled);
        assert!(!initial.prefs.integrations.external_api_enabled);

        let updated = AppPreferences {
            appearance: AppearancePref::Dark,
            contrast: ContrastPref::High,
            motion: MotionPref::Reduced,
            ui_scale: UiScale::Pct125,
            window_backdrop: WindowBackdropPref::Sidebar,
            window_chrome: WindowChromePref::Borderless,
            sidebar_width_px: 9_999.0,
            sidebar_sections: vec![
                SidebarSectionPref {
                    id: SidebarSectionId::Tables,
                    visible: true,
                },
                SidebarSectionPref {
                    id: SidebarSectionId::Tables,
                    visible: false,
                },
            ],
            ..AppPreferences::default()
        };
        assert!(store.save(&updated).is_ok());

        let loaded = store.load_or_default();
        assert!(loaded.is_ok());
        let Ok(loaded) = loaded else { return };
        assert!(loaded.corrupt_backup.is_none());
        assert!((loaded.prefs.sidebar_width_px - SIDEBAR_MAX_WIDTH_PX).abs() < f32::EPSILON);
        // Deduplicated Tables (first wins) + missing default sections appended!
        assert_eq!(loaded.prefs.sidebar_sections.len(), 5);
        assert_eq!(
            loaded.prefs.sidebar_sections[0].id,
            SidebarSectionId::Tables
        );
        assert!(loaded.prefs.sidebar_sections[0].visible);
    }

    #[test]
    fn corrupt_preferences_file_is_backed_up_once_and_reset() {
        let dir = tempfile::tempdir();
        assert!(dir.is_ok());
        let Ok(dir) = dir else { return };

        let store = PreferencesStore::from_dir(dir.path().join("skra"));
        assert!(write_atomic_file(&store.prefs_path(), b"{ invalid json !!!").is_ok());

        let outcome = store.load_or_default();
        assert!(outcome.is_ok());
        let Ok(outcome) = outcome else { return };
        assert_eq!(outcome.prefs, AppPreferences::default());
        assert!(outcome.corrupt_backup.is_some());
        if let Some(backup) = outcome.corrupt_backup {
            let backed_up = read_regular_file_bounded(&backup, MAX_PREFERENCES_FILE_BYTES);
            assert!(backed_up.is_ok());
            if let Ok(bytes) = backed_up {
                assert_eq!(bytes, b"{ invalid json !!!");
            }
        }

        // Second launch must NOT create another backup file.
        let second = store.load_or_default();
        assert!(second.is_ok());
        if let Ok(second) = second {
            assert!(second.corrupt_backup.is_none());
        }
    }

    #[test]
    fn future_schema_version_is_backed_up_without_clobbering() {
        let dir = tempfile::tempdir();
        assert!(dir.is_ok());
        let Ok(dir) = dir else { return };

        let store = PreferencesStore::from_dir(dir.path().join("skra"));
        let future_json = br#"{"schema_version":99,"future_field":"preserve-me"}"#;
        assert!(write_atomic_file(&store.prefs_path(), future_json).is_ok());

        let outcome = store.load_or_default();
        assert!(outcome.is_ok());
        let Ok(outcome) = outcome else { return };
        assert_eq!(outcome.prefs, AppPreferences::default());
        assert!(outcome.corrupt_backup.is_some());
        let still_on_disk =
            read_regular_file_bounded(&store.prefs_path(), MAX_PREFERENCES_FILE_BYTES);
        assert!(still_on_disk.is_ok());
        if let Ok(bytes) = still_on_disk {
            assert_eq!(bytes, future_json);
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_preferences_file_and_config_dir_fail_closed() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir();
        assert!(dir.is_ok());
        let Ok(dir) = dir else { return };

        let target = dir.path().join("real.json");
        assert!(write_atomic_file(&target, b"{}").is_ok());

        let config_dir = dir.path().join("skra");
        assert!(std::fs::create_dir_all(&config_dir).is_ok());
        let store = PreferencesStore::from_dir(&config_dir);
        assert!(symlink(&target, store.prefs_path()).is_ok());

        assert!(store.load_or_default().is_err());
        assert!(store.save(&AppPreferences::default()).is_err());

        // Symlinked config directory itself must also fail closed on read.
        let real_dir = dir.path().join("real_cfg");
        assert!(std::fs::create_dir_all(&real_dir).is_ok());
        let link_dir = dir.path().join("link_cfg");
        assert!(symlink(&real_dir, &link_dir).is_ok());
        let link_store = PreferencesStore::from_dir(&link_dir);
        assert!(link_store.load_or_default().is_err());
    }
}
