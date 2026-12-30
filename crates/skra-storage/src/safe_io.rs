//! Cross-platform, symlink- and FIFO-safe filesystem I/O helpers.
//!
//! Single audited implementation shared by `skra-storage`, desktop clients (`prefs/`, custom
//! font imports, API token files), and local IPC transports.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use uuid::Uuid;

use crate::bundle::resolve_canonical_path_checked;
use crate::error::StorageError;

#[cfg(unix)]
pub(crate) const fn o_nofollow_nonblock() -> i32 {
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "riscv32",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    ))]
    {
        0o400_000 | 0o4_000
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "m68k"
        )
    ))]
    {
        0o100_000 | 0o4_000
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "mips", target_arch = "mips64")
    ))]
    {
        0x20000 | 0x0080
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "sparc", target_arch = "sparc64")
    ))]
    {
        0x20000 | 0x4000
    }
    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        0x0100 | 0x0004
    }
    #[cfg(not(any(
        all(
            any(target_os = "linux", target_os = "android"),
            any(
                target_arch = "x86",
                target_arch = "x86_64",
                target_arch = "riscv32",
                target_arch = "riscv64",
                target_arch = "s390x",
                target_arch = "loongarch64",
                target_arch = "arm",
                target_arch = "aarch64",
                target_arch = "powerpc",
                target_arch = "powerpc64",
                target_arch = "m68k",
                target_arch = "mips",
                target_arch = "mips64",
                target_arch = "sparc",
                target_arch = "sparc64"
            )
        ),
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    {
        compile_error!("unsupported unix target for O_NOFOLLOW | O_NONBLOCK");
    }
}

/// Opens a regular file strictly without following symlinks and without blocking on FIFOs.
///
/// Uses `O_NOFOLLOW | O_NONBLOCK` on Unix (or `FILE_FLAG_OPEN_REPARSE_POINT` on Windows)
/// followed by an `fstat` `is_file()` verification on the opened descriptor.
///
/// # Errors
/// Returns [`StorageError::NotFound`] if the file does not exist, [`StorageError::InvalidState`]
/// if the path is a symlink (`"symlink_not_allowed"`) or not a regular file
/// (`"expected_regular_file"`), or [`StorageError::Io`] on underlying OS failure.
pub fn open_regular_file_nofollow(path: &Path) -> Result<File, StorageError> {
    let clean = strip_trailing_separators(path);
    let meta = fs::symlink_metadata(&clean).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            StorageError::NotFound(clean.clone())
        } else {
            StorageError::io(&clean, e)
        }
    })?;
    if meta.file_type().is_symlink() {
        return Err(StorageError::InvalidState {
            code: "symlink_not_allowed",
        });
    }
    if !meta.file_type().is_file() {
        return Err(StorageError::InvalidState {
            code: "expected_regular_file",
        });
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(o_nofollow_nonblock());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "opens regular input file with O_NOFOLLOW | O_NONBLOCK (or FILE_FLAG_OPEN_REPARSE_POINT) + fstat check"
    )]
    let file = opts.open(&clean).map_err(|e| {
        if is_nofollow_symlink_err(&e) {
            StorageError::InvalidState {
                code: "symlink_not_allowed",
            }
        } else if e.kind() == std::io::ErrorKind::NotFound {
            StorageError::NotFound(clean.clone())
        } else {
            StorageError::io(&clean, e)
        }
    })?;
    let fmeta = file.metadata().map_err(|e| StorageError::io(&clean, e))?;
    if !fmeta.file_type().is_file() {
        return Err(StorageError::InvalidState {
            code: "expected_regular_file",
        });
    }
    Ok(file)
}

/// Flushes a regular file to stable storage without following symlinks or blocking on FIFOs.
///
/// On Windows, `FlushFileBuffers` (`File::sync_all`) requires `GENERIC_WRITE` on the opened
/// handle (read-only handles fail with `ERROR_ACCESS_DENIED`), so this helper opens with
/// `read(true).write(true)` + `FILE_FLAG_OPEN_REPARSE_POINT` on Windows and `O_RDONLY |
/// O_NOFOLLOW | O_NONBLOCK` on Unix.
///
/// # Errors
/// Returns [`StorageError`] if the file is missing, a symlink/non-regular file, or sync fails.
pub fn fsync_regular_file_nofollow(path: &Path) -> Result<(), StorageError> {
    #[cfg(not(windows))]
    {
        let file = open_regular_file_nofollow(path)?;
        file.sync_all().map_err(|e| StorageError::io(path, e))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        let clean = strip_trailing_separators(path);
        let meta = fs::symlink_metadata(&clean).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                StorageError::NotFound(clean.clone())
            } else {
                StorageError::io(&clean, e)
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(StorageError::InvalidState {
                code: "symlink_not_allowed",
            });
        }
        if !meta.file_type().is_file() {
            return Err(StorageError::InvalidState {
                code: "expected_regular_file",
            });
        }
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let mut opts = OpenOptions::new();
        opts.read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        #[expect(
            clippy::disallowed_methods,
            reason = "Windows FlushFileBuffers requires write handle with FILE_FLAG_OPEN_REPARSE_POINT + fstat check"
        )]
        let file = opts.open(&clean).map_err(|e| StorageError::io(&clean, e))?;
        let fmeta = file.metadata().map_err(|e| StorageError::io(&clean, e))?;
        if !fmeta.file_type().is_file() {
            return Err(StorageError::InvalidState {
                code: "expected_regular_file",
            });
        }
        file.sync_all().map_err(|e| StorageError::io(&clean, e))
    }
}

