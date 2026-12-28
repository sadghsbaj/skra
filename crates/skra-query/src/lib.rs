//! Query execution, keyset-paginated viewport windows, and incremental formula DAGs.

use skra_model::RecordId;

/// Hard upper bound on rows returned in a single virtualized viewport window.
pub const MAX_PAGE_SIZE: u16 = 500;

/// Bounded keyset-pagination request designed for coarse-grained UI/FFI transfers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageRequest {
    /// Optional exclusive cursor pointing to the last record of the previous window.
    pub after: Option<RecordId>,
    /// Requested page size (clamped to `1..=MAX_PAGE_SIZE`).
    limit: u16,
}

impl PageRequest {
    /// Creates a bounded [`PageRequest`], clamping `limit` into `1..=MAX_PAGE_SIZE`.
    #[must_use]
    pub const fn new(after: Option<RecordId>, limit: u16) -> Self {
        let clamped = if limit == 0 {
            1
        } else if limit > MAX_PAGE_SIZE {
            MAX_PAGE_SIZE
        } else {
            limit
        };
        Self {
            after,
            limit: clamped,
        }
    }

    /// Returns the effective bounded page size.
    #[must_use]
    pub const fn limit(&self) -> u16 {
        self.limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_request_clamps_bounds() {
        assert_eq!(PageRequest::new(None, 0).limit(), 1);
        assert_eq!(PageRequest::new(None, 120).limit(), 120);
        assert_eq!(PageRequest::new(None, 5_000).limit(), MAX_PAGE_SIZE);
    }
}
