//! Error types, resource budgets, and cooperative cancellation for `skra-script`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use skra_model::{ColumnId, DecimalError, ModelError, RelationId};
use thiserror::Error;

/// Maximum length of a single formula or script source in UTF-8 bytes.
pub const MAX_SCRIPT_SOURCE_BYTES: usize = 65_536;
/// Maximum serialized JSON payload size returned from JS formulas/scripts.
pub const MAX_JS_JSON_BYTES: usize = 256 * 1024;
/// Maximum related rows materialized into a single `rel.<api>` array for formula evaluation.
pub const MAX_FORMULA_REL_ROWS: usize = 1_000;
/// Maximum database write operations allowed in a single Stage-2 action/trigger execution.
pub const MAX_SCRIPT_OPS_PER_RUN: usize = 500;
/// Maximum nested trigger re-entrancy depth before rolling back the transaction (ADR-0004).
pub const MAX_TRIGGER_DEPTH: usize = 8;

/// Cooperative cancellation token shared across UI / storage / QuickJS interrupt handlers.
#[derive(Clone, Debug, Default)]
pub struct ScriptCancelToken {
    cancelled: Arc<AtomicBool>,
}

impl ScriptCancelToken {
    /// Creates a new uncancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a cancellation token backed by an existing shared atomic flag.
    #[must_use]
    pub fn from_arc(cancelled: Arc<AtomicBool>) -> Self {
        Self { cancelled }
    }

    /// Signals any in-flight JS evaluation observing this token to abort immediately.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Returns `true` if [`Self::cancel`] has been called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn raw_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }
}

/// Strict resource budget enforced on every sandboxed QuickJS-ng execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptLimits {
    /// Maximum QuickJS heap memory in bytes.
    pub max_memory_bytes: usize,
    /// Maximum wall-clock execution duration in milliseconds (`0` = no timeout).
    pub timeout_ms: u64,
    /// Maximum QuickJS call stack size in bytes.
    pub max_stack_bytes: usize,
}

impl ScriptLimits {
    /// Stage-1 pure formula budget (ADR-0004: 4 MiB RAM, 50 ms timeout, 256 KiB stack).
    #[must_use]
    pub const fn formula_default() -> Self {
        Self {
            max_memory_bytes: 4 * 1024 * 1024,
            timeout_ms: 50,
            max_stack_bytes: 256 * 1024,
        }
    }

    /// Stage-2 transactional action / trigger budget (ADR-0004: 32 MiB RAM, 2 s timeout, 512 KiB stack).
    #[must_use]
    pub const fn action_default() -> Self {
        Self {
            max_memory_bytes: 32 * 1024 * 1024,
            timeout_ms: 2_000,
            max_stack_bytes: 512 * 1024,
        }
    }
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self::formula_default()
    }
}

/// Errors returned by sandboxed JS compilation, analysis, or execution.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ScriptError {
    /// Execution exceeded its wall-clock timeout budget.
    #[error("script execution timed out after {timeout_ms} ms")]
    Timeout {
        /// Configured timeout budget in milliseconds.
        timeout_ms: u64,
    },
    /// Execution was cooperatively cancelled via [`ScriptCancelToken`].
    #[error("script execution was cancelled")]
    Cancelled,
    /// Execution exceeded its heap memory budget.
    #[error("script exceeded memory limit of {max_bytes} bytes")]
    MemoryLimitExceeded {
        /// Configured heap limit in bytes.
        max_bytes: usize,
    },
    /// Source exceeded [`MAX_SCRIPT_SOURCE_BYTES`].
    #[error("script source exceeds maximum of {max_bytes} bytes")]
    SourceTooLarge {
        /// Maximum allowed source bytes.
        max_bytes: usize,
    },
    /// Script is marked [`skra_model::ScriptTrust::Untrusted`] and cannot run.
    #[error("untrusted script cannot execute until explicitly approved")]
    UntrustedScript,
    /// Action script exceeded [`MAX_SCRIPT_OPS_PER_RUN`].
    #[error("script exceeded maximum of {max_ops} database operations per run")]
    OperationLimitExceeded {
        /// Maximum permitted operations.
        max_ops: usize,
    },
    /// Trigger re-entrancy exceeded [`MAX_TRIGGER_DEPTH`].
    #[error("trigger re-entrancy exceeded maximum depth of {max_depth}")]
    TriggerReentrancyExceeded {
        /// Maximum permitted trigger depth.
        max_depth: usize,
    },
    /// Syntax or runtime evaluation error surfaced by QuickJS-ng.
    #[error("script evaluation failed: {0}")]
    Evaluation(String),
    /// Formula result could not be converted to its declared [`skra_model::FormulaResultType`].
    #[error("formula result type mismatch: {0}")]
    ResultTypeMismatch(String),
    /// Host database callback failed during Stage-2 action execution.
    #[error("host operation failed: {0}")]
    HostError(String),
}

/// Static validation and DAG errors produced when compiling or registering a formula.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum FormulaError {
    /// Formula expression is empty or whitespace-only.
    #[error("formula expression cannot be empty")]
    EmptySource,
    /// Formula source exceeded [`MAX_SCRIPT_SOURCE_BYTES`].
    #[error("formula source exceeds maximum of {max_bytes} bytes")]
    SourceTooLarge {
        /// Maximum allowed bytes.
        max_bytes: usize,
    },
    /// Invalid JavaScript syntax detected by QuickJS-ng compilation.
    #[error("formula syntax error: {0}")]
    SyntaxError(String),
    /// Formula attempted dynamic or opaque access on `row` or `rel` (unsound for DAG).
    #[error("dynamic or opaque access on `{ident}` is not allowed in formulas: {detail}")]
    DynamicAccessNotAllowed {
        /// Offending root identifier (`row` or `rel`).
        ident: &'static str,
        /// Actionable explanation.
        detail: String,
    },
    /// Formula referenced an unknown or archived column/relation API name.
    #[error("unknown formula reference `{name}`: {detail}")]
    UnknownReference {
        /// Referenced API identifier.
        name: String,
        /// Context describing where the lookup failed.
        detail: String,
    },
    /// Formula referenced a column type not supported in formulas (e.g. unresolvable relation hop).
    #[error("unsupported formula reference `{name}`: {detail}")]
    UnsupportedReference {
        /// Referenced API identifier.
        name: String,
        /// Explanation.
        detail: String,
    },
    /// Formula dependency graph contains a cycle.
    #[error("circular formula dependency detected involving {cycle:?}")]
    CycleDetected {
        /// Column IDs participating in the cycle.
        cycle: Vec<ColumnId>,
    },
    /// Referenced relation is archived or invalid from the owning table.
    #[error("invalid relation {relation_id} in formula")]
    InvalidRelation {
        /// Offending relation ID.
        relation_id: RelationId,
    },
    /// Decimal configuration or conversion error.
    #[error("decimal error: {0}")]
    Decimal(#[from] DecimalError),
    /// Core domain model error.
    #[error("model error: {0}")]
    Model(#[from] ModelError),
}
