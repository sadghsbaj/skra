//! Minimal 4-method `SyncBackend` transport trait, strict canonical path validation,
//! Syncthing-/rsync-safe `LocalFolderBackend` (atomic `O_EXCL` + `O_NOFOLLOW` + bounded reads),
//! and fault-injectable `MemoryBackend` for deterministic Chaos testing.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;

use skra_model::{BlobHash, NodeId};
use uuid::Uuid;

use crate::error::SyncError;

/// Maximum valid directory depth inside a sync backend (`ops/<node>/<seq>.enc` = depth 3).
const MAX_SYNC_WALK_DEPTH: usize = 3;

/// Default maximum bytes readable via [`SyncBackend::get`] when no explicit bound is passed.
const DEFAULT_MAX_GET_BYTES: usize = 128 * 1024 * 1024;

/// Transport-independent 4-method storage adapter for asynchronous BYO-Storage sync (ADR-0003 §5).
///
/// Implemented by `LocalFolderBackend`, `MemoryBackend`, and future WebDAV / S3 / Cloud adapters.
/// Because Skra only writes immutable content-addressed or per-device monotonic files, two devices
/// never write the same path.
pub trait SyncBackend {
    /// Lists all canonical relative object paths under `prefix` (e.g. `"ops/"`, `"blobs/"`,
    /// `"checkpoints/"`), sorted deterministically ascending.
    ///
    /// # Errors
    /// Returns [`SyncError::Backend`] or [`SyncError::PathInvalid`] on I/O or invalid prefix.
    fn list(&self, prefix: &str) -> Result<Vec<String>, SyncError>;

    /// Reads the raw encrypted bytes stored at `path` (`Ok(None)` if absent).
    ///
    /// # Errors
    /// Returns [`SyncError::Backend`] or [`SyncError::PathInvalid`].
    fn get(&self, path: &str) -> Result<Option<Vec<u8>>, SyncError>;

    /// Reads raw encrypted bytes stored at `path`, rejecting objects larger than `max_bytes`
    /// BEFORE allocating unbounded memory (mitigates OOM & FIFO-hang `DoS`).
    ///
    /// # Errors
    /// Returns [`SyncError::ObjectTooLarge`], [`SyncError::Backend`], or [`SyncError::PathInvalid`].
    fn get_bounded(&self, path: &str, max_bytes: usize) -> Result<Option<Vec<u8>>, SyncError> {
        let Some(bytes) = self.get(path)? else {
            return Ok(None);
        };
        if bytes.len() > max_bytes {
            return Err(SyncError::ObjectTooLarge { max_bytes });
        }
        Ok(Some(bytes))
    }

    /// Atomically publishes immutable encrypted `data` at `path` (temp write + sync + rename on
    /// POSIX/Windows, or atomic PUT on object stores).
    ///
    /// # Errors
    /// Returns [`SyncError::Backend`] or [`SyncError::PathInvalid`].
    fn put_atomic(&self, path: &str, data: &[u8]) -> Result<(), SyncError>;

    /// Deletes an obsolete object at `path` (e.g. superseded checkpoints or GC'd blobs).
    ///
    /// # Errors
    /// Returns [`SyncError::Backend`] or [`SyncError::PathInvalid`].
    fn delete(&self, path: &str) -> Result<(), SyncError>;
}

/// Formats the canonical immutable OpLog batch path: `ops/<node_id>/<seq_20digit>.enc`.
///
/// # Errors
/// Returns [`SyncError::PathInvalid`] if `node_id` contains unsafe or non-canonical characters.
pub fn op_batch_path(node_id: &NodeId, batch_seq: u64) -> Result<String, SyncError> {
    validate_dir_segment(node_id.as_str(), "node_id")?;
    Ok(format!("ops/{}/{batch_seq:020}.enc", node_id.as_str()))
}

/// Parses `(node_id, batch_seq)` from a canonical `ops/<node_id>/<seq>.enc` path.
#[must_use]
pub fn parse_op_batch_path(path: &str) -> Option<(NodeId, u64)> {
    let mut parts = path.split('/');
    if parts.next()? != "ops" {
        return None;
    }
    let node_s = parts.next()?;
    let file = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    validate_dir_segment(node_s, path).ok()?;
    let seq_s = file.strip_suffix(".enc")?;
    let seq: u64 = seq_s.parse().ok()?;
    let node_id = NodeId::new(node_s)?;
    Some((node_id, seq))
}

