//! Symlink-, FIFO-, and live-bundle-safe filesystem helpers for `skra-ffi`.

#![forbid(unsafe_code)]

use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};

use crate::error::{FfiError, FfiErrorCode, FfiErrorParam, is_eloop, sanitize_path_param};

#[cfg(unix)]
const fn o_nofollow_nonblock() -> i32 {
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

/// Strips redundant trailing path separators (except root `/` or drive root) so
/// `symlink_metadata` and `rename` never follow a trailing-slash symlink.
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

fn not_found_error(path: &Path, err: &std::io::Error) -> FfiError {
    let params = sanitize_path_param(path)
        .map(|name| vec![FfiErrorParam::new("path", name)])
        .unwrap_or_default();
    FfiError::coded(
        FfiErrorCode::NotFound,
        params,
        format!("{}: {err}", path.display()),
    )
}

/// Pre-validates that `path` is an existing regular non-symlink file within `max_bytes` without
/// buffering its contents into memory.
pub(crate) fn verify_regular_file_size(path: &Path, max_bytes: u64) -> Result<(), FfiError> {
    let clean = strip_trailing_separators(path);
    match fs::symlink_metadata(&clean) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(FfiError::archive_security(
                    "symlink_not_allowed",
                    format!("symlink not allowed: {}", clean.display()),
                ));
            }
            if !meta.file_type().is_file() {
                return Err(FfiError::archive_security(
                    "expected_regular_file",
                    format!("expected regular file: {}", clean.display()),
                ));
            }
            if meta.len() > max_bytes {
                return Err(FfiError::invalid_input(
                    "file_path",
                    "file_too_large",
                    format!(
                        "file {} size {} exceeds maximum {} bytes",
                        clean.display(),
                        meta.len(),
                        max_bytes
                    ),
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(not_found_error(&clean, &e)),
        Err(e) => Err(FfiError::io(&clean, &e)),
    }
}

/// Reads a regular file without following symlinks or blocking on FIFOs, enforcing `max_bytes`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, FfiError> {
    let clean = strip_trailing_separators(path);
    verify_regular_file_size(&clean, max_bytes)?;

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(o_nofollow_nonblock());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "opens regular file with O_NOFOLLOW | O_NONBLOCK (or FILE_FLAG_OPEN_REPARSE_POINT), fstat check, and max_bytes cap"
    )]
    let file = opts.open(&clean).map_err(|e| {
        if is_eloop(&e) {
            FfiError::archive_security("symlink_not_allowed", format!("{}: {e}", clean.display()))
        } else if e.kind() == std::io::ErrorKind::NotFound {
            not_found_error(&clean, &e)
        } else {
            FfiError::io(&clean, &e)
        }
    })?;
    let meta = file.metadata().map_err(|e| FfiError::io(&clean, &e))?;
    if !meta.file_type().is_file() {
        return Err(FfiError::archive_security(
            "expected_regular_file",
            format!("expected regular file: {}", clean.display()),
        ));
    }
    if meta.len() > max_bytes {
        return Err(FfiError::invalid_input(
            "file_path",
            "file_too_large",
            format!(
                "file {} size {} exceeds maximum {} bytes",
                clean.display(),
                meta.len(),
                max_bytes
            ),
        ));
    }

    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| FfiError::io(&clean, &e))?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(FfiError::invalid_input(
            "file_path",
            "file_too_large",
            format!(
                "file {} exceeded maximum {} bytes while reading",
                clean.display(),
                max_bytes
            ),
        ));
    }
    Ok(buf)
}

/// Resolves `path` to a canonical absolute path by canonicalizing existing segments incrementally
/// before collapsing `..` and joining any remaining non-existent tail components.
pub(crate) fn resolve_canonical_path(path: &Path) -> Result<PathBuf, FfiError> {
    if path.as_os_str().is_empty() {
        return Err(FfiError::invalid_input(
            "path",
            "empty_path",
            "path cannot be empty",
        ));
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| FfiError::io(path, &e))?
            .join(path)
    };

    let mut resolved = PathBuf::new();
    let mut diverged = false;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => resolved.push(p.as_os_str()),
            Component::RootDir => resolved.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(seg) => {
                resolved.push(seg);
                if !diverged {
                    match fs::canonicalize(&resolved) {
                        Ok(canon) => resolved = canon,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            diverged = true;
                        }
                        Err(e) => return Err(FfiError::io(path, &e)),
                    }
                }
            }
            Component::ParentDir => {
                if diverged {
                    resolved.pop();
                    match fs::canonicalize(&resolved) {
                        Ok(canon) => {
                            resolved = canon;
                            diverged = false;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(FfiError::io(path, &e)),
                    }
                } else {
                    resolved.push("..");
                    resolved = fs::canonicalize(&resolved).map_err(|e| FfiError::io(path, &e))?;
                }
            }
        }
    }
    Ok(resolved)
}

