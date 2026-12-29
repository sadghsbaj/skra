//! Validated logical identifiers (`ApiName`) and user-facing names (`DisplayName`).

use core::fmt;

use serde::{Deserialize, Deserializer, Serialize};

use crate::error::ModelError;

/// Maximum length in bytes of a validated [`ApiName`].
pub const MAX_API_NAME_LEN: usize = 64;

/// Maximum length in characters of a validated [`DisplayName`].
pub const MAX_DISPLAY_NAME_LEN: usize = 128;

const RESERVED_API_NAMES: &[&str] = &[
    // JS / TS reserved, strict-mode keywords & hazardous object properties
    "arguments",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "constructor",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "eval",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "prototype",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
    // Skra system columns
    "_id",
    "_created_at",
    "_updated_at",
    "_deleted_at",
    "__proto__",
];

/// Validated ASCII identifier used in JS scripts, `.d.ts` codegen, and CLI queries.
///
/// Format: starts with lowercase ASCII letter `[a-z]`, followed by `[a-z0-9_]*`,
/// length `1..=64`, not a reserved JS/Skra keyword.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct ApiName(String);

impl ApiName {
    /// Validates and constructs an [`ApiName`].
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidApiName`] if the name violates identifier rules.
    pub fn new(raw: impl Into<String>) -> Result<Self, ModelError> {
        let value = raw.into();
        let bytes = value.as_bytes();
        if bytes.is_empty() || bytes.len() > MAX_API_NAME_LEN {
            return Err(ModelError::InvalidApiName(value));
        }
        if !bytes[0].is_ascii_lowercase() {
            return Err(ModelError::InvalidApiName(value));
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
        {
            return Err(ModelError::InvalidApiName(value));
        }
        if RESERVED_API_NAMES.contains(&value.as_str()) {
            return Err(ModelError::InvalidApiName(value));
        }
        Ok(Self(value))
    }

    /// Returns the identifier as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ApiName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ApiName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::new(s).map_err(serde::de::Error::custom)
    }
}

/// Validated user-facing table or column label.
///
/// Trimmed, `1..=128` Unicode scalar values, no control characters, and rejects
/// reserved physical SQLite prefixes (`sqlite_*`, `_skra_*`, `t_<32hex>`, `r_<32hex>`)
/// so auto-maintained readable SQLite `VIEW`s can never collide with physical tables.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct DisplayName(String);

impl DisplayName {
    /// Validates and constructs a [`DisplayName`].
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidDisplayName`] if the label is empty, untrimmed,
    /// contains control characters, exceeds length limits, or uses a reserved prefix.
    pub fn new(raw: impl Into<String>) -> Result<Self, ModelError> {
        let value = raw.into();
        let char_count = value.chars().count();
        if char_count == 0 || char_count > MAX_DISPLAY_NAME_LEN {
            return Err(ModelError::InvalidDisplayName(value));
        }
        if value.trim() != value || value.chars().any(char::is_control) {
            return Err(ModelError::InvalidDisplayName(value));
        }
        if is_reserved_physical_name(&value) {
            return Err(ModelError::InvalidDisplayName(value));
        }
        Ok(Self(value))
    }

    /// Returns the display name as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DisplayName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for DisplayName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::new(s).map_err(serde::de::Error::custom)
    }
}

fn is_reserved_physical_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "_id" | "_created_at" | "_updated_at" | "_deleted_at"
    ) {
        return true;
    }
    if lower.starts_with("sqlite_")
        || lower.starts_with("_skra_")
        || lower.starts_with("idx_")
        || lower.ends_with("__rebuild")
    {
        return true;
    }
    if (lower.starts_with("t_") || lower.starts_with("r_") || lower.starts_with("c_"))
        && lower.len() >= 34
        && lower.as_bytes()[2..34].iter().all(u8::is_ascii_hexdigit)
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_name_validation_accepts_clean_and_rejects_reserved() {
        assert!(ApiName::new("netto_preis").is_ok());
        assert!(ApiName::new("a1").is_ok());
        assert!(ApiName::new("").is_err());
        assert!(ApiName::new("Netto").is_err());
        assert!(ApiName::new("1abc").is_err());
        assert!(ApiName::new("a-b").is_err());
        assert!(ApiName::new("class").is_err());
        assert!(ApiName::new("constructor").is_err());
        assert!(ApiName::new("await").is_err());
        assert!(ApiName::new("eval").is_err());
        assert!(ApiName::new("static").is_err());
        assert!(ApiName::new("_id").is_err());
    }

    #[test]
    fn display_name_allows_unicode_and_blocks_physical_collisions() {
        assert!(DisplayName::new("Geschäftskunden (€)").is_ok());
        assert!(DisplayName::new("Order").is_ok());
        assert!(DisplayName::new("Select").is_ok());
        assert!(DisplayName::new("").is_err());
        assert!(DisplayName::new(" padded").is_err());
        assert!(DisplayName::new("line\nbreak").is_err());
        assert!(DisplayName::new("_skra_meta").is_err());
        assert!(DisplayName::new("SQLITE_master").is_err());
        assert!(DisplayName::new("t_0123456789abcdef0123456789abcdef").is_err());
        assert!(DisplayName::new("t_0123456789abcdef0123456789abcdef__rebuild").is_err());
        assert!(DisplayName::new("r_0123456789abcdef0123456789abcdef").is_err());
        assert!(DisplayName::new("idx_skra_oplog_hlc").is_err());
        assert!(DisplayName::new("foo__rebuild").is_err());
        assert!(DisplayName::new("_id").is_err());
        assert!(DisplayName::new("_ID").is_err());
        assert!(DisplayName::new("_created_at").is_err());
        assert!(DisplayName::new("_updated_at").is_err());
        assert!(DisplayName::new("_deleted_at").is_err());
        // Short t_ names are not physical UUID names and remain allowed.
        assert!(DisplayName::new("t_shirt").is_ok());
    }
}