/// Opens a regular file strictly without following symlinks or blocking on FIFOs, verifies its
/// size does not exceed `max_bytes`, and reads its contents with a hard `max_bytes` upper bound.
///
/// # Errors
/// Returns [`StorageError::NotFound`] if the file does not exist, [`StorageError::InvalidState`]
/// if the path is a symlink, not a regular file, or exceeds `max_bytes` (`"file_too_large"`),
/// or [`StorageError::Io`] on underlying I/O failure.
pub fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, StorageError> {
    let file = open_regular_file_nofollow(path)?;
    let meta = file.metadata().map_err(|e| StorageError::io(path, e))?;
    if meta.len() > max_bytes {
        return Err(StorageError::InvalidState {
            code: "file_too_large",
        });
    }
    let cap = usize::try_from(meta.len().min(64 * 1024)).unwrap_or(0);
    let mut raw = Vec::with_capacity(cap);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|e| StorageError::io(path, e))?;
    if u64::try_from(raw.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(StorageError::InvalidState {
            code: "file_too_large",
        });
    }
    Ok(raw)
}

fn is_nofollow_symlink_err(err: &std::io::Error) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        err.raw_os_error() == Some(40) // ELOOP
    }
    #[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
    {
        matches!(err.raw_os_error(), Some(62 | 31)) // ELOOP | EMLINK
    }
    #[cfg(any(target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly"))]
    {
        matches!(err.raw_os_error(), Some(62 | 31 | 79)) // ELOOP | EMLINK | EFTYPE
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    {
        let _ = err;
        false
    }
}

/// Strips redundant trailing path separators (except root `/` or drive root) so
/// `symlink_metadata`, `rename`, and `remove_dir` never follow a trailing-slash symlink.
pub(crate) fn strip_trailing_separators(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        normalized.push(comp.as_os_str());
    }
    if normalized.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        normalized
    }
}

fn check_dir_component_not_symlink(path: &Path) -> Result<(), StorageError> {
    if path.as_os_str().is_empty() || path == Path::new("/") {
        return Ok(());
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(StorageError::InvalidState {
                    code: "symlink_not_allowed",
                });
            }
            if !meta.file_type().is_dir() {
                return Err(StorageError::InvalidState {
                    code: "expected_directory",
                });
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(StorageError::io(path, e)),
    }
}

/// Walks path components incrementally, verifying BOTH every existing raw prefix AND every
/// component of the lexically-collapsed path so `<nonexistent>/../<symlink_dir>` can never
/// bypass symlink detection before `create_dir_all`. Returns the lexically-collapsed directory.
pub(crate) fn ensure_no_symlink_ancestors_collapsed(dir: &Path) -> Result<PathBuf, StorageError> {
    let clean = strip_trailing_separators(dir);
    let mut stack: Vec<Component<'_>> = Vec::new();
    let mut collapsed = PathBuf::new();
    let mut raw_cur = PathBuf::new();

    for comp in clean.components() {
        raw_cur.push(comp.as_os_str());
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                stack.push(comp);
                collapsed.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::Normal(_) => {
                check_dir_component_not_symlink(&raw_cur)?;
                stack.push(comp);
                collapsed.push(comp.as_os_str());
                check_dir_component_not_symlink(&collapsed)?;
            }
            Component::ParentDir => {
                if matches!(stack.last(), Some(Component::Normal(_))) {
                    stack.pop();
                    collapsed.pop();
                } else if !matches!(
                    stack.last(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    stack.push(comp);
                    collapsed.push(comp.as_os_str());
                }
                check_dir_component_not_symlink(&collapsed)?;
            }
        }
    }
    if collapsed.as_os_str().is_empty() {
        Ok(PathBuf::from("."))
    } else {
        Ok(collapsed)
    }
}