fn check_ancestor_segment(path: &Path) -> Result<(), FfiError> {
    if path.as_os_str().is_empty() || path.parent().is_none() {
        return Ok(());
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(FfiError::archive_security(
                    "symlink_not_allowed",
                    format!("ancestor directory is a symlink: {}", path.display()),
                ));
            }
            if !meta.file_type().is_dir() {
                return Err(FfiError::invalid_input(
                    "dest_path",
                    "expected_directory",
                    format!("ancestor path is not a directory: {}", path.display()),
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(FfiError::io(path, &e)),
    }
}

/// Walks components of `dir` incrementally from root/cwd, checking `symlink_metadata` at each
/// existing segment before collapsing `..`, and verifying every existing component of the
/// collapsed parent path as well. Fails closed if any ancestor is a symlink, a non-directory, or
/// cannot be inspected (`symlink_metadata` error other than `NotFound`).
fn ensure_no_symlink_ancestors(dir: &Path) -> Result<PathBuf, FfiError> {
    let clean = strip_trailing_separators(dir);
    let abs = if clean.is_absolute() {
        clean
    } else {
        std::env::current_dir()
            .map_err(|e| FfiError::io(&clean, &e))?
            .join(&clean)
    };

    let mut cur = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(seg) => {
                cur.push(seg);
                check_ancestor_segment(&cur)?;
            }
            Component::ParentDir => {
                // Intermediate segments leading up to `..` were already verified on push.
                if cur.parent().is_some() {
                    cur.pop();
                }
                check_ancestor_segment(&cur)?;
            }
        }
    }

    for ancestor in cur.ancestors() {
        if ancestor.parent().is_none() {
            break;
        }
        check_ancestor_segment(ancestor)?;
    }

    Ok(cur)
}

fn ensure_not_live_bundle_file(dest: &Path, bundle_root: &Path) -> Result<(), FfiError> {
    let canon_root = resolve_canonical_path(bundle_root)?;
    let canon_dest = resolve_canonical_path(&strip_trailing_separators(dest))?;
    if canon_dest == canon_root {
        return Err(FfiError::archive_security(
            "export_target_is_live_database",
            format!("refusing to overwrite live bundle root {}", dest.display()),
        ));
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
                return Err(FfiError::archive_security(
                    "export_target_is_live_database",
                    format!("refusing to overwrite live bundle file {}", dest.display()),
                ));
            }
        }
    }
    Ok(())
}

