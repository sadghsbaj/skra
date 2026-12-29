//! Integrity-tagged opaque keyset pagination cursor codec (BLAKE3 + URL-safe Base64).

use serde::{Deserialize, Serialize};
use skra_model::{CellValue, OpaqueCursor, RecordId, SchemaVersion, SortClause, TableId};

use crate::error::QueryError;

const CURSOR_FORMAT_VERSION: u8 = 1;
const CURSOR_TAG_DOMAIN: &[u8] = b"skra-cursor-v1:";
const TAG_LEN: usize = 8;
/// Maximum encoded `Base64URL` cursor byte length accepted by [`decode_cursor`].
const MAX_CURSOR_BYTES: usize = 1_048_576;

/// Decoded payload carried inside an [`OpaqueCursor`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct CursorPayload {
    pub v: u8,
    pub table_id: TableId,
    pub schema_version: u32,
    pub sort_fingerprint: [u8; 8],
    pub sort_values: Vec<CellValue>,
    pub record_id: RecordId,
}

/// Computes a deterministic 8-byte fingerprint of the canonical sort clauses.
pub(crate) fn compute_sort_fingerprint(sort: &[SortClause]) -> Result<[u8; 8], QueryError> {
    let bytes = serde_json::to_vec(sort)?;
    let hash = blake3::hash(&bytes);
    let mut fp = [0u8; 8];
    fp.copy_from_slice(&hash.as_bytes()[..8]);
    Ok(fp)
}

/// Encodes a cursor payload using a precomputed `sort_fingerprint` (avoiding repeated
/// sort-clause serialization & hashing per row).
pub(crate) fn encode_cursor_with_fingerprint(
    table_id: TableId,
    schema_version: SchemaVersion,
    sort_fingerprint: [u8; 8],
    sort_values: Vec<CellValue>,
    record_id: RecordId,
) -> Result<OpaqueCursor, QueryError> {
    let payload = CursorPayload {
        v: CURSOR_FORMAT_VERSION,
        table_id,
        schema_version: schema_version.0,
        sort_fingerprint,
        sort_values,
        record_id,
    };
    let json = serde_json::to_vec(&payload)?;
    let tag = compute_tag(&json);
    let mut raw = Vec::with_capacity(json.len() + TAG_LEN);
    raw.extend_from_slice(&json);
    raw.extend_from_slice(&tag);
    Ok(OpaqueCursor(base64url_encode(&raw)))
}

/// Encodes a cursor payload into a signed, URL-safe Base64 [`OpaqueCursor`].
#[cfg(test)]
pub(crate) fn encode_cursor(
    table_id: TableId,
    schema_version: SchemaVersion,
    sort: &[SortClause],
    sort_values: Vec<CellValue>,
    record_id: RecordId,
) -> Result<OpaqueCursor, QueryError> {
    let sort_fingerprint = compute_sort_fingerprint(sort)?;
    encode_cursor_with_fingerprint(
        table_id,
        schema_version,
        sort_fingerprint,
        sort_values,
        record_id,
    )
}

/// Decodes and validates an [`OpaqueCursor`] against table, schema version, and sort order.
pub(crate) fn decode_cursor(
    cursor: &OpaqueCursor,
    expected_table: TableId,
    expected_schema_version: SchemaVersion,
    expected_sort: &[SortClause],
) -> Result<CursorPayload, QueryError> {
    if cursor.0.len() > MAX_CURSOR_BYTES {
        return Err(QueryError::InvalidCursor {
            reason: "cursor_too_large",
        });
    }
    let raw = base64url_decode(&cursor.0).ok_or(QueryError::InvalidCursor {
        reason: "malformed_base64",
    })?;
    if raw.len() <= TAG_LEN {
        return Err(QueryError::InvalidCursor {
            reason: "truncated_payload",
        });
    }
    let (json, tag) = raw.split_at(raw.len() - TAG_LEN);
    let expected_tag = compute_tag(json);
    if tag != expected_tag {
        return Err(QueryError::InvalidCursor {
            reason: "integrity_tag_mismatch",
        });
    }
    let payload: CursorPayload =
        serde_json::from_slice(json).map_err(|_| QueryError::InvalidCursor {
            reason: "malformed_json",
        })?;
    if payload.v != CURSOR_FORMAT_VERSION {
        return Err(QueryError::InvalidCursor {
            reason: "unsupported_cursor_version",
        });
    }
    if payload.table_id != expected_table {
        return Err(QueryError::InvalidCursor {
            reason: "table_mismatch",
        });
    }
    if payload.schema_version != expected_schema_version.0 {
        return Err(QueryError::InvalidCursor {
            reason: "schema_version_mismatch",
        });
    }
    let expected_fp = compute_sort_fingerprint(expected_sort)?;
    if payload.sort_fingerprint != expected_fp || payload.sort_values.len() != expected_sort.len() {
        return Err(QueryError::InvalidCursor {
            reason: "sort_order_mismatch",
        });
    }
    Ok(payload)
}