/// Verifies that neither `clean_dest` nor its lexically-collapsed target is a symlink or
/// non-regular file (preventing `<nonexistent>/../<symlink_file>` bypasses), and returns the
/// lexically-collapsed destination path.
pub(crate) fn ensure_dest_not_symlink_or_non_file(
    clean_dest: &Path,
    collapsed_parent: &Path,
) -> Result<PathBuf, StorageError> {
    let check_leaf = |p: &Path| -> Result<(), StorageError> {
        match fs::symlink_metadata(p) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(StorageError::InvalidState {
                        code: "symlink_not_allowed",
                    });
                }
                if !meta.file_type().is_file() {
                    return Err(StorageError::InvalidState {
                        code: "expected_regular_file",
                    });
                }
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StorageError::io(p, e)),
        }
    };

    check_leaf(clean_dest)?;
    let Some(fname) = clean_dest.file_name() else {
        return Err(StorageError::InvalidState {
            code: "expected_regular_file",
        });
    };
    let collapsed_dest = if collapsed_parent.as_os_str().is_empty() {
        PathBuf::from(fname)
    } else {
        collapsed_parent.join(fname)
    };
    if collapsed_dest != clean_dest {
        check_leaf(&collapsed_dest)?;
    }
    Ok(collapsed_dest)
}

/// Refuses writing an export over a live Skra bundle's protected files (`data.sqlite`, sidecars,
/// `manifest.json`, or `blobs/`), resolving symlinks incrementally before `..` and comparing fixed
/// ASCII bundle paths case-insensitively.
pub(crate) fn ensure_not_live_bundle_file(
    dest: &Path,
    bundle_root: &Path,
) -> Result<(), StorageError> {
    let canon_root = resolve_canonical_path_checked(bundle_root)?;
    let canon_dest = resolve_canonical_path_checked(&strip_trailing_separators(dest))?;

    if canon_dest == canon_root {
        return Err(StorageError::InvalidState {
            code: "export_target_is_live_database",
        });
    }

    if let Ok(rel) = canon_dest.strip_prefix(&canon_root) {
        let mut comps = rel.components();
        if let Some(Component::Normal(first)) = comps.next() {
            let lower = first.to_string_lossy().to_ascii_lowercase();
            let is_leaf = comps.next().is_none();
            if lower == "blobs"
                || (is_leaf
                    && matches!(
                        lower.as_str(),
                        "data.sqlite"
                            | "data.sqlite-wal"
                            | "data.sqlite-shm"
                            | "data.sqlite-journal"
                            | "manifest.json"
                    ))
            {
                return Err(StorageError::InvalidState {
                    code: "export_target_is_live_database",
                });
            }
        }
    }
    Ok(())
}

/// Validates that `dest` is not a symlink or non-regular file and that no existing ancestor of
/// its parent directory is a symlink, returning the lexically-collapsed `(parent, dest)` pair.
pub(crate) fn verify_output_path_safe(
    dest: &Path,
    protected_bundle_root: Option<&Path>,
) -> Result<(PathBuf, PathBuf), StorageError> {
    let clean_dest = strip_trailing_separators(dest);
    if let Some(root) = protected_bundle_root {
        ensure_not_live_bundle_file(&clean_dest, root)?;
    }

    let parent = clean_dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let collapsed_parent = ensure_no_symlink_ancestors_collapsed(parent)?;
    let collapsed_dest = ensure_dest_not_symlink_or_non_file(&clean_dest, &collapsed_parent)?;
    Ok((collapsed_parent, collapsed_dest))
}

/// Creates a brand-new staged temp file exclusively (`create_new(true)` + `O_NOFOLLOW` on Unix)
/// for crash-atomic `write -> sync_all -> rename` flows.
///
/// # Errors
/// Returns [`StorageError::Io`] if the file already exists, is a symlink, or cannot be created.
pub fn create_new_staged_file(path: &Path) -> Result<File, StorageError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(o_nofollow_nonblock());
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "centralized exclusive temp-file creation helper with create_new(true) + O_NOFOLLOW"
    )]
    opts.open(path).map_err(|e| StorageError::io(path, e))
}

/// Writes `bytes` crash-atomically to `dest` via a sibling temp file + `sync_all` + `rename` +
/// parent directory `fsync`, refusing symlink ancestors and symlink/non-regular destinations.
///
/// # Errors
/// Returns [`StorageError::InvalidState`] if `dest` or any ancestor is a symlink or non-regular
/// target, or [`StorageError::Io`] on underlying filesystem failure.
pub fn write_atomic_file(dest: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    write_atomic_file_checked(dest, None, bytes)
}