fn check_dest_leaf(dest: &Path) -> Result<(), FfiError> {
    match fs::symlink_metadata(dest) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(FfiError::archive_security(
                    "symlink_not_allowed",
                    format!("refusing to write through symlink {}", dest.display()),
                ));
            }
            if !meta.file_type().is_file() {
                return Err(FfiError::archive_security(
                    "expected_regular_file",
                    format!("refusing to overwrite non-regular file {}", dest.display()),
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(FfiError::io(dest, &e)),
    }
}

fn verify_output_path_safe(
    clean_dest: &Path,
    protected_bundle_root: Option<&Path>,
) -> Result<(PathBuf, PathBuf), FfiError> {
    if let Some(root) = protected_bundle_root {
        ensure_not_live_bundle_file(clean_dest, root)?;
    }
    let Some(file_name) = clean_dest.file_name() else {
        return Err(FfiError::archive_security(
            "expected_regular_file",
            format!(
                "refusing to write to path without file name: {}",
                clean_dest.display()
            ),
        ));
    };
    check_dest_leaf(clean_dest)?;

    let parent = clean_dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let collapsed_parent = ensure_no_symlink_ancestors(parent)?;
    let collapsed_dest = collapsed_parent.join(file_name);
    if collapsed_dest != clean_dest {
        check_dest_leaf(&collapsed_dest)?;
    }
    Ok((collapsed_parent, collapsed_dest))
}

/// Atomically writes `bytes` to `dest`, refusing symlinks, ancestor symlinks, non-regular files,
/// and live bundle files (re-checking immediately before `fs::rename`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn write_file_atomic_checked(
    dest: &Path,
    protected_bundle_root: Option<&Path>,
    bytes: &[u8],
) -> Result<(), FfiError> {
    let clean_dest = strip_trailing_separators(dest);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, protected_bundle_root)?;
    fs::create_dir_all(&parent).map_err(|e| FfiError::io(&parent, &e))?;

    let staged = parent.join(format!(
        ".skra-ffi-export-{}.tmp",
        skra_model::RecordId::new_v7()
    ));
    let write_res = (|| -> Result<(), FfiError> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.custom_flags(o_nofollow_nonblock());
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "stages FFI export temp file exclusively with create_new(true) + O_NOFOLLOW before atomic rename"
        )]
        let mut f = opts.open(&staged).map_err(|e| FfiError::io(&staged, &e))?;
        f.write_all(bytes).map_err(|e| FfiError::io(&staged, &e))?;
        f.sync_all().map_err(|e| FfiError::io(&staged, &e))?;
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
        return Err(FfiError::io(&target_dest, &err));
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "best-effort parent directory fsync after atomic FFI export rename"
    )]
    if let Ok(dir) = fs::File::open(&parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn case_insensitive_live_bundle_targets_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempDir::new()?;
        let root = tmp.path().join("bundle");
        fs::create_dir_all(root.join("blobs"))?;

        for rel in [
            "DATA.SQLITE",
            "Data.Sqlite-WAL",
            "MANIFEST.JSON",
            "BLOBS/ab/deadbeef",
        ] {
            let err = write_file_atomic_checked(&root.join(rel), Some(&root), b"nope")
                .err()
                .ok_or("expected ArchiveSecurityError")?;
            assert_eq!(err.code(), FfiErrorCode::ArchiveSecurityError);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn ancestor_symlink_rejected_before_create_dir_all() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempDir::new()?;
        let real_dir = tmp.path().join("real");
        fs::create_dir_all(&real_dir)?;
        let link_dir = tmp.path().join("link");
        std::os::unix::fs::symlink(&real_dir, &link_dir)?;

        // Nested non-existent child beneath a symlinked ancestor must fail before creating dirs.
        let dest = link_dir.join("nested").join("deep").join("out.bin");
        let err = write_file_atomic_checked(&dest, None, b"hello")
            .err()
            .ok_or("expected ArchiveSecurityError")?;
        assert_eq!(err.code(), FfiErrorCode::ArchiveSecurityError);
        assert!(!real_dir.join("nested").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn parent_dir_traversal_through_nonexistent_to_symlink_rejected()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempDir::new()?;
        let real_dir = tmp.path().join("real");
        fs::create_dir_all(&real_dir)?;
        let sym_dir = tmp.path().join("sym_dir");
        std::os::unix::fs::symlink(&real_dir, &sym_dir)?;

        // `<tmp>/nonexistent/../sym_dir/out.bin` must reject `sym_dir` before `create_dir_all`
        // without creating `nonexistent` or writing into the symlink target.
        let dest = tmp
            .path()
            .join("nonexistent")
            .join("..")
            .join("sym_dir")
            .join("out.bin");
        let err = write_file_atomic_checked(&dest, None, b"sneaky")
            .err()
            .ok_or("expected ArchiveSecurityError")?;
        assert_eq!(err.code(), FfiErrorCode::ArchiveSecurityError);
        assert!(
            !tmp.path().join("nonexistent").exists(),
            "nonexistent intermediate dir must not be created"
        );
        assert!(
            !real_dir.join("out.bin").exists(),
            "must not write through symlink target"
        );

        // Also reject `<tmp>/nonexistent/../sym_file` before `create_dir_all`.
        let target_file = tmp.path().join("target.bin");
        fs::write(&target_file, b"original")?;
        let sym_file = tmp.path().join("sym_file");
        std::os::unix::fs::symlink(&target_file, &sym_file)?;
        let file_dest = tmp.path().join("nonexistent").join("..").join("sym_file");
        let file_err = write_file_atomic_checked(&file_dest, None, b"overwritten")
            .err()
            .ok_or("expected ArchiveSecurityError")?;
        assert_eq!(file_err.code(), FfiErrorCode::ArchiveSecurityError);
        assert!(!tmp.path().join("nonexistent").exists());
        assert_eq!(fs::read(&target_file)?, b"original");

        // Also reject `<tmp>/sym_dir/../real/out.bin` (symlink before `..`).
        let pre_dotdot = sym_dir.join("..").join("real").join("out.bin");
        let pre_err = write_file_atomic_checked(&pre_dotdot, None, b"sneaky")
            .err()
            .ok_or("expected ArchiveSecurityError")?;
        assert_eq!(pre_err.code(), FfiErrorCode::ArchiveSecurityError);
        assert!(!real_dir.join("out.bin").exists());

        Ok(())
    }

    #[test]
    fn read_regular_file_bounded_sanitizes_not_found_path() -> Result<(), Box<dyn std::error::Error>>
    {
        let tmp = TempDir::new()?;
        let missing = tmp.path().join("missing_receipt.pdf");
        let err = read_regular_file_bounded(&missing, 1024)
            .err()
            .ok_or("expected NotFound")?;
        assert_eq!(err.code(), FfiErrorCode::NotFound);
        assert_eq!(err.param("path"), Some("missing_receipt.pdf"));
        assert!(err.debug_detail().contains("missing_receipt.pdf"));
        Ok(())
    }
}
