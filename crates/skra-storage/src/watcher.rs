//! Pinned read-only SQLite `PRAGMA data_version` watcher for detecting external commits
//! (e.g. CLI or background sync processes writing to the same Skra bundle).

use std::sync::Mutex;

use rusqlite::Connection;

use crate::error::StorageError;

struct WatcherState {
    conn: Connection,
    last_version: i64,
}

/// Thread-safe watcher holding a dedicated pinned read-only SQLite connection to detect
/// commits made by other connections via `PRAGMA data_version`.
///
/// SQLite tracks `PRAGMA data_version` per connection; pinning one connection guarantees that
/// commits made by any other connection (in-process or external process) increment the observed
/// counter reliably across polls.
pub struct DataVersionWatcher {
    state: Mutex<WatcherState>,
}

impl DataVersionWatcher {
    pub(crate) fn new(conn: Connection) -> Result<Self, StorageError> {
        let initial = query_data_version(&conn)?;
        Ok(Self {
            state: Mutex::new(WatcherState {
                conn,
                last_version: initial,
            }),
        })
    }

    /// Queries `PRAGMA data_version` on the pinned connection, updates the tracked version,
    /// and returns `true` if another connection committed changes since the previous poll.
    ///
    /// # Errors
    /// Returns [`StorageError::LockPoisoned`] or [`StorageError::Sqlite`] on failure.
    pub fn poll_changed(&self) -> Result<bool, StorageError> {
        let mut state = self.state.lock().map_err(|_| StorageError::LockPoisoned)?;
        let current = query_data_version(&state.conn)?;
        if current == state.last_version {
            Ok(false)
        } else {
            state.last_version = current;
            Ok(true)
        }
    }

    /// Queries and returns the current `PRAGMA data_version` observed on the pinned connection
    /// without advancing the [`Self::poll_changed`] baseline.
    ///
    /// # Errors
    /// Returns [`StorageError::LockPoisoned`] or [`StorageError::Sqlite`] on failure.
    pub fn current_version(&self) -> Result<i64, StorageError> {
        let state = self.state.lock().map_err(|_| StorageError::LockPoisoned)?;
        query_data_version(&state.conn)
    }
}

fn query_data_version(conn: &Connection) -> Result<i64, StorageError> {
    let ver: i64 = conn.query_row("PRAGMA data_version", [], |row| row.get(0))?;
    Ok(ver)
}
