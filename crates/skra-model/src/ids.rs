//! Strongly typed 128-bit UUIDv7 identifiers, 32-byte BLAKE3 blob hashes,
//! replica `NodeId`, `SchemaVersion`, and Hybrid Logical Clock timestamps.

use core::fmt;
use core::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
use uuid::Uuid;

use crate::error::ModelError;

/// Helper macro generating a strongly typed 16-byte UUIDv7 identifier wrapper.
macro_rules! define_uuid_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name([u8; 16]);

        impl $name {
            /// Generates a new time-ordered UUIDv7 identifier.
            #[must_use]
            pub fn new_v7() -> Self {
                Self(*Uuid::now_v7().as_bytes())
            }

            /// Creates an identifier from raw 16 bytes.
            #[must_use]
            pub const fn from_bytes(bytes: [u8; 16]) -> Self {
                Self(bytes)
            }

            /// Creates an identifier from a byte slice if its length is exactly 16.
            ///
            /// # Errors
            /// Returns [`ModelError::InvalidIdBytes`] if `slice.len() != 16`.
            pub fn from_slice(slice: &[u8]) -> Result<Self, ModelError> {
                let bytes: [u8; 16] = slice.try_into().map_err(|_| ModelError::InvalidIdBytes {
                    expected: 16,
                    actual: slice.len(),
                })?;
                Ok(Self(bytes))
            }

            /// Returns the underlying 16-byte representation.
            #[must_use]
            pub const fn as_bytes(&self) -> &[u8; 16] {
                &self.0
            }

            /// Converts this identifier to a `uuid::Uuid`.
            #[must_use]
            pub const fn to_uuid(&self) -> Uuid {
                Uuid::from_bytes(self.0)
            }

            /// Returns a 32-character lowercase hexadecimal string without hyphens.
            #[must_use]
            pub fn to_hex32(&self) -> String {
                encode_hex(&self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.to_uuid())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.to_uuid())
            }
        }

        impl FromStr for $name {
            type Err = ModelError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let parsed = Uuid::parse_str(s)
                    .map_err(|_| ModelError::InvalidUuidString(s.to_owned()))?;
                Ok(Self(*parsed.as_bytes()))
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.to_uuid().to_string())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let s = String::deserialize(deserializer)?;
                Self::from_str(&s).map_err(serde::de::Error::custom)
            }
        }
    };
}

define_uuid_id!(
    /// Unique 128-bit identifier for a Skra database bundle.
    DatabaseId
);
define_uuid_id!(
    /// Unique 128-bit identifier for a logical user table.
    TableId
);
define_uuid_id!(
    /// Unique 128-bit identifier for a logical column.
    ColumnId
);
define_uuid_id!(
    /// Unique 128-bit identifier for a table relation.
    RelationId
);
define_uuid_id!(
    /// Unique 128-bit record identifier (UUIDv7-compatible layout).
    RecordId
);
define_uuid_id!(
    /// Unique 128-bit migration record identifier.
    MigrationId
);
define_uuid_id!(
    /// Unique 128-bit undo transaction identifier.
    TxId
);
define_uuid_id!(
    /// Unique 128-bit operation-log entry identifier.
    OpId
);
define_uuid_id!(
    /// Unique 128-bit cell validation / quarantine issue identifier.
    IssueId
);
define_uuid_id!(
    /// Unique 128-bit sync conflict entry identifier.
    ConflictId
);
define_uuid_id!(
    /// Unique 128-bit persisted script or trigger identifier.
    ScriptId
);
define_uuid_id!(
    /// Unique 128-bit saved view identifier.
    ViewId
);
define_uuid_id!(
    /// Unique 128-bit saved dashboard identifier.
    DashboardId
);
define_uuid_id!(
    /// Unique 128-bit saved import profile identifier.
    ImportProfileId
);

impl TableId {
    /// Returns the stable physical SQLite table name (`t_<32hex>`).
    #[must_use]
    pub fn physical_name(&self) -> String {
        format!("t_{}", self.to_hex32())
    }
}

impl ColumnId {
    /// Returns the stable physical SQLite column name (`c_<32hex>`).
    #[must_use]
    pub fn physical_name(&self) -> String {
        format!("c_{}", self.to_hex32())
    }
}

