//! Core domain types, identifiers, Hybrid Logical Clocks (HLC), and schema contracts for Skra.
//!
//! This crate is the innermost ring of the Skra workspace: it has zero platform, UI,
//! or storage-driver dependencies.

use core::fmt;

/// Unique 128-bit record identifier (UUIDv7-compatible layout).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordId([u8; 16]);

impl RecordId {
    /// Creates a `RecordId` from raw 16 bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Returns the underlying 16-byte representation.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

/// Unique identifier for a local device / replica participating in sync.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(String);

impl NodeId {
    /// Creates a new [`NodeId`] if `raw` is non-empty and trimmed.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Option<Self> {
        let value = raw.into();
        if value.is_empty() || value.trim() != value {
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

/// Hybrid Logical Clock timestamp for deterministic, causal cross-device ordering.
///
/// Total ordering is defined lexicographically by `(physical_ms, counter, node_id)`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HlcTimestamp {
    /// Wall-clock milliseconds since UNIX epoch.
    pub physical_ms: u64,
    /// Logical counter disambiguating events within the same millisecond.
    pub counter: u32,
    /// Tie-breaking replica identifier.
    pub node_id: NodeId,
}

/// Errors produced when advancing or merging Hybrid Logical Clocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HlcError {
    /// The logical counter overflowed `u32::MAX` within a single millisecond.
    CounterOverflow,
}

impl fmt::Display for HlcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CounterOverflow => write!(f, "HLC logical counter overflow"),
        }
    }
}

impl std::error::Error for HlcError {}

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SchemaVersion(pub u32);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_id_rejects_empty_and_untrimmed_values() {
        assert!(NodeId::new("").is_none());
        assert!(NodeId::new(" node-a").is_none());
        assert!(NodeId::new("node-a ").is_none());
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
