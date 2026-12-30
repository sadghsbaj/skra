//! Hardened ZIP / ZIP64 pre-open validation and anti-backtracking reader.
//!
//! `zip 7.3`'s `ZipArchive::get_metadata` backtracks across arbitrary earlier `PK\x05\x06`
//! signatures whenever a trailing EOCD fails central-directory parsing, and eagerly calls
//! `Vec::with_capacity(number_of_files)` before callers can inspect `archive.len()`.
//!
//! [`open_prechecked_zip_archive`] closes this entire attack class mathematically:
//! 1. Validates the canonical trailing EOCD (and ZIP64 EOCD/Locator when present), enforcing
//!    single-disk invariants, `record_size` bounds, `total_entries <= max_entries`, and exact
//!    adjacency (`cd_off + cd_size == cd_end`).
//! 2. Sequentially walks all `total_entries` Central Directory File Headers (`PK\x01\x02`) and
//!    rejects any embedded `PK\x05\x06`/`PK\x06\x06` signatures inside `[cd_off..cd_end]`.
//! 3. Wraps the underlying reader in [`MaskedZipOpenReader`], which masks `[0..cd_off]` to
//!    `0x00` ONLY while `ZipArchive::new` runs — making backtracking to any hidden/earlier EOCD
//!    impossible (while preserving legitimate nested `.zip` attachment blobs once open).

use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use zip::ZipArchive;

use crate::error::StorageError;

/// Maximum permitted ZIP64 extensible data sector + fixed fields (`44..=65_536`).
const MAX_ZIP64_RECORD_SIZE: u64 = 65_536;
/// Maximum permitted Central Directory size in bytes (`64 MiB`).
const MAX_CENTRAL_DIR_BYTES: u64 = 64 * 1024 * 1024;

/// Wrapper reader that masks offsets `< mask_below` to `0x00` while `mask_active` is `true`.
pub(crate) struct MaskedZipOpenReader<R> {
    inner: R,
    file_len: u64,
    pos: u64,
    inner_pos: u64,
    mask_below: u64,
    mask_active: Arc<AtomicBool>,
}

impl<R: Read + Seek> MaskedZipOpenReader<R> {
    fn new(inner: R, file_len: u64, mask_below: u64, mask_active: Arc<AtomicBool>) -> Self {
        Self {
            inner,
            file_len,
            pos: 0,
            inner_pos: 0,
            mask_below,
            mask_active,
        }
    }

    /// Unwraps the inner reader after rewinding it to byte offset 0.
    pub(crate) fn into_inner(self) -> R {
        self.inner
    }

    fn sync_inner_pos(&mut self) -> io::Result<()> {
        if self.inner_pos != self.pos {
            self.inner.seek(SeekFrom::Start(self.pos))?;
            self.inner_pos = self.pos;
        }
        Ok(())
    }
}

impl<R: Read + Seek> Read for MaskedZipOpenReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.file_len {
            return Ok(0);
        }
        if self.mask_active.load(Ordering::Acquire) && self.pos < self.mask_below {
            let masked_rem = self.mask_below.saturating_sub(self.pos);
            let n = usize::try_from(masked_rem)
                .unwrap_or(usize::MAX)
                .min(buf.len());
            buf[..n].fill(0);
            self.pos = self.pos.saturating_add(u64::try_from(n).unwrap_or(0));
            return Ok(n);
        }
        self.sync_inner_pos()?;
        let n = self.inner.read(buf)?;
        let n_u64 = u64::try_from(n).unwrap_or(0);
        self.pos = self.pos.saturating_add(n_u64);
        self.inner_pos = self.inner_pos.saturating_add(n_u64);
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for MaskedZipOpenReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target: i128 = match pos {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
            SeekFrom::End(d) => i128::from(self.file_len) + i128::from(d),
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek to a negative position",
            ));
        }
        let target_u64 = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek position overflow"))?;
        self.pos = target_u64;
        if !self.mask_active.load(Ordering::Acquire) || self.pos >= self.mask_below {
            self.sync_inner_pos()?;
        }
        Ok(self.pos)
    }
}

