//! Local-first SQLite storage engine, transactional DDL migrations, and integrity checks.

use skra_model::SchemaVersion;

/// Current on-disk Skra catalog format version.
pub const CATALOG_SCHEMA_VERSION: SchemaVersion = SchemaVersion(1);

/// Safety-first SQLite runtime policy for opening a `.skra` database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoragePolicy {
    /// Enforce `PRAGMA journal_mode = WAL`.
    pub wal_mode: bool,
    /// Enforce `PRAGMA foreign_keys = ON`.
    pub enforce_foreign_keys: bool,
    /// Run quick integrity verification on open.
    pub verify_on_open: bool,
}

impl Default for StoragePolicy {
    fn default() -> Self {
        Self {
            wal_mode: true,
            enforce_foreign_keys: true,
            verify_on_open: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_storage_policy_enables_all_safety_invariants() {
        let policy = StoragePolicy::default();
        assert!(policy.wal_mode);
        assert!(policy.enforce_foreign_keys);
        assert!(policy.verify_on_open);
        assert_eq!(CATALOG_SCHEMA_VERSION, SchemaVersion(1));
    }
}