/// Formats the canonical immutable encrypted blob path: `blobs/<2hex>/<64hex>.enc`.
#[must_use]
pub fn sync_blob_path(hash: BlobHash) -> String {
    format!("blobs/{}/{}.enc", hash.shard_prefix(), hash.to_hex())
}

/// Parses a [`BlobHash`] from canonical lowercase `blobs/<2hex>/<64hex>.enc`.
#[must_use]
pub fn parse_sync_blob_path(path: &str) -> Option<BlobHash> {
    let mut parts = path.split('/');
    if parts.next()? != "blobs" {
        return None;
    }
    let shard = parts.next()?;
    let file = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let hex = file.strip_suffix(".enc")?;
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let hash: BlobHash = hex.parse().ok()?;
    if hash.shard_prefix() != shard {
        return None;
    }
    Some(hash)
}

/// Formats the canonical immutable checkpoint path: `checkpoints/<checkpoint_id>.enc`.
///
/// # Errors
/// Returns [`SyncError::PathInvalid`] if `checkpoint_id` contains unsafe characters.
pub fn checkpoint_path(checkpoint_id: &str) -> Result<String, SyncError> {
    validate_dir_segment(checkpoint_id, "checkpoint_id")?;
    Ok(format!("checkpoints/{checkpoint_id}.enc"))
}

/// Validates a canonical relative sync object path (strictly rejecting traversal, leading `/`,
/// backslashes, empty segments, uppercase case-collision risk, dot-prefixes, and non-`.enc` leaves).
///
/// # Errors
/// Returns [`SyncError::PathInvalid`] if any segment violates path safety rules.
pub fn validate_sync_path(path: &str) -> Result<Vec<&str>, SyncError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains('\0')
    {
        return Err(SyncError::PathInvalid {
            path: path.to_owned(),
            detail: "path must be a clean relative forward-slash path".to_owned(),
        });
    }
    let segments: Vec<&str> = path.split('/').collect();
    match segments.as_slice() {
        ["checkpoints", file] => {
            validate_enc_leaf(file, path)?;
        }
        ["ops", node, file] => {
            validate_dir_segment(node, path)?;
            validate_enc_leaf(file, path)?;
        }
        ["blobs", shard, file] => {
            if shard.len() != 2
                || !shard
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(SyncError::PathInvalid {
                    path: path.to_owned(),
                    detail: format!("invalid blob shard `{shard}`"),
                });
            }
            validate_enc_leaf(file, path)?;
        }
        _ => {
            return Err(SyncError::PathInvalid {
                path: path.to_owned(),
                detail: "sync path must match ops/<node>/<file>.enc, blobs/<2hex>/<file>.enc, or checkpoints/<file>.enc".to_owned(),
            });
        }
    }
    Ok(segments)
}

fn validate_sync_prefix(prefix: &str) -> Result<Vec<&str>, SyncError> {
    let trimmed = prefix.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('/') || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err(SyncError::PathInvalid {
            path: prefix.to_owned(),
            detail: "invalid prefix".to_owned(),
        });
    }
    let segs: Vec<&str> = trimmed.split('/').collect();
    if segs.len() > MAX_SYNC_WALK_DEPTH {
        return Err(SyncError::PathInvalid {
            path: prefix.to_owned(),
            detail: "prefix exceeds max depth".to_owned(),
        });
    }
    if !matches!(segs[0], "ops" | "blobs" | "checkpoints") {
        return Err(SyncError::PathInvalid {
            path: prefix.to_owned(),
            detail: "prefix root must be ops, blobs, or checkpoints".to_owned(),
        });
    }
    for (idx, seg) in segs.iter().enumerate().skip(1) {
        if idx + 1 == segs.len() && seg.strip_suffix(".enc").is_some() {
            validate_enc_leaf(seg, prefix)?;
        } else {
            validate_dir_segment(seg, prefix)?;
        }
    }
    Ok(segs)
}