/// Writes `bytes` crash-atomically to `dest` via a sibling temp file + `sync_all` + `rename` +
/// parent directory `fsync`, refusing symlinks, non-regular files, and (when provided) protected
/// files inside `protected_bundle_root`.
///
/// # Errors
/// Returns [`StorageError::InvalidState`] if `dest` violates symlink, file-type, or live-bundle
/// guards, or [`StorageError::Io`] on underlying filesystem failure.
pub fn write_atomic_file_checked(
    dest: &Path,
    protected_bundle_root: Option<&Path>,
    bytes: &[u8],
) -> Result<(), StorageError> {
    let clean_dest = strip_trailing_separators(dest);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, protected_bundle_root)?;
    fs::create_dir_all(&parent).map_err(|e| StorageError::io(&parent, e))?;

    let staged = parent.join(format!(".skra-atomic-{}.tmp", Uuid::now_v7()));
    let write_res = (|| -> Result<(), StorageError> {
        let mut file = create_new_staged_file(&staged)?;
        file.write_all(bytes)
            .map_err(|e| StorageError::io(&staged, e))?;
        file.sync_all().map_err(|e| StorageError::io(&staged, e))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    if let Err(err) = verify_output_path_safe(&target_dest, protected_bundle_root) {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    if let Err(err) = fs::rename(&staged, &target_dest) {
        let _ = fs::remove_file(&staged);
        return Err(StorageError::io(&target_dest, err));
    }
    sync_dir(&parent);
    Ok(())
}

/// Best-effort directory fsync for crash-safe atomic renames.
#[expect(
    clippy::disallowed_methods,
    reason = "best-effort directory fsync after crash-atomic rename"
)]
pub fn sync_dir(dir: &Path) {
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn write_atomic_file_and_read_bounded_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let nested = dir.path().join("prefs").join("ui.json");

        write_atomic_file(&nested, br#"{"theme":"dark"}"#)?;
        assert_eq!(
            read_regular_file_bounded(&nested, 1024)?,
            br#"{"theme":"dark"}"#
        );

        // Overwrite existing file atomically.
        write_atomic_file(&nested, br#"{"theme":"light"}"#)?;
        assert_eq!(
            read_regular_file_bounded(&nested, 1024)?,
            br#"{"theme":"light"}"#
        );

        // Exact boundary succeeds; cap - 1 fails closed with file_too_large.
        let payload = br#"{"theme":"light"}"#;
        let exact = u64::try_from(payload.len())?;
        assert_eq!(read_regular_file_bounded(&nested, exact)?, payload);
        let too_small = read_regular_file_bounded(&nested, exact - 1);
        assert!(matches!(
            too_small,
            Err(StorageError::InvalidState {
                code: "file_too_large"
            })
        ));
        Ok(())
    }

    #[test]
    fn create_new_staged_file_rejects_existing_file() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let path = dir.path().join("staged.tmp");
        let mut f = create_new_staged_file(&path)?;
        f.write_all(b"first")?;
        drop(f);

        let err = create_new_staged_file(&path);
        assert!(matches!(err, Err(StorageError::Io { .. })));
        Ok(())
    }

    #[test]
    fn write_atomic_file_checked_blocks_live_bundle_targets()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let root = dir.path().join("bundle.skra");
        fs::create_dir_all(&root)?;

        for protected in [
            root.join("data.sqlite"),
            root.join("manifest.json"),
            root.join("blobs").join("ab").join("deadbeef"),
        ] {
            let err = write_atomic_file_checked(&protected, Some(&root), b"boom");
            assert!(
                matches!(
                    err,
                    Err(StorageError::InvalidState {
                        code: "export_target_is_live_database"
                    })
                ),
                "expected export_target_is_live_database for {protected:?}, got {err:?}"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn safe_io_rejects_symlinks_on_read_and_write() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new()?;
        let real_file = dir.path().join("real.txt");
        write_atomic_file(&real_file, b"secret")?;

        let file_link = dir.path().join("link.txt");
        symlink(&real_file, &file_link)?;

        assert!(matches!(
            open_regular_file_nofollow(&file_link),
            Err(StorageError::InvalidState {
                code: "symlink_not_allowed"
            })
        ));
        assert!(matches!(
            read_regular_file_bounded(&file_link, 1024),
            Err(StorageError::InvalidState {
                code: "symlink_not_allowed"
            })
        ));
        assert!(matches!(
            write_atomic_file(&file_link, b"overwrite"),
            Err(StorageError::InvalidState {
                code: "symlink_not_allowed"
            })
        ));

        let real_dir = dir.path().join("real_dir");
        fs::create_dir_all(&real_dir)?;
        let dir_link = dir.path().join("dir_link");
        symlink(&real_dir, &dir_link)?;

        assert!(matches!(
            write_atomic_file(&dir_link.join("nested.json"), b"data"),
            Err(StorageError::InvalidState {
                code: "symlink_not_allowed"
            })
        ));
        assert!(matches!(
            open_regular_file_nofollow(&real_dir),
            Err(StorageError::InvalidState {
                code: "expected_regular_file"
            })
        ));
        Ok(())
    }
}