/// Pre-validates a ZIP archive's trailing EOCD, ZIP64 metadata, and Central Directory headers,
/// then opens it with [`ZipArchive::new`] while masking `[0..cd_off]` to prevent backtracking to
/// any hidden/earlier decoy EOCD.
pub(crate) fn open_prechecked_zip_archive<R: Read + Seek>(
    mut reader: R,
    max_entries: usize,
    archive_path: &Path,
    map_zip_err: impl FnOnce(&zip::result::ZipError) -> StorageError,
) -> Result<ZipArchive<MaskedZipOpenReader<R>>, StorageError> {
    let (file_len, cd_off) = precheck_zip_eocd_entries(&mut reader, max_entries, archive_path)?;
    let mask_active = Arc::new(AtomicBool::new(true));
    let masked = MaskedZipOpenReader::new(reader, file_len, cd_off, Arc::clone(&mask_active));
    let archive = ZipArchive::new(masked).map_err(|e| map_zip_err(&e))?;
    mask_active.store(false, Ordering::Release);
    if archive.offset() != 0 {
        return Err(StorageError::InvalidState {
            code: "archive_invalid_eocd",
        });
    }
    if archive.len() > max_entries {
        return Err(StorageError::InvalidState {
            code: "archive_entry_limit",
        });
    }
    Ok(archive)
}