/// Validates a directory/identifier segment: strictly lowercase ASCII `[a-z0-9_-]`,
/// preventing dot-prefixes (`.skra-sync-*`), `.tmp` suffixes, macOS/Windows case collisions,
/// and Windows reserved DOS device names (`con`, `prn`, `aux`, `nul`, `com1`..`com9`, `lpt1`..`lpt9`).
fn validate_dir_segment(seg: &str, context: &str) -> Result<(), SyncError> {
    if seg.is_empty()
        || seg.len() > 128
        || !seg
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
    {
        return Err(SyncError::PathInvalid {
            path: context.to_owned(),
            detail: format!(
                "unsafe or non-canonical segment `{seg}` (must be lowercase [a-z0-9_-])"
            ),
        });
    }
    if is_windows_reserved_device_name(seg) {
        return Err(SyncError::PathInvalid {
            path: context.to_owned(),
            detail: format!("reserved Windows device name `{seg}` is forbidden"),
        });
    }
    Ok(())
}

fn is_windows_reserved_device_name(seg: &str) -> bool {
    matches!(
        seg,
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

/// Validates a canonical `.enc` leaf filename (`<lowercase-alnum-dash-underscore>.enc`).
fn validate_enc_leaf(file: &str, context: &str) -> Result<(), SyncError> {
    let Some(stem) = file.strip_suffix(".enc") else {
        return Err(SyncError::PathInvalid {
            path: context.to_owned(),
            detail: format!("sync object leaf `{file}` must end with `.enc`"),
        });
    };
    validate_dir_segment(stem, context)
}

/// Checks whether canonical path `key` matches whole-segment prefix `segs` (so `"ops/node1"`
/// matches `"ops/node1/0001.enc"` but NEVER `"ops/node10/0001.enc"`!).
fn path_matches_prefix_segments(key: &str, segs: &[&str]) -> bool {
    if segs.is_empty() {
        return true;
    }
    let key_segs: Vec<&str> = key.split('/').collect();
    if key_segs.len() < segs.len() {
        return false;
    }
    key_segs[..segs.len()] == *segs
}

/// Syncthing-/rsync-/NAS-safe local directory [`SyncBackend`].
///
/// Writes only immutable encrypted `.enc` files via `O_EXCL` temp-file + `sync_all` + atomic
/// `rename`, rejects symlinks/FIFOs, bounds `list()` recursion to depth 3, and enforces bounded
/// reads on `get_bounded()`.
#[derive(Clone, Debug)]
pub struct LocalFolderBackend {
    root: PathBuf,
}

impl LocalFolderBackend {
    /// Creates or opens a [`LocalFolderBackend`] rooted at `root`.
    ///
    /// # Errors
    /// Returns [`SyncError::PathInvalid`] if `root` is a symlink, or [`SyncError::Backend`] on I/O failure.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, SyncError> {
        let root_ref = root.as_ref();
        if let Ok(meta) = fs::symlink_metadata(root_ref)
            && meta.file_type().is_symlink()
        {
            return Err(SyncError::PathInvalid {
                path: root_ref.display().to_string(),
                detail: "sync backend root directory cannot be a symlink".to_owned(),
            });
        }
        fs::create_dir_all(root_ref)
            .map_err(|e| SyncError::Backend(format!("failed creating sync dir: {e}")))?;
        let meta = fs::symlink_metadata(root_ref)
            .map_err(|e| SyncError::Backend(format!("stat failed on sync dir: {e}")))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(SyncError::PathInvalid {
                path: root_ref.display().to_string(),
                detail: "sync backend root must be a real directory".to_owned(),
            });
        }
        let canon = fs::canonicalize(root_ref)
            .map_err(|e| SyncError::Backend(format!("canonicalize failed on sync dir: {e}")))?;
        Ok(Self { root: canon })
    }

    fn resolve_checked(&self, path: &str) -> Result<PathBuf, SyncError> {
        let segments = validate_sync_path(path)?;
        let mut cur = self.root.clone();
        for seg in segments {
            cur.push(seg);
            match fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(SyncError::PathInvalid {
                        path: path.to_owned(),
                        detail: "symlinks are forbidden inside sync backend directory".to_owned(),
                    });
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(SyncError::Backend(format!("stat failed on {path}: {e}")));
                }
            }
        }
        Ok(cur)
    }

    fn walk_files(
        dir: &Path,
        rel_prefix: &str,
        depth: usize,
        out: &mut Vec<String>,
    ) -> Result<(), SyncError> {
        if depth > MAX_SYNC_WALK_DEPTH {
            return Ok(());
        }
        let dir_meta = match fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(SyncError::Backend(format!(
                    "stat failed on {}: {e}",
                    dir.display()
                )));
            }
        };
        if dir_meta.file_type().is_symlink() {
            return Ok(());
        }
        if dir_meta.is_file() {
            if !rel_prefix.is_empty() && validate_sync_path(rel_prefix).is_ok() {
                out.push(rel_prefix.to_owned());
            }
            return Ok(());
        }
        if !dir_meta.is_dir() {
            return Ok(());
        }

        let entries = fs::read_dir(dir).map_err(|e| {
            SyncError::Backend(format!("read_dir failed on {}: {e}", dir.display()))
        })?;
        for entry_res in entries {
            let entry =
                entry_res.map_err(|e| SyncError::Backend(format!("dir entry failed: {e}")))?;
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(SyncError::Backend(format!(
                        "stat failed on {}: {e}",
                        path.display()
                    )));
                }
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_s) = name.to_str() else {
                continue;
            };
            if name_s.starts_with(".skra-sync-")
                || Path::new(name_s)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
            {
                continue;
            }
            let rel = if rel_prefix.is_empty() {
                name_s.to_owned()
            } else {
                format!("{rel_prefix}/{name_s}")
            };
            if meta.is_dir() {
                if depth < MAX_SYNC_WALK_DEPTH {
                    Self::walk_files(&path, &rel, depth + 1, out)?;
                }
            } else if meta.is_file() && validate_sync_path(&rel).is_ok() {
                out.push(rel);
            }
        }
        Ok(())
    }
}

