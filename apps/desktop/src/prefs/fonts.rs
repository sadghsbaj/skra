//! Symlink-safe custom `.ttf`/`.otf`/`.ttc` font validation, atomic import into
//! `<config>/fonts/`, and GPUI text-system registration with deduplicated caching and
//! graceful fallback to bundled fonts (Spec 07 §2b).

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use gpui_kit::{App, Global};
use skra_storage::safe_io::{read_regular_file_bounded, write_atomic_file};
use uuid::Uuid;

use crate::prefs::{
    FontWeightSlot, ImportedFontSet, ensure_dir_not_symlink, set_owner_only_dir_perms,
};

/// Minimum plausible byte size for a valid OpenType/TrueType font file.
pub const MIN_CUSTOM_FONT_BYTES: usize = 128;

/// Maximum accepted byte size for a single imported font file (16 MiB).
pub const MAX_CUSTOM_FONT_BYTES: u64 = 16 * 1024 * 1024;

/// Aggregate byte cap for all faces loaded in one [`ImportedFontSet`] (32 MiB).
pub const MAX_FONT_SET_TOTAL_BYTES: usize = 32 * 1024 * 1024;

/// Maximum number of stored font files allowed in `<config>/fonts/`.
pub const MAX_STORED_FONT_FILES: usize = 64;

/// Maximum allowed length for the sanitized base stem of an imported font file.
const MAX_STEM_LEN: usize = 48;

/// Maximum allowed byte length of a stored font filename.
const MAX_STORED_FILENAME_LEN: usize = 128;