fn compute_tag(json: &[u8]) -> [u8; TAG_LEN] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(CURSOR_TAG_DOMAIN);
    hasher.update(json);
    let out = hasher.finalize();
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(&out.as_bytes()[..TAG_LEN]);
    tag
}

const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut chunks = input.chunks_exact(3);
    for chunk in chunks.by_ref() {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(char::from(B64_URL[((n >> 18) & 0x3f) as usize]));
        out.push(char::from(B64_URL[((n >> 12) & 0x3f) as usize]));
        out.push(char::from(B64_URL[((n >> 6) & 0x3f) as usize]));
        out.push(char::from(B64_URL[(n & 0x3f) as usize]));
    }
    let rem = chunks.remainder();
    match rem.len() {
        1 => {
            let n = u32::from(rem[0]) << 16;
            out.push(char::from(B64_URL[((n >> 18) & 0x3f) as usize]));
            out.push(char::from(B64_URL[((n >> 12) & 0x3f) as usize]));
        }
        2 => {
            let n = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8);
            out.push(char::from(B64_URL[((n >> 18) & 0x3f) as usize]));
            out.push(char::from(B64_URL[((n >> 12) & 0x3f) as usize]));
            out.push(char::from(B64_URL[((n >> 6) & 0x3f) as usize]));
        }
        _ => {}
    }
    out
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut idx = 0;
    while idx < bytes.len() {
        let rem = bytes.len() - idx;
        let c0 = decode_b64_char(bytes[idx])?;
        let c1 = decode_b64_char(bytes[idx + 1])?;
        if rem == 2 && (c1 & 0x0f) != 0 {
            return None;
        }
        out.push((c0 << 2) | (c1 >> 4));
        if rem >= 3 {
            let c2 = decode_b64_char(bytes[idx + 2])?;
            if rem == 3 && (c2 & 0x03) != 0 {
                return None;
            }
            out.push((c1 << 4) | (c2 >> 2));
            if rem >= 4 {
                let c3 = decode_b64_char(bytes[idx + 3])?;
                out.push((c2 << 6) | c3);
                idx += 4;
            } else {
                idx += 3;
            }
        } else {
            idx += 2;
        }
    }
    Some(out)
}

const fn decode_b64_char(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use skra_model::{ColumnId, ColumnRef, NullsOrder, SortDirection};

    use super::*;

    #[test]
    fn cursor_roundtrip_and_tamper_detection() -> Result<(), QueryError> {
        let tid = TableId::new_v7();
        let rid = RecordId::new_v7();
        let cid = ColumnId::new_v7();
        let sort = vec![SortClause {
            column: ColumnRef::User(cid),
            direction: SortDirection::Asc,
            nulls: NullsOrder::Last,
            case_insensitive: false,
        }];

        let cur = encode_cursor(
            tid,
            SchemaVersion(2),
            &sort,
            vec![CellValue::Text("hello".to_owned())],
            rid,
        )?;
        let dec = decode_cursor(&cur, tid, SchemaVersion(2), &sort)?;
        assert_eq!(dec.record_id, rid);

        // Tamper 1 character -> rejected.
        let mut bad = cur.0.clone();
        let flip = if bad.ends_with('A') { 'B' } else { 'A' };
        bad.pop();
        bad.push(flip);
        assert!(matches!(
            decode_cursor(&OpaqueCursor(bad), tid, SchemaVersion(2), &sort),
            Err(QueryError::InvalidCursor { .. })
        ));

        // Wrong schema version -> rejected.
        assert!(matches!(
            decode_cursor(&cur, tid, SchemaVersion(3), &sort),
            Err(QueryError::InvalidCursor {
                reason: "schema_version_mismatch"
            })
        ));
        Ok(())
    }
}