impl SyncBackend for LocalFolderBackend {
    fn list(&self, prefix: &str) -> Result<Vec<String>, SyncError> {
        let segs = validate_sync_prefix(prefix)?;
        let mut target = self.root.clone();
        for seg in &segs {
            target.push(seg);
            match fs::symlink_metadata(&target) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(SyncError::PathInvalid {
                        path: prefix.to_owned(),
                        detail: "symlinks are forbidden inside sync backend directory".to_owned(),
                    });
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(SyncError::Backend(format!("stat failed on {prefix}: {e}")));
                }
            }
        }
        let rel_base = segs.join("/");
        let mut out = Vec::new();
        Self::walk_files(&target, &rel_base, segs.len(), &mut out)?;
        out.sort();
        Ok(out)
    }

    fn get(&self, path: &str) -> Result<Option<Vec<u8>>, SyncError> {
        self.get_bounded(path, DEFAULT_MAX_GET_BYTES)
    }

    fn get_bounded(&self, path: &str, max_bytes: usize) -> Result<Option<Vec<u8>>, SyncError> {
        let full = self.resolve_checked(path)?;
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        opts.custom_flags(libc_o_nofollow() | libc_o_nonblock());

        #[expect(
            clippy::disallowed_methods,
            reason = "reads sync object with O_NOFOLLOW | O_NONBLOCK, fstat regular-file check, and explicit max_bytes cap"
        )]
        let file = match opts.open(&full) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(SyncError::Backend(format!("failed opening {path}: {e}")));
            }
        };
        let meta = file
            .metadata()
            .map_err(|e| SyncError::Backend(format!("fstat failed on {path}: {e}")))?;
        if !meta.file_type().is_file() {
            return Err(SyncError::PathInvalid {
                path: path.to_owned(),
                detail: "sync object is not a regular file".to_owned(),
            });
        }
        let len_u64 = meta.len();
        let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        if len_u64 > max_u64 {
            return Err(SyncError::ObjectTooLarge { max_bytes });
        }
        let mut buf = Vec::with_capacity(usize::try_from(len_u64).unwrap_or(0));
        let mut limited = file.take(max_u64.saturating_add(1));
        limited
            .read_to_end(&mut buf)
            .map_err(|e| SyncError::Backend(format!("failed reading {path}: {e}")))?;
        if buf.len() > max_bytes {
            return Err(SyncError::ObjectTooLarge { max_bytes });
        }
        Ok(Some(buf))
    }

    fn put_atomic(&self, path: &str, data: &[u8]) -> Result<(), SyncError> {
        let full = self.resolve_checked(path)?;
        let parent = full
            .parent()
            .ok_or_else(|| SyncError::Backend("missing parent dir".to_owned()))?;
        fs::create_dir_all(parent)
            .map_err(|e| SyncError::Backend(format!("failed creating dir for {path}: {e}")))?;

        // Re-verify parent & target aren't symlinks before exclusive staging.
        let _ = self.resolve_checked(path)?;

        let tmp_path = parent.join(format!(".skra-sync-{}.tmp", Uuid::now_v7()));
        let write_res = (|| -> Result<(), SyncError> {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                opts.mode(0o600);
                opts.custom_flags(libc_o_nofollow());
            }
            #[expect(
                clippy::disallowed_methods,
                reason = "creates staged sync temp file with create_new(true), mode 0600, and O_NOFOLLOW before atomic publish"
            )]
            let mut f = opts
                .open(&tmp_path)
                .map_err(|e| SyncError::Backend(format!("create_new tmp failed: {e}")))?;
            f.write_all(data)
                .map_err(|e| SyncError::Backend(format!("write tmp failed: {e}")))?;
            f.sync_all()
                .map_err(|e| SyncError::Backend(format!("fsync tmp failed: {e}")))?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Ok(meta) = fs::symlink_metadata(&full)
            && meta.file_type().is_symlink()
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(SyncError::PathInvalid {
                path: path.to_owned(),
                detail: "destination path became a symlink".to_owned(),
            });
        }
        if path.starts_with("ops/") {
            publish_immutable_no_overwrite(&tmp_path, &full, path, data)?;
        } else if let Err(e) = fs::rename(&tmp_path, &full) {
            let _ = fs::remove_file(&tmp_path);
            return Err(SyncError::Backend(format!("atomic rename failed: {e}")));
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "best-effort parent directory fsync after atomic sync file publish"
        )]
        if let Ok(dir_f) = File::open(parent) {
            let _ = dir_f.sync_all();
        }
        Ok(())
    }

    fn delete(&self, path: &str) -> Result<(), SyncError> {
        let full = self.resolve_checked(path)?;
        let meta = match fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(SyncError::Backend(format!("stat failed on {path}: {e}")));
            }
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(SyncError::PathInvalid {
                path: path.to_owned(),
                detail: "refusing to delete non-regular file".to_owned(),
            });
        }
        match fs::remove_file(&full) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(SyncError::Backend(format!("failed deleting {path}: {e}"))),
        }
    }
}

