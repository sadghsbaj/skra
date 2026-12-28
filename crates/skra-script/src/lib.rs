//! Sandboxed JavaScript scripting runtime abstraction for Skra.
//!
//! Concrete engines (starting with QuickJS-ng evaluation) implement [`ScriptRuntime`]
//! so the core remains decoupled from any specific JS engine.

use core::fmt;

/// Strict resource budget enforced on every user script execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptLimits {
    /// Maximum heap memory in bytes.
    pub max_memory_bytes: usize,
    /// Maximum execution duration in milliseconds.
    pub timeout_ms: u64,
    /// Maximum call stack depth in bytes.
    pub max_stack_bytes: usize,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: 16 * 1024 * 1024,
            timeout_ms: 250,
            max_stack_bytes: 512 * 1024,
        }
    }
}

/// Errors returned by a sandboxed script runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptError {
    /// Execution exceeded the configured timeout budget.
    Timeout,
    /// Execution exceeded the configured memory budget.
    MemoryLimitExceeded,
    /// Runtime or syntax error surfaced by the engine.
    Evaluation(String),
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => write!(f, "script execution timed out"),
            Self::MemoryLimitExceeded => write!(f, "script exceeded memory limit"),
            Self::Evaluation(msg) => write!(f, "script evaluation failed: {msg}"),
        }
    }
}

impl std::error::Error for ScriptError {}

/// Engine-agnostic contract implemented by embedded JS runtimes.
pub trait ScriptRuntime {
    /// Evaluates a pure expression string under the given [`ScriptLimits`].
    ///
    /// # Errors
    /// Returns a [`ScriptError`] if execution fails or violates sandbox limits.
    fn eval_expression(&self, source: &str, limits: ScriptLimits) -> Result<String, ScriptError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_script_limits_are_bounded() {
        let limits = ScriptLimits::default();
        assert!(limits.max_memory_bytes > 0);
        assert!(limits.timeout_ms > 0);
        assert!(limits.max_stack_bytes > 0);
    }
}