impl RelationId {
    /// Returns the stable physical SQLite join-table name (`r_<32hex>`) for N:M relations.
    #[must_use]
    pub fn join_table_name(&self) -> String {
        format!("r_{}", self.to_hex32())
    }
}

/// 32-byte BLAKE3 content hash identifying an immutable blob attachment.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobHash([u8; 32]);

impl BlobHash {
    /// Constructs a [`BlobHash`] from 32 raw bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Constructs a [`BlobHash`] from a byte slice if length is exactly 32.
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidIdBytes`] if `slice.len() != 32`.
    pub fn from_slice(slice: &[u8]) -> Result<Self, ModelError> {
        let bytes: [u8; 32] = slice.try_into().map_err(|_| ModelError::InvalidIdBytes {
            expected: 32,
            actual: slice.len(),
        })?;
        Ok(Self(bytes))
    }

    /// Returns the underlying 32 bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Returns the 64-character lowercase hexadecimal representation.
    #[must_use]
    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }

    /// Returns the 2-character hex shard directory prefix (`blobs/<prefix>/<hex>`).
    #[must_use]
    pub fn shard_prefix(&self) -> String {
        encode_hex(&self.0[..1])
    }
}

impl fmt::Debug for BlobHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BlobHash({})", self.to_hex())
    }
}

impl fmt::Display for BlobHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl FromStr for BlobHash {
    type Err = ModelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ModelError::InvalidBlobHash(s.to_owned()));
        }
        let mut bytes = [0u8; 32];
        for (i, slot) in bytes.iter_mut().enumerate() {
            let start = i * 2;
            let byte_hex = s
                .get(start..start + 2)
                .ok_or_else(|| ModelError::InvalidBlobHash(s.to_owned()))?;
            *slot = u8::from_str_radix(byte_hex, 16)
                .map_err(|_| ModelError::InvalidBlobHash(s.to_owned()))?;
        }
        Ok(Self(bytes))
    }
}

impl Serialize for BlobHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for BlobHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::from_str(&s).map_err(serde::de::Error::custom)
    }
}

/// Unique identifier for a local device / replica participating in sync.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct NodeId(String);

impl NodeId {
    /// Creates a new [`NodeId`] if `raw` is non-empty, trimmed, and <= 64 bytes.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Option<Self> {
        let value = raw.into();
        if value.is_empty() || value.len() > 64 || value.trim() != value {
            return None;
        }
        if value.chars().any(char::is_control) {
            return None;
        }
        Some(Self(value))
    }

    /// Returns the node identifier as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for NodeId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::new(s).ok_or_else(|| serde::de::Error::custom("invalid NodeId"))
    }
}

/// Hybrid Logical Clock timestamp for deterministic, causal cross-device ordering.
///
/// Total ordering is defined lexicographically by `(physical_ms, counter, node_id)`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct HlcTimestamp {
    /// Wall-clock milliseconds since UNIX epoch.
    pub physical_ms: u64,
    /// Logical counter disambiguating events within the same millisecond.
    pub counter: u32,
    /// Tie-breaking replica identifier.
    pub node_id: NodeId,
}

/// Errors produced when advancing or merging Hybrid Logical Clocks.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum HlcError {
    /// The logical counter overflowed `u32::MAX` within a single millisecond.
    #[error("HLC logical counter overflow")]
    CounterOverflow,
}

impl HlcTimestamp {
    /// Advances a local clock given the current wall-clock time `now_ms`.
    ///
    /// Guarantees strict monotonicity even if the system wall clock jumps backwards.
    ///
    /// # Errors
    /// Returns [`HlcError::CounterOverflow`] if more than `u32::MAX` events occur
    /// within the same physical millisecond.
    pub fn tick(&self, now_ms: u64) -> Result<Self, HlcError> {
        if now_ms > self.physical_ms {
            Ok(Self {
                physical_ms: now_ms,
                counter: 0,
                node_id: self.node_id.clone(),
            })
        } else {
            let counter = self
                .counter
                .checked_add(1)
                .ok_or(HlcError::CounterOverflow)?;
            Ok(Self {
                physical_ms: self.physical_ms,
                counter,
                node_id: self.node_id.clone(),
            })
        }
    }

    /// Merges a received remote timestamp into this local clock at `now_ms`.
    ///
    /// # Errors
    /// Returns [`HlcError::CounterOverflow`] if the logical counter overflows.
    pub fn observe(&self, remote: &Self, now_ms: u64) -> Result<Self, HlcError> {
        let max_phys = self.physical_ms.max(remote.physical_ms).max(now_ms);
        let counter = if max_phys == self.physical_ms && max_phys == remote.physical_ms {
            self.counter
                .max(remote.counter)
                .checked_add(1)
                .ok_or(HlcError::CounterOverflow)?
        } else if max_phys == self.physical_ms {
            self.counter
                .checked_add(1)
                .ok_or(HlcError::CounterOverflow)?
        } else if max_phys == remote.physical_ms {
            remote
                .counter
                .checked_add(1)
                .ok_or(HlcError::CounterOverflow)?
        } else {
            0
        };

        Ok(Self {
            physical_ms: max_phys,
            counter,
            node_id: self.node_id.clone(),
        })
    }
}

/// Monotonic database schema version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SchemaVersion(pub u32);

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_ids_roundtrip_hex_and_string() -> Result<(), ModelError> {
        let tid = TableId::new_v7();
        let parsed: TableId = tid.to_string().parse()?;
        assert_eq!(tid, parsed);
        assert_eq!(tid.physical_name().len(), 34);
        assert!(tid.physical_name().starts_with("t_"));

        let cid = ColumnId::new_v7();
        assert!(cid.physical_name().starts_with("c_"));

        let rid = RelationId::new_v7();
        assert!(rid.join_table_name().starts_with("r_"));
        Ok(())
    }

    #[test]
    fn blob_hash_roundtrips_and_extracts_shard() -> Result<(), ModelError> {
        let mut bytes = [0u8; 32];
        bytes[0] = 0xab;
        bytes[31] = 0x0f;
        let hash = BlobHash::from_bytes(bytes);
        assert_eq!(hash.shard_prefix(), "ab");
        let parsed: BlobHash = hash.to_hex().parse()?;
        assert_eq!(hash, parsed);
        assert!("not-a-hash".parse::<BlobHash>().is_err());
        let mut with_plus = hash.to_hex();
        with_plus.replace_range(0..1, "+");
        assert!(with_plus.parse::<BlobHash>().is_err());
        Ok(())
    }

    #[test]
    fn node_id_rejects_empty_and_untrimmed_values() {
        assert!(NodeId::new("").is_none());
        assert!(NodeId::new(" node-a").is_none());
        assert!(NodeId::new("node-a ").is_none());
        assert!(NodeId::new("node\na").is_none());
        assert_eq!(
            NodeId::new("node-a").map(|n| n.as_str().to_owned()),
            Some("node-a".to_owned())
        );
    }

    #[test]
    fn hlc_tick_is_monotonic_even_when_wall_clock_regresses() -> Result<(), HlcError> {
        let Some(node) = NodeId::new("android-1") else {
            return Err(HlcError::CounterOverflow);
        };
        let t0 = HlcTimestamp {
            physical_ms: 1_000,
            counter: 0,
            node_id: node,
        };
        let t1 = t0.tick(900)?;
        assert_eq!(t1.physical_ms, 1_000);
        assert_eq!(t1.counter, 1);
        assert!(t1 > t0);

        let t2 = t1.tick(1_500)?;
        assert_eq!(t2.physical_ms, 1_500);
        assert_eq!(t2.counter, 0);
        assert!(t2 > t1);
        Ok(())
    }

    #[test]
    fn hlc_observe_advances_past_both_local_and_remote() -> Result<(), HlcError> {
        let Some(local_node) = NodeId::new("desktop-1") else {
            return Err(HlcError::CounterOverflow);
        };
        let Some(remote_node) = NodeId::new("android-1") else {
            return Err(HlcError::CounterOverflow);
        };
        let local = HlcTimestamp {
            physical_ms: 2_000,
            counter: 2,
            node_id: local_node,
        };
        let remote = HlcTimestamp {
            physical_ms: 2_000,
            counter: 5,
            node_id: remote_node,
        };
        let merged = local.observe(&remote, 1_900)?;
        assert_eq!(merged.physical_ms, 2_000);
        assert_eq!(merged.counter, 6);
        assert!(merged > local);
        assert!(merged > remote);
        Ok(())
    }
}