fn publish_immutable_via_create_new(
    full: &Path,
    rel_path: &str,
    data: &[u8],
) -> Result<(), SyncError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
        opts.custom_flags(libc_o_nofollow());
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "publishes immutable ops batch exclusively with create_new(true), mode 0600, and O_NOFOLLOW"
    )]
    let mut f = opts.open(full).map_err(|open_err| {
        SyncError::Backend(format!(
            "refusing to overwrite existing immutable sync batch {rel_path}: {open_err}"
        ))
    })?;
    // Only unlink `full` if THIS caller created it and a subsequent write/fsync failed.
    let write_res = (|| -> Result<(), SyncError> {
        f.write_all(data)
            .map_err(|io_err| SyncError::Backend(format!("write {rel_path} failed: {io_err}")))?;
        f.sync_all()
            .map_err(|io_err| SyncError::Backend(format!("fsync {rel_path} failed: {io_err}")))?;
        Ok(())
    })();
    if write_res.is_err() {
        drop(f);
        let _ = fs::remove_file(full);
    }
    write_res
}

/// Publishes `tmp_path` to immutable `full` without overwriting any pre-existing file.
///
/// Prefers `fs::hard_link` + unlink of `tmp_path` (atomic non-overwriting publish on POSIX/NTFS),
/// falling back to `OpenOptions::create_new(true)` only on filesystems where hard links are
/// unsupported (e.g. FAT32/exFAT).
fn publish_immutable_no_overwrite(
    tmp_path: &Path,
    full: &Path,
    rel_path: &str,
    data: &[u8],
) -> Result<(), SyncError> {
    match fs::hard_link(tmp_path, full) {
        Ok(()) => {
            let _ = fs::remove_file(tmp_path);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(tmp_path);
            Err(SyncError::Backend(format!(
                "refusing to overwrite existing immutable sync batch {rel_path}: {e}"
            )))
        }
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            // Fallback for filesystems without hard-link support: publish via create_new without
            // ever unlinking an existing file created by another process.
            let res = publish_immutable_via_create_new(full, rel_path, data);
            let _ = fs::remove_file(tmp_path);
            res
        }
        Err(e) => {
            let _ = fs::remove_file(tmp_path);
            Err(SyncError::Backend(format!(
                "atomic non-overwriting publish failed for {rel_path}: {e}"
            )))
        }
    }
}