/// Validates a ZIP file's canonical trailing EOCD, ZIP64 invariants, and sequential CDFH walk,
/// returning `(file_len, cd_off)` on success.
#[allow(clippy::too_many_lines)]
pub(crate) fn precheck_zip_eocd_entries<R: Read + Seek>(
    reader: &mut R,
    max_entries: usize,
    archive_path: &Path,
) -> Result<(u64, u64), StorageError> {
    let file_len = reader
        .seek(SeekFrom::End(0))
        .map_err(|e| StorageError::io(archive_path, e))?;
    if file_len < 22 {
        return Err(StorageError::InvalidState {
            code: "archive_invalid_eocd",
        });
    }
    let tail_len = usize::try_from(file_len.min(65_535 + 22)).unwrap_or(65_557);
    let tail_start = file_len.saturating_sub(u64::try_from(tail_len).unwrap_or(u64::MAX));
    reader
        .seek(SeekFrom::Start(tail_start))
        .map_err(|e| StorageError::io(archive_path, e))?;
    let mut tail = vec![0u8; tail_len];
    reader
        .read_exact(&mut tail)
        .map_err(|e| StorageError::io(archive_path, e))?;

    // Require canonical trailing EOCD (`pos + 22 + comment_len == tail.len()`).
    let mut found_eocd: Option<usize> = None;
    for pos in (0..=tail.len().saturating_sub(22)).rev() {
        if tail[pos..pos + 4] == [0x50, 0x4B, 0x05, 0x06] {
            let comment_len = usize::from(u16::from_le_bytes([tail[pos + 20], tail[pos + 21]]));
            if pos + 22 + comment_len == tail.len() {
                found_eocd = Some(pos);
                break;
            }
        }
    }
    let Some(eocd_rel) = found_eocd else {
        return Err(StorageError::InvalidState {
            code: "archive_invalid_eocd",
        });
    };

    let eocd_abs = tail_start.saturating_add(u64::try_from(eocd_rel).unwrap_or(u64::MAX));
    let disk_num = u16::from_le_bytes([tail[eocd_rel + 4], tail[eocd_rel + 5]]);
    let cd_disk = u16::from_le_bytes([tail[eocd_rel + 6], tail[eocd_rel + 7]]);
    let disk_entries_16 = u16::from_le_bytes([tail[eocd_rel + 8], tail[eocd_rel + 9]]);
    let total_entries_16 = u16::from_le_bytes([tail[eocd_rel + 10], tail[eocd_rel + 11]]);
    let cd_size_32 = u32::from_le_bytes([
        tail[eocd_rel + 12],
        tail[eocd_rel + 13],
        tail[eocd_rel + 14],
        tail[eocd_rel + 15],
    ]);
    let cd_offset_32 = u32::from_le_bytes([
        tail[eocd_rel + 16],
        tail[eocd_rel + 17],
        tail[eocd_rel + 18],
        tail[eocd_rel + 19],
    ]);

    // Check for ZIP64 EOCD Locator immediately preceding EOCD (20 bytes, sig PK\x06\x07).
    let mut locator_info: Option<(u64, [u8; 20])> = None;
    if eocd_abs >= 20 {
        let loc_abs = eocd_abs - 20;
        let mut loc = [0u8; 20];
        reader
            .seek(SeekFrom::Start(loc_abs))
            .map_err(|e| StorageError::io(archive_path, e))?;
        if reader.read_exact(&mut loc).is_ok() && loc[0..4] == [0x50, 0x4B, 0x06, 0x07] {
            locator_info = Some((loc_abs, loc));
        }
    }

    let requires_zip64 = locator_info.is_some()
        || total_entries_16 == 0xFFFF
        || disk_entries_16 == 0xFFFF
        || cd_offset_32 == 0xFFFF_FFFF
        || cd_size_32 == 0xFFFF_FFFF;

    let (total_entries, cd_off, cd_size, cd_end, z64_off_opt, loc_abs_opt) = if requires_zip64 {
        let Some((loc_abs, loc)) = locator_info else {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        };
        let loc_disk_with_z64 = u32::from_le_bytes([loc[4], loc[5], loc[6], loc[7]]);
        let z64_off = u64::from_le_bytes([
            loc[8], loc[9], loc[10], loc[11], loc[12], loc[13], loc[14], loc[15],
        ]);
        let loc_num_disks = u32::from_le_bytes([loc[16], loc[17], loc[18], loc[19]]);
        if loc_disk_with_z64 != 0 || loc_num_disks > 1 || z64_off >= loc_abs {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        if loc_abs - z64_off < 56 {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        let mut z64 = [0u8; 56];
        reader
            .seek(SeekFrom::Start(z64_off))
            .map_err(|e| StorageError::io(archive_path, e))?;
        if reader.read_exact(&mut z64).is_err() || z64[0..4] != [0x50, 0x4B, 0x06, 0x06] {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        let record_size = u64::from_le_bytes([
            z64[4], z64[5], z64[6], z64[7], z64[8], z64[9], z64[10], z64[11],
        ]);
        if !(44..=MAX_ZIP64_RECORD_SIZE).contains(&record_size)
            || record_size.checked_add(12) != Some(loc_abs - z64_off)
        {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        let z64_disk_num = u32::from_le_bytes([z64[16], z64[17], z64[18], z64[19]]);
        let z64_disk_with_cd = u32::from_le_bytes([z64[20], z64[21], z64[22], z64[23]]);
        if z64_disk_num != 0 || z64_disk_with_cd != 0 {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        let disk_64 = u64::from_le_bytes([
            z64[24], z64[25], z64[26], z64[27], z64[28], z64[29], z64[30], z64[31],
        ]);
        let total_64 = u64::from_le_bytes([
            z64[32], z64[33], z64[34], z64[35], z64[36], z64[37], z64[38], z64[39],
        ]);
        let z64_cd_size = u64::from_le_bytes([
            z64[40], z64[41], z64[42], z64[43], z64[44], z64[45], z64[46], z64[47],
        ]);
        let z64_cd_off = u64::from_le_bytes([
            z64[48], z64[49], z64[50], z64[51], z64[52], z64[53], z64[54], z64[55],
        ]);
        let max_u64 = u64::try_from(max_entries).unwrap_or(u64::MAX);
        if total_64 > max_u64 || disk_64 > max_u64 {
            return Err(StorageError::InvalidState {
                code: "archive_entry_limit",
            });
        }
        if disk_64 != total_64 {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        // Mirror `zip 7.3`'s `Zip32CentralDirectoryEnd::may_be_zip64()`:
        // `zip` only enters ZIP64 mode when `total_entries_16 == 0xFFFF || cd_offset_32 == 0xFFFF_FFFF`.
        // When `zip` stays in ZIP32 mode despite a ZIP64 locator/sentinel, require exact ZIP32<->ZIP64
        // parity so mismatched ZIP32 fields cannot bypass `max_entries` or diverge when `calamine`
        // re-opens the unmasked file.
        let zip_uses_zip64 = total_entries_16 == 0xFFFF || cd_offset_32 == 0xFFFF_FFFF;
        if !zip_uses_zip64 {
            if disk_num != 0
                || cd_disk != 0
                || disk_entries_16 != total_entries_16
                || u64::from(total_entries_16) != total_64
                || u64::from(cd_offset_32) != z64_cd_off
                || u64::from(cd_size_32) != z64_cd_size
            {
                return Err(StorageError::InvalidState {
                    code: "archive_invalid_eocd",
                });
            }
        } else if (disk_num != 0 && disk_num != 0xFFFF) || (cd_disk != 0 && cd_disk != 0xFFFF) {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        let total_usize = usize::try_from(total_64).map_err(|_| StorageError::InvalidState {
            code: "archive_entry_limit",
        })?;
        (
            total_usize,
            z64_cd_off,
            z64_cd_size,
            z64_off,
            Some(z64_off),
            Some(loc_abs),
        )
    } else {
        if disk_num != 0 || cd_disk != 0 || disk_entries_16 != total_entries_16 {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        let total_usize = usize::from(total_entries_16);
        if total_usize > max_entries {
            return Err(StorageError::InvalidState {
                code: "archive_entry_limit",
            });
        }
        (
            total_usize,
            u64::from(cd_offset_32),
            u64::from(cd_size_32),
            eocd_abs,
            None,
            None,
        )
    };

    if cd_size > MAX_CENTRAL_DIR_BYTES || cd_off.checked_add(cd_size) != Some(cd_end) {
        return Err(StorageError::InvalidState {
            code: "archive_invalid_eocd",
        });
    }

    // Require byte 0 to be a canonical ZIP signature (`PK\x03\x04` for non-empty archives or
    // `PK\x05\x06`/`PK\x06\x06` for 0-entry archives at offset 0) so prepended non-ZIP polyglot
    // headers (such as OLE/CFB headers parsed by `calamine` before `ZipArchive::new`) are rejected.
    let mut lead_sig = [0u8; 4];
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| StorageError::io(archive_path, e))?;
    reader
        .read_exact(&mut lead_sig)
        .map_err(|e| StorageError::io(archive_path, e))?;
    let valid_lead = if total_entries > 0 {
        lead_sig == *b"PK\x03\x04"
    } else {
        cd_off == 0 && (lead_sig == *b"PK\x05\x06" || lead_sig == *b"PK\x06\x06")
    };
    if !valid_lead {
        return Err(StorageError::InvalidState {
            code: "archive_invalid_eocd",
        });
    }

    // 1. Walk every CDFH entry sequentially in `[cd_off..cd_end]`.
    verify_central_directory_entries(reader, cd_off, cd_size, total_entries, archive_path)?;
    // 2. Scan the ENTIRE unmasked region `[cd_off..file_len]` (including Central Directory,
    //    ZIP64 extensible data sector, ZIP64 Locator, and EOCD comment) and reject ANY `PK\x05\x06`,
    //    `PK\x06\x06`, or `PK\x06\x07` at any offset other than the validated `(eocd_abs, z64_off, loc_abs)`.
    verify_unique_tail_signatures(
        reader,
        cd_off,
        file_len,
        eocd_abs,
        z64_off_opt,
        loc_abs_opt,
        archive_path,
    )?;

    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| StorageError::io(archive_path, e))?;
    Ok((file_len, cd_off))
}

fn verify_central_directory_entries<R: Read + Seek>(
    reader: &mut R,
    cd_off: u64,
    cd_size: u64,
    total_entries: usize,
    archive_path: &Path,
) -> Result<(), StorageError> {
    reader
        .seek(SeekFrom::Start(cd_off))
        .map_err(|e| StorageError::io(archive_path, e))?;

    let mut consumed = 0u64;
    let mut hdr = [0u8; 46];

    for _ in 0..total_entries {
        if consumed.saturating_add(46) > cd_size {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        reader
            .read_exact(&mut hdr)
            .map_err(|_| StorageError::InvalidState {
                code: "archive_invalid_eocd",
            })?;
        if hdr[0..4] != *b"PK\x01\x02" {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }

        let fname_len = usize::from(u16::from_le_bytes([hdr[28], hdr[29]]));
        let extra_len = usize::from(u16::from_le_bytes([hdr[30], hdr[31]]));
        let comment_len = usize::from(u16::from_le_bytes([hdr[32], hdr[33]]));
        let var_len = fname_len
            .saturating_add(extra_len)
            .saturating_add(comment_len);
        let entry_total = 46u64.saturating_add(u64::try_from(var_len).unwrap_or(u64::MAX));
        if consumed.saturating_add(entry_total) > cd_size {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        if var_len > 0 {
            let skip = i64::try_from(var_len).map_err(|_| StorageError::InvalidState {
                code: "archive_invalid_eocd",
            })?;
            reader
                .seek(SeekFrom::Current(skip))
                .map_err(|_| StorageError::InvalidState {
                    code: "archive_invalid_eocd",
                })?;
        }
        consumed = consumed.saturating_add(entry_total);
    }

    if consumed != cd_size {
        return Err(StorageError::InvalidState {
            code: "archive_invalid_eocd",
        });
    }
    Ok(())
}

/// Stream-scans the entire unmasked byte range `[cd_off..file_len]` (Central Directory,
/// ZIP64 extensible data sector, Locator, EOCD, and EOCD comment) and rejects any occurrence of
/// `PK\x05\x06`, `PK\x06\x06`, or `PK\x06\x07` at any offset other than the validated positions.
fn verify_unique_tail_signatures<R: Read + Seek>(
    reader: &mut R,
    cd_off: u64,
    file_len: u64,
    eocd_abs: u64,
    z64_off_opt: Option<u64>,
    loc_abs_opt: Option<u64>,
    archive_path: &Path,
) -> Result<(), StorageError> {
    reader
        .seek(SeekFrom::Start(cd_off))
        .map_err(|e| StorageError::io(archive_path, e))?;

    let mut buf = vec![0u8; 64 * 1024 + 3];
    let mut carry = 0usize;
    let mut abs_pos = cd_off;
    let mut remaining = file_len.saturating_sub(cd_off);

    while remaining > 0 {
        let to_read = usize::try_from(remaining)
            .unwrap_or(usize::MAX)
            .min(64 * 1024);
        let n = reader
            .read(&mut buf[carry..carry + to_read])
            .map_err(|e| StorageError::io(archive_path, e))?;
        if n == 0 {
            return Err(StorageError::InvalidState {
                code: "archive_invalid_eocd",
            });
        }
        let total_len = carry + n;
        let base_abs = abs_pos.saturating_sub(u64::try_from(carry).unwrap_or(0));
        if total_len >= 4 {
            for idx in 0..=total_len - 4 {
                let sig = &buf[idx..idx + 4];
                let sig_abs = base_abs.saturating_add(u64::try_from(idx).unwrap_or(u64::MAX));
                if sig == [0x50, 0x4B, 0x05, 0x06] && sig_abs != eocd_abs {
                    return Err(StorageError::InvalidState {
                        code: "archive_invalid_eocd",
                    });
                }
                if sig == [0x50, 0x4B, 0x06, 0x06] && Some(sig_abs) != z64_off_opt {
                    return Err(StorageError::InvalidState {
                        code: "archive_invalid_eocd",
                    });
                }
                if sig == [0x50, 0x4B, 0x06, 0x07] && Some(sig_abs) != loc_abs_opt {
                    return Err(StorageError::InvalidState {
                        code: "archive_invalid_eocd",
                    });
                }
            }
        }
        let new_carry = total_len.min(3);
        if new_carry > 0 {
            buf.copy_within(total_len - new_carry..total_len, 0);
        }
        carry = new_carry;
        let n_u64 = u64::try_from(n).unwrap_or(0);
        abs_pos = abs_pos.saturating_add(n_u64);
        remaining = remaining.saturating_sub(n_u64);
    }
    Ok(())
}