/// Windows reserved device base names rejected on all platforms for portability.
const WINDOWS_RESERVED_STEMS: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Validated loaded custom font file path paired with its raw SFNT/OTF byte payload.
pub type LoadedFontPayload = (PathBuf, Cow<'static, [u8]>);

/// GPUI global cache tracking which imported font file paths have already been passed to
/// `cx.text_system().add_fonts(...)`, preventing repeated disk reads and unbounded buffer leaks.
#[derive(Default)]
struct RegisteredImportedFonts {
    loaded_paths: HashSet<PathBuf>,
}

impl Global for RegisteredImportedFonts {}

/// Validation & I/O errors during custom font import or loading.
#[derive(Debug, thiserror::Error)]
pub enum FontImportError {
    /// File extension is not `.ttf`, `.otf`, or `.ttc`.
    #[error("unsupported font extension (expected .ttf, .otf, or .ttc)")]
    UnsupportedExtension,
    /// File is empty or below [`MIN_CUSTOM_FONT_BYTES`].
    #[error("font file is too small to be valid ({0} bytes)")]
    TooSmall(usize),
    /// Header or SFNT table directory is malformed or truncated.
    #[error("invalid font file structure (not a valid TTF/OTF/TTC font)")]
    InvalidHeader,
    /// Stored font filename failed strict allowlist validation.
    #[error("invalid stored font filename")]
    InvalidFileName,
    /// Aggregate font set size or stored font directory quota exceeded.
    #[error("font storage quota exceeded")]
    QuotaExceeded,
    /// Underlying symlink-/FIFO-safe I/O error (including per-file size cap violation).
    #[error("font I/O error: {0}")]
    Storage(#[from] skra_storage::StorageError),
}

/// Validates that `bytes` represent a structurally plausible `.ttf`/`.otf`/`.ttc` font payload
/// (checking SFNT offset table, table record bounds, and required `head`/`name` tables).
///
/// # Errors
/// Returns [`FontImportError::TooSmall`] or [`FontImportError::InvalidHeader`] on failure.
pub fn validate_font_bytes(bytes: &[u8]) -> Result<(), FontImportError> {
    if bytes.len() < MIN_CUSTOM_FONT_BYTES {
        return Err(FontImportError::TooSmall(bytes.len()));
    }
    let Some(magic) = bytes.get(0..4) else {
        return Err(FontImportError::InvalidHeader);
    };
    if magic == b"ttcf" {
        return validate_ttc_header(bytes);
    }
    validate_sfnt_at(bytes, 0)
}

fn validate_ttc_header(bytes: &[u8]) -> Result<(), FontImportError> {
    if bytes.len() < 16 {
        return Err(FontImportError::InvalidHeader);
    }
    let num_fonts = read_u32_be(bytes, 8)?;
    if num_fonts == 0 || num_fonts > 64 {
        return Err(FontImportError::InvalidHeader);
    }
    let first_offset =
        usize::try_from(read_u32_be(bytes, 12)?).map_err(|_| FontImportError::InvalidHeader)?;
    validate_sfnt_at(bytes, first_offset)
}

fn validate_sfnt_at(bytes: &[u8], offset: usize) -> Result<(), FontImportError> {
    let header_end = offset
        .checked_add(12)
        .ok_or(FontImportError::InvalidHeader)?;
    let header = bytes
        .get(offset..header_end)
        .ok_or(FontImportError::InvalidHeader)?;
    let magic = &header[0..4];
    let valid_sfnt = magic == [0x00, 0x01, 0x00, 0x00] || magic == b"OTTO" || magic == b"true";
    if !valid_sfnt {
        return Err(FontImportError::InvalidHeader);
    }
    let num_tables = usize::from(u16::from_be_bytes([header[4], header[5]]));
    if !(2..=128).contains(&num_tables) {
        return Err(FontImportError::InvalidHeader);
    }
    let dir_bytes = num_tables
        .checked_mul(16)
        .and_then(|n| header_end.checked_add(n))
        .ok_or(FontImportError::InvalidHeader)?;
    if dir_bytes > bytes.len() {
        return Err(FontImportError::InvalidHeader);
    }

    let mut has_head = false;
    let mut has_name = false;
    for ix in 0..num_tables {
        let rec_off = header_end + ix * 16;
        let rec = bytes
            .get(rec_off..rec_off + 16)
            .ok_or(FontImportError::InvalidHeader)?;
        let tag = &rec[0..4];
        let tbl_off =
            usize::try_from(read_u32_be(rec, 8)?).map_err(|_| FontImportError::InvalidHeader)?;
        let tbl_len =
            usize::try_from(read_u32_be(rec, 12)?).map_err(|_| FontImportError::InvalidHeader)?;
        let tbl_end = tbl_off
            .checked_add(tbl_len)
            .ok_or(FontImportError::InvalidHeader)?;
        if tbl_len == 0 || tbl_end > bytes.len() {
            return Err(FontImportError::InvalidHeader);
        }
        if tag == b"head" {
            has_head = true;
        } else if tag == b"name" {
            has_name = true;
        }
    }

    if !has_head || !has_name {
        return Err(FontImportError::InvalidHeader);
    }
    Ok(())
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Result<u32, FontImportError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or(FontImportError::InvalidHeader)?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Validates, copies atomically into `fonts_dir`, and returns the stored relative filename
/// for a user-supplied `.ttf`/`.otf`/`.ttc` font file.
///
/// Uses `skra_storage::safe_io` (`O_NOFOLLOW | O_NONBLOCK`, size cap, atomic `create_new` +
/// `fsync` + `rename`) so symlinks, FIFOs, and oversized files fail closed.
///
/// # Errors
/// Returns [`FontImportError`] if extension, SFNT structure, quota, or safe-IO checks fail.
pub fn import_font_file(
    source_path: &Path,
    fonts_dir: &Path,
    slot: FontWeightSlot,
) -> Result<String, FontImportError> {
    ensure_dir_not_symlink(fonts_dir)?;
    check_fonts_dir_quota(fonts_dir)?;

    let ext = source_path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| matches!(e.as_str(), "ttf" | "otf" | "ttc"))
        .ok_or(FontImportError::UnsupportedExtension)?;

    let bytes = read_regular_file_bounded(source_path, MAX_CUSTOM_FONT_BYTES)?;
    validate_font_bytes(&bytes)?;

    let raw_stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("custom-font");
    let stem = sanitize_stem(raw_stem);
    let slot_tag = match slot {
        FontWeightSlot::Regular => "regular",
        FontWeightSlot::Medium => "medium",
        FontWeightSlot::SemiBold => "semibold",
        FontWeightSlot::Bold => "bold",
        FontWeightSlot::Italic => "italic",
    };
    // Use full 32-hex UUIDv7 (including the 74-bit random tail) to prevent same-ms collisions.
    let unique = Uuid::now_v7().simple().to_string();
    let file_name = format!("{stem}-{slot_tag}-{unique}.{ext}");
    let dest_path = resolve_stored_font_path(fonts_dir, &file_name)?;
    write_atomic_file(&dest_path, &bytes)?;
    set_owner_only_dir_perms(fonts_dir);
    Ok(file_name)
}

fn check_fonts_dir_quota(fonts_dir: &Path) -> Result<(), FontImportError> {
    match std::fs::read_dir(fonts_dir) {
        Ok(entries) => {
            let count = entries.filter_map(Result::ok).count();
            if count >= MAX_STORED_FONT_FILES {
                return Err(FontImportError::QuotaExceeded);
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(FontImportError::Storage(skra_storage::StorageError::Io {
            path: fonts_dir.to_path_buf(),
            source: err,
        })),
    }
}

/// Loads all validated font payloads referenced by `set` from `fonts_dir`.
///
/// Enforces strict allowlist validation on filenames (blocking drive letters, ADS `:`,
/// path traversal, control chars, Windows reserved device names, and non-font extensions),
/// verifies `fonts_dir` is not a symlink, and caps aggregate memory at
/// [`MAX_FONT_SET_TOTAL_BYTES`].
///
/// # Errors
/// Returns [`FontImportError`] if any configured file is invalid, missing, oversized, or unsafe.
pub fn load_imported_font_set(
    fonts_dir: &Path,
    set: &ImportedFontSet,
) -> Result<Vec<LoadedFontPayload>, FontImportError> {
    ensure_dir_not_symlink(fonts_dir)?;
    let names = set.file_names();
    if names.is_empty() {
        return Err(FontImportError::InvalidFileName);
    }
    let mut payloads = Vec::with_capacity(names.len());
    let mut total_bytes: usize = 0;
    for name in names {
        let safe_path = resolve_stored_font_path(fonts_dir, name)?;
        let bytes = read_regular_file_bounded(&safe_path, MAX_CUSTOM_FONT_BYTES)?;
        total_bytes = total_bytes
            .checked_add(bytes.len())
            .ok_or(FontImportError::QuotaExceeded)?;
        if total_bytes > MAX_FONT_SET_TOTAL_BYTES {
            return Err(FontImportError::QuotaExceeded);
        }
        validate_font_bytes(&bytes)?;
        payloads.push((safe_path, Cow::Owned(bytes)));
    }
    Ok(payloads)
}

/// Registers any not-yet-loaded font files from `set` with GPUI's text system once per
/// `App` lifetime, and verifies that `set.family_name` actually resolves in the text system.
///
/// Never panics or leaks memory on repeated theme toggles; returns `false` on any failure
/// so callers fall back cleanly to Skra's bundled `Inter` / `JetBrains Mono`.
#[must_use]
pub fn try_register_imported_font_set(
    fonts_dir: &Path,
    set: &ImportedFontSet,
    cx: &mut App,
) -> bool {
    let family = set.family_name.trim();
    if family.is_empty() || family.chars().any(char::is_control) {
        return false;
    }

    if !cx.has_global::<RegisteredImportedFonts>() {
        cx.set_global(RegisteredImportedFonts::default());
    }

    let names = set.file_names();
    if names.is_empty() {
        return false;
    }
    if ensure_dir_not_symlink(fonts_dir).is_err() {
        return false;
    }

    let mut pending_paths = Vec::new();
    for name in names {
        let Ok(path) = resolve_stored_font_path(fonts_dir, name) else {
            return false;
        };
        let already_loaded = cx
            .global::<RegisteredImportedFonts>()
            .loaded_paths
            .contains(&path);
        if !already_loaded {
            pending_paths.push(path);
        }
    }

    if !pending_paths.is_empty() {
        let Ok(loaded) = load_imported_font_set(fonts_dir, set) else {
            return false;
        };
        let to_register: Vec<(PathBuf, Cow<'static, [u8]>)> = loaded
            .into_iter()
            .filter(|(p, _)| pending_paths.contains(p))
            .collect();
        let raw_buffers: Vec<Cow<'static, [u8]>> =
            to_register.iter().map(|(_, b)| b.clone()).collect();
        if cx.text_system().add_fonts(raw_buffers).is_err() {
            return false;
        }
        let cache = cx.global_mut::<RegisteredImportedFonts>();
        for (path, _) in to_register {
            cache.loaded_paths.insert(path);
        }
    }

    font_family_is_available(family, cx)
}

/// Checks whether a font family name is genuinely registered in GPUI's text system.
#[must_use]
pub fn font_family_is_available(family: &str, cx: &App) -> bool {
    let trimmed = family.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    cx.text_system()
        .all_font_names()
        .iter()
        .any(|name| name.eq_ignore_ascii_case(trimmed))
}

fn resolve_stored_font_path(fonts_dir: &Path, file_name: &str) -> Result<PathBuf, FontImportError> {
    if file_name.is_empty()
        || file_name.len() > MAX_STORED_FILENAME_LEN
        || file_name.starts_with('.')
        || file_name.ends_with('.')
        || file_name.ends_with(' ')
        || file_name.contains("..")
        || !file_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(FontImportError::InvalidFileName);
    }

    let rel = Path::new(file_name);
    let mut comps = rel.components();
    let Some(Component::Normal(_)) = comps.next() else {
        return Err(FontImportError::InvalidFileName);
    };
    if comps.next().is_some() {
        return Err(FontImportError::InvalidFileName);
    }

    let ext = rel
        .extension()
        .and_then(|s| s.to_str())
        .filter(|e| {
            e.eq_ignore_ascii_case("ttf")
                || e.eq_ignore_ascii_case("otf")
                || e.eq_ignore_ascii_case("ttc")
        })
        .ok_or(FontImportError::UnsupportedExtension)?;
    let _ = ext;

    let stem = rel
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or(FontImportError::InvalidFileName)?;
    let base_stem = stem.split('.').next().unwrap_or(stem);
    if base_stem.is_empty()
        || WINDOWS_RESERVED_STEMS
            .iter()
            .any(|res| base_stem.eq_ignore_ascii_case(res))
    {
        return Err(FontImportError::InvalidFileName);
    }

    Ok(fonts_dir.join(rel))
}

fn sanitize_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_STEM_LEN));
    for ch in raw.chars() {
        if out.len() >= MAX_STEM_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_whitespace() && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(['-', '_']);
    if trimmed.is_empty()
        || WINDOWS_RESERVED_STEMS
            .iter()
            .any(|res| trimmed.eq_ignore_ascii_case(res))
    {
        "custom-font".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_valid_sfnt_ttf() -> Vec<u8> {
        // Minimal structurally valid SFNT offset table (12 bytes) + 2 table records (32 bytes)
        // pointing to in-bounds `head` and `name` payload regions.
        let mut bytes = vec![0u8; 256];
        bytes[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        bytes[4..6].copy_from_slice(&2_u16.to_be_bytes());
        // Record 0: `head` at offset 64, len 54
        bytes[12..16].copy_from_slice(b"head");
        bytes[20..24].copy_from_slice(&64_u32.to_be_bytes());
        bytes[24..28].copy_from_slice(&54_u32.to_be_bytes());
        // Record 1: `name` at offset 128, len 64
        bytes[28..32].copy_from_slice(b"name");
        bytes[36..40].copy_from_slice(&128_u32.to_be_bytes());
        bytes[40..44].copy_from_slice(&64_u32.to_be_bytes());
        bytes
    }

    #[test]
    fn rejects_shallow_magic_without_valid_sfnt_tables_and_bad_extensions() {
        assert!(matches!(
            validate_font_bytes(&[0u8; 16]),
            Err(FontImportError::TooSmall(16))
        ));
        // 4 magic bytes followed by zeroes must be rejected (num_tables == 0).
        let mut fake_magic_only = vec![0u8; 256];
        fake_magic_only[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        assert!(matches!(
            validate_font_bytes(&fake_magic_only),
            Err(FontImportError::InvalidHeader)
        ));
        assert!(validate_font_bytes(&fake_valid_sfnt_ttf()).is_ok());

        let dir = tempfile::tempdir();
        assert!(dir.is_ok());
        let Ok(dir) = dir else { return };
        let bad_ext = dir.path().join("notes.txt");
        assert!(write_atomic_file(&bad_ext, &fake_valid_sfnt_ttf()).is_ok());
        assert!(matches!(
            import_font_file(&bad_ext, &dir.path().join("fonts"), FontWeightSlot::Regular),
            Err(FontImportError::UnsupportedExtension)
        ));
    }

    #[test]
    fn rejects_windows_drive_prefix_ads_reserved_names_and_traversal() {
        let dir = tempfile::tempdir();
        assert!(dir.is_ok());
        let Ok(dir) = dir else { return };
        let fonts_dir = dir.path().join("fonts");

        for bad in [
            "../escape.ttf",
            "D:evil.ttf",
            "foo.ttf:ads",
            "CON.ttf",
            "nul.otf",
            "COM1.ttf",
            "trailing-dot.ttf.",
            "bad\0name.ttf",
            "script.exe",
        ] {
            assert!(
                resolve_stored_font_path(&fonts_dir, bad).is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn imports_unique_same_millisecond_files_and_deduplicates_set_loads() {
        let dir = tempfile::tempdir();
        assert!(dir.is_ok());
        let Ok(dir) = dir else { return };

        let src = dir.path().join("My Custom Font.ttf");
        let fonts_dir = dir.path().join("fonts");
        assert!(write_atomic_file(&src, &fake_valid_sfnt_ttf()).is_ok());

        let f1 = import_font_file(&src, &fonts_dir, FontWeightSlot::Regular);
        let f2 = import_font_file(&src, &fonts_dir, FontWeightSlot::Regular);
        assert!(f1.is_ok() && f2.is_ok());
        let (Ok(file1), Ok(file2)) = (f1, f2) else {
            return;
        };
        assert_ne!(file1, file2, "full UUIDv7 must prevent same-ms collision");
        assert!(
            Path::new(&file1)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf"))
        );

        // Duplicate references across slots must deduplicate to a single load.
        let set = ImportedFontSet {
            family_name: "My Custom Font".to_owned(),
            regular: Some(file1.clone()),
            bold: Some(file1),
            ..ImportedFontSet::default()
        };
        let loaded = load_imported_font_set(&fonts_dir, &set);
        assert!(loaded.is_ok());
        if let Ok(payloads) = loaded {
            assert_eq!(payloads.len(), 1);
            assert_eq!(payloads[0].1.len(), 256);
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_font_source_and_symlink_fonts_dir() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir();
        assert!(dir.is_ok());
        let Ok(dir) = dir else { return };

        let real = dir.path().join("real.ttf");
        let link = dir.path().join("link.ttf");
        assert!(write_atomic_file(&real, &fake_valid_sfnt_ttf()).is_ok());
        assert!(symlink(&real, &link).is_ok());

        assert!(
            import_font_file(&link, &dir.path().join("fonts"), FontWeightSlot::Regular).is_err()
        );

        let real_fonts = dir.path().join("real_fonts");
        assert!(std::fs::create_dir_all(&real_fonts).is_ok());
        let link_fonts = dir.path().join("link_fonts");
        assert!(symlink(&real_fonts, &link_fonts).is_ok());
        assert!(import_font_file(&real, &link_fonts, FontWeightSlot::Regular).is_err());
    }
}