/// Platform `O_NOFOLLOW` constant without adding a `libc` dependency (`#![forbid(unsafe_code)]`).
#[cfg(unix)]
pub(crate) const fn libc_o_nofollow() -> i32 {
    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        0x0100
    }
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
        0o400_000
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
        0o100_000
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "sparc",
            target_arch = "sparc64"
        )
    ))]
    {
        0x20000
    }
    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd",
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
        )
    )))]
    {
        compile_error!("unsupported unix target for O_NOFOLLOW");
    }
}

/// Platform `O_NONBLOCK` constant without adding a `libc` dependency (`#![forbid(unsafe_code)]`).
#[cfg(unix)]
pub(crate) const fn libc_o_nonblock() -> i32 {
    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        0x0004
    }
    #[cfg(all(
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
            target_arch = "m68k"
        )
    ))]
    {
        0o4_000
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "mips", target_arch = "mips64")
    ))]
    {
        0x0080
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "sparc", target_arch = "sparc64")
    ))]
    {
        0x4000
    }
    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd",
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
        )
    )))]
    {
        compile_error!("unsupported unix target for O_NONBLOCK");
    }
}

/// Thread-safe in-memory [`SyncBackend`] with fault-injection helpers for Chaos & Property tests.
#[derive(Debug, Default)]
pub struct MemoryBackend {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryBackend {
    /// Creates an empty [`MemoryBackend`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fault-injection helper: flips a byte inside the stored object at `path`.
    pub fn corrupt_byte(&self, path: &str, offset: usize) {
        if let Ok(mut map) = self.objects.lock()
            && let Some(bytes) = map.get_mut(path)
            && let Some(slot) = bytes.get_mut(offset)
        {
            *slot ^= 0xFF;
        }
    }

    /// Fault-injection helper: truncates the stored object at `path` to `new_len` bytes.
    pub fn truncate_object(&self, path: &str, new_len: usize) {
        if let Ok(mut map) = self.objects.lock()
            && let Some(bytes) = map.get_mut(path)
        {
            bytes.truncate(new_len);
        }
    }

    /// Fault-injection helper: copies raw ciphertext bytes from `src` to `dst` (path-swap test).
    pub fn copy_raw(&self, src: &str, dst: &str) {
        if let Ok(mut map) = self.objects.lock()
            && let Some(bytes) = map.get(src).cloned()
        {
            map.insert(dst.to_owned(), bytes);
        }
    }
}

impl SyncBackend for MemoryBackend {
    fn list(&self, prefix: &str) -> Result<Vec<String>, SyncError> {
        let segs = validate_sync_prefix(prefix)?;
        let map = self
            .objects
            .lock()
            .map_err(|_| SyncError::Backend("memory backend lock poisoned".to_owned()))?;
        let out = map
            .keys()
            .filter(|k| path_matches_prefix_segments(k, &segs))
            .cloned()
            .collect();
        Ok(out)
    }

    fn get(&self, path: &str) -> Result<Option<Vec<u8>>, SyncError> {
        let _ = validate_sync_path(path)?;
        let map = self
            .objects
            .lock()
            .map_err(|_| SyncError::Backend("memory backend lock poisoned".to_owned()))?;
        Ok(map.get(path).cloned())
    }

    fn get_bounded(&self, path: &str, max_bytes: usize) -> Result<Option<Vec<u8>>, SyncError> {
        let _ = validate_sync_path(path)?;
        let map = self
            .objects
            .lock()
            .map_err(|_| SyncError::Backend("memory backend lock poisoned".to_owned()))?;
        let Some(bytes) = map.get(path) else {
            return Ok(None);
        };
        if bytes.len() > max_bytes {
            return Err(SyncError::ObjectTooLarge { max_bytes });
        }
        Ok(Some(bytes.clone()))
    }

    fn put_atomic(&self, path: &str, data: &[u8]) -> Result<(), SyncError> {
        let _ = validate_sync_path(path)?;
        let mut map = self
            .objects
            .lock()
            .map_err(|_| SyncError::Backend("memory backend lock poisoned".to_owned()))?;
        if path.starts_with("ops/") && map.contains_key(path) {
            return Err(SyncError::Backend(format!(
                "refusing to overwrite existing immutable sync batch {path}: already exists"
            )));
        }
        map.insert(path.to_owned(), data.to_vec());
        Ok(())
    }

    fn delete(&self, path: &str) -> Result<(), SyncError> {
        let _ = validate_sync_path(path)?;
        let mut map = self
            .objects
            .lock()
            .map_err(|_| SyncError::Backend("memory backend lock poisoned".to_owned()))?;
        map.remove(path);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    fn validate_sync_path_rejects_windows_reserved_device_names() {
        for reserved in [
            "con", "prn", "aux", "nul", "com1", "com5", "com9", "lpt1", "lpt4", "lpt9",
        ] {
            let as_dir = format!("ops/{reserved}/00000000000000000001.enc");
            assert!(
                matches!(
                    validate_sync_path(&as_dir),
                    Err(SyncError::PathInvalid { .. })
                ),
                "expected reserved dir `{reserved}` to be rejected"
            );
            let as_stem = format!("checkpoints/{reserved}.enc");
            assert!(
                matches!(
                    validate_sync_path(&as_stem),
                    Err(SyncError::PathInvalid { .. })
                ),
                "expected reserved stem `{reserved}.enc` to be rejected"
            );
        }
        // Non-reserved neighbors remain valid.
        assert!(validate_sync_path("ops/console/00000000000000000001.enc").is_ok());
        assert!(validate_sync_path("checkpoints/com10.enc").is_ok());
        assert!(validate_sync_path("checkpoints/null.enc").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn local_folder_backend_get_bounded_rejects_fifo_without_blocking() {
        let Ok(tmp) = tempfile::TempDir::new() else {
            return;
        };
        let Ok(backend) = LocalFolderBackend::open(tmp.path()) else {
            return;
        };
        let node_dir = tmp.path().join("ops").join("node1");
        if fs::create_dir_all(&node_dir).is_err() {
            return;
        }
        let fifo_path = node_dir.join("00000000000000000001.enc");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            return;
        }
        let res = backend.get_bounded("ops/node1/00000000000000000001.enc", 1_024);
        assert!(
            matches!(res, Err(SyncError::PathInvalid { .. })),
            "expected PathInvalid on FIFO, got {res:?}"
        );
    }

    #[test]
    fn f011_create_new_fallback_preserves_existing_ops_batch_on_already_exists() {
        let Ok(tmp) = tempfile::TempDir::new() else {
            return;
        };
        let target = tmp.path().join("00000000000000000001.enc");
        let committed = b"committed-ops-batch-bytes";
        assert!(fs::write(&target, committed).is_ok());

        let err = publish_immutable_via_create_new(
            &target,
            "ops/node1/00000000000000000001.enc",
            b"competing-overwrite",
        );
        assert!(
            matches!(err, Err(SyncError::Backend(_))),
            "expected AlreadyExists backend error, got {err:?}"
        );
        assert!(
            target.exists(),
            "AlreadyExists must NEVER unlink an existing committed ops batch"
        );
        assert_eq!(
            fs::read(&target).ok().as_deref(),
            Some(committed.as_slice())
        );
    }

    #[test]
    fn f011_memory_backend_refuses_overwriting_existing_ops_key() {
        let backend = MemoryBackend::new();
        let ops_key = "ops/node1/00000000000000000001.enc";
        assert!(backend.put_atomic(ops_key, b"first-batch").is_ok());
        let dup = backend.put_atomic(ops_key, b"second-batch");
        assert!(
            matches!(dup, Err(SyncError::Backend(_))),
            "MemoryBackend must reject overwriting existing ops/ key, got {dup:?}"
        );
        assert_eq!(
            backend.get(ops_key).ok().flatten().as_deref(),
            Some(b"first-batch".as_slice())
        );

        // Non-ops mutable keys (e.g. checkpoints) remain overwritable.
        let ckpt_key = "checkpoints/latest.enc";
        assert!(backend.put_atomic(ckpt_key, b"v1").is_ok());
        assert!(backend.put_atomic(ckpt_key, b"v2").is_ok());
        assert_eq!(
            backend.get(ckpt_key).ok().flatten().as_deref(),
            Some(b"v2".as_slice())
        );
    }
}
