//! Bidirectional SQLite value codec and deterministic, zero-data-loss type conversion matrix.

use rusqlite::types::Value as SqlValue;
use skra_model::{
    BlobHash, CellValue, Decimal, FieldType, IsoDate, RecordId, TypeConfig, ValidationCode,
};

use crate::error::StorageError;

/// Result of converting a cell value during `ChangeColumnType` or `UpdateColumnConfig`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ConversionResult {
    /// Value converted losslessly into the target column representation.
    Converted(CellValue),
    /// Value could not be converted losslessly; original JSON is preserved in quarantine.
    Quarantine {
        raw_value_json: String,
        reason: String,
    },
}

/// Encodes a [`CellValue`] into an SQLite [`SqlValue`] matching `field_type` and `config`.
///
/// # Errors
/// Returns a structured [`ValidationCode`] if the value does not match `field_type`
/// or violates decimal/float bounds.
pub fn encode_cell_value(
    value: &CellValue,
    field_type: FieldType,
    config: &TypeConfig,
) -> Result<SqlValue, ValidationCode> {
    if matches!(value, CellValue::Null) {
        return Ok(SqlValue::Null);
    }

    match (field_type, value) {
        (FieldType::Text, CellValue::Text(s)) => Ok(SqlValue::Text(s.clone())),
        (FieldType::Integer, CellValue::Integer(n)) => Ok(SqlValue::Integer(*n)),
        (FieldType::Decimal, CellValue::Decimal(d)) => d
            .to_scaled_i64(config.decimal_scale)
            .map(SqlValue::Integer)
            .map_err(|_| ValidationCode::TypeMismatch {
                expected: field_type.as_tag().to_owned(),
            }),
        (FieldType::Float, CellValue::Float(f)) if f.is_finite() => Ok(SqlValue::Real(*f)),
        (FieldType::Boolean, CellValue::Boolean(b)) => Ok(SqlValue::Integer(i64::from(*b))),
        (FieldType::Date, CellValue::Date(d)) => Ok(SqlValue::Text(d.to_string())),
        (FieldType::DateTime, CellValue::DateTime(ms))
        | (FieldType::Duration, CellValue::Duration(ms)) => Ok(SqlValue::Integer(*ms)),
        (FieldType::SingleSelect, CellValue::SingleSelect(id)) => Ok(SqlValue::Text(id.clone())),
        (FieldType::MultiSelect, CellValue::MultiSelect(ids)) => {
            let mut canonical = ids.clone();
            canonical.sort();
            canonical.dedup();
            serde_json::to_string(&canonical)
                .map(SqlValue::Text)
                .map_err(|_| ValidationCode::TypeMismatch {
                    expected: field_type.as_tag().to_owned(),
                })
        }
        (FieldType::Relation1ToN, CellValue::Relation(rid)) => {
            Ok(SqlValue::Blob(rid.as_bytes().to_vec()))
        }
        (FieldType::Attachment, CellValue::Attachments(hashes)) => {
            let hexes: Vec<String> = hashes.iter().map(BlobHash::to_hex).collect();
            serde_json::to_string(&hexes)
                .map(SqlValue::Text)
                .map_err(|_| ValidationCode::TypeMismatch {
                    expected: field_type.as_tag().to_owned(),
                })
        }
        (FieldType::Json, CellValue::Json(v)) => serde_json::to_string(v)
            .map(SqlValue::Text)
            .map_err(|_| ValidationCode::TypeMismatch {
                expected: field_type.as_tag().to_owned(),
            }),
        (FieldType::Formula, _) => {
            if let Some(ref fcfg) = config.formula {
                let target_cfg = TypeConfig {
                    decimal_scale: fcfg.decimal_scale,
                    ..TypeConfig::default()
                };
                encode_cell_value(value, fcfg.result_type.to_field_type(), &target_cfg)
            } else {
                Err(ValidationCode::TypeMismatch {
                    expected: field_type.as_tag().to_owned(),
                })
            }
        }
        _ => Err(ValidationCode::TypeMismatch {
            expected: field_type.as_tag().to_owned(),
        }),
    }
}

/// Decodes a stored SQLite [`SqlValue`] into a typed [`CellValue`].
///
/// # Errors
/// Returns [`StorageError`] if the SQLite value does not match `field_type` or fails decoding.
pub fn decode_sql_value(
    sql_val: SqlValue,
    field_type: FieldType,
    config: &TypeConfig,
) -> Result<CellValue, StorageError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(CellValue::Null);
    }

    match (field_type, sql_val) {
        (FieldType::Text, SqlValue::Text(s)) => Ok(CellValue::Text(s)),
        (FieldType::Integer, SqlValue::Integer(n)) => Ok(CellValue::Integer(n)),
        (FieldType::Decimal, SqlValue::Integer(scaled)) => Ok(CellValue::Decimal(
            Decimal::from_scaled_i64(scaled, config.decimal_scale)?,
        )),
        (FieldType::Float, SqlValue::Real(f)) => Ok(CellValue::finite_float(f)?),
        (FieldType::Float, SqlValue::Integer(n)) => {
            #[allow(clippy::cast_precision_loss)]
            let f = n as f64;
            Ok(CellValue::finite_float(f)?)
        }
        (FieldType::Boolean, SqlValue::Integer(n)) => Ok(CellValue::Boolean(n != 0)),
        (FieldType::Date, SqlValue::Text(s)) => Ok(CellValue::Date(s.parse::<IsoDate>()?)),
        (FieldType::DateTime, SqlValue::Integer(ms)) => Ok(CellValue::DateTime(ms)),
        (FieldType::Duration, SqlValue::Integer(ms)) => Ok(CellValue::Duration(ms)),
        (FieldType::SingleSelect, SqlValue::Text(s)) => Ok(CellValue::SingleSelect(s)),
        (FieldType::MultiSelect, SqlValue::Text(s)) => {
            let ids: Vec<String> = serde_json::from_str(&s)?;
            Ok(CellValue::MultiSelect(ids))
        }
        (FieldType::Relation1ToN, SqlValue::Blob(bytes)) => {
            Ok(CellValue::Relation(RecordId::from_slice(&bytes)?))
        }
        (FieldType::Attachment, SqlValue::Text(s)) => {
            let hexes: Vec<String> = serde_json::from_str(&s)?;
            let mut hashes = Vec::with_capacity(hexes.len());
            for h in hexes {
                hashes.push(h.parse::<BlobHash>()?);
            }
            Ok(CellValue::Attachments(hashes))
        }
        (FieldType::Json, SqlValue::Text(s)) => Ok(CellValue::Json(serde_json::from_str(&s)?)),
        (FieldType::Formula, other) => {
            if let Some(ref fcfg) = config.formula {
                let target_cfg = TypeConfig {
                    decimal_scale: fcfg.decimal_scale,
                    ..TypeConfig::default()
                };
                decode_sql_value(other, fcfg.result_type.to_field_type(), &target_cfg)
            } else {
                match other {
                    SqlValue::Null | SqlValue::Blob(_) => Ok(CellValue::Null),
                    SqlValue::Integer(n) => Ok(CellValue::Integer(n)),
                    SqlValue::Real(f) => Ok(CellValue::finite_float(f)?),
                    SqlValue::Text(s) => Ok(CellValue::Text(s)),
                }
            }
        }
        (FieldType::Rollup, other) => match other {
            SqlValue::Null | SqlValue::Blob(_) => Ok(CellValue::Null),
            SqlValue::Integer(n) => Ok(CellValue::Integer(n)),
            SqlValue::Real(f) => Ok(CellValue::finite_float(f)?),
            SqlValue::Text(s) => Ok(CellValue::Text(s)),
        },
        (ft, other) => Err(StorageError::CorruptedCatalog(format!(
            "SQLite value {other:?} incompatible with field type {}",
            ft.as_tag()
        ))),
    }
}

/// Deterministically converts a [`CellValue`] from one [`FieldType`] to another.
///
/// Any value that cannot be converted losslessly returns [`ConversionResult::Quarantine`]
/// carrying the original JSON payload so no user data is ever silently dropped.
#[allow(clippy::too_many_lines)]
pub(crate) fn convert_cell_value(
    value: &CellValue,
    target_type: FieldType,
    target_config: &TypeConfig,
) -> Result<ConversionResult, StorageError> {
    if value.is_null() {
        return Ok(ConversionResult::Converted(CellValue::Null));
    }

    let quarantine = |reason: &str| -> Result<ConversionResult, StorageError> {
        Ok(ConversionResult::Quarantine {
            raw_value_json: serde_json::to_string(value)?,
            reason: reason.to_owned(),
        })
    };

    match target_type {
        FieldType::Text => Ok(ConversionResult::Converted(CellValue::Text(
            cell_value_to_text(value)?,
        ))),
        FieldType::Integer => match value {
            CellValue::Integer(n) => Ok(ConversionResult::Converted(CellValue::Integer(*n))),
            CellValue::Boolean(b) => Ok(ConversionResult::Converted(CellValue::Integer(
                i64::from(*b),
            ))),
            CellValue::Decimal(d) => match d.to_scaled_i64(0) {
                Ok(n) => Ok(ConversionResult::Converted(CellValue::Integer(n))),
                Err(_) => quarantine("decimal_has_fractional_part_or_overflow"),
            },
            CellValue::Text(s) => match s.trim().parse::<i64>() {
                Ok(n) => Ok(ConversionResult::Converted(CellValue::Integer(n))),
                Err(_) => quarantine("invalid_integer_text"),
            },
            _ => quarantine("unsupported_conversion_to_integer"),
        },
        FieldType::Decimal => match value {
            CellValue::Decimal(d) => match d.to_scaled_i64(target_config.decimal_scale) {
                Ok(scaled) => Ok(ConversionResult::Converted(CellValue::Decimal(
                    Decimal::from_scaled_i64(scaled, target_config.decimal_scale)?,
                ))),
                Err(_) => quarantine("decimal_precision_loss_or_overflow"),
            },
            CellValue::Integer(n) => match Decimal::new(i128::from(*n), 0)
                .and_then(|d| d.to_scaled_i64(target_config.decimal_scale))
            {
                Ok(scaled) => Ok(ConversionResult::Converted(CellValue::Decimal(
                    Decimal::from_scaled_i64(scaled, target_config.decimal_scale)?,
                ))),
                Err(_) => quarantine("integer_overflow_at_target_decimal_scale"),
            },
            CellValue::Text(s) => match s
                .trim()
                .parse::<Decimal>()
                .and_then(|d| d.to_scaled_i64(target_config.decimal_scale))
            {
                Ok(scaled) => Ok(ConversionResult::Converted(CellValue::Decimal(
                    Decimal::from_scaled_i64(scaled, target_config.decimal_scale)?,
                ))),
                Err(_) => quarantine("invalid_decimal_text"),
            },
            _ => quarantine("unsupported_conversion_to_decimal"),
        },
        FieldType::Float => match value {
            CellValue::Float(f) if f.is_finite() => {
                Ok(ConversionResult::Converted(CellValue::Float(*f)))
            }
            CellValue::Integer(n) => {
                // Only integers within exact IEEE-754 f64 mantissa range (±2^53) convert losslessly.
                if n.unsigned_abs() <= (1u64 << 53) {
                    #[allow(clippy::cast_precision_loss)]
                    let f = *n as f64;
                    Ok(ConversionResult::Converted(CellValue::Float(f)))
                } else {
                    quarantine("integer_exceeds_exact_f64_precision")
                }
            }
            CellValue::Decimal(d) => match d.to_string().parse::<f64>() {
                Ok(f) if f.is_finite() && f.to_string().parse::<Decimal>().ok() == Some(*d) => {
                    Ok(ConversionResult::Converted(CellValue::Float(f)))
                }
                _ => quarantine("decimal_to_float_precision_loss"),
            },
            CellValue::Text(s) => {
                let trimmed = s.trim();
                match trimmed.parse::<f64>() {
                    Ok(f) if f.is_finite() => {
                        if f == 0.0 && text_has_nonzero_significand(trimmed) {
                            quarantine("float_underflow_to_zero")
                        } else {
                            Ok(ConversionResult::Converted(CellValue::Float(f)))
                        }
                    }
                    _ => quarantine("invalid_float_text"),
                }
            }
            _ => quarantine("unsupported_conversion_to_float"),
        },
        FieldType::Boolean => match value {
            CellValue::Boolean(b) => Ok(ConversionResult::Converted(CellValue::Boolean(*b))),
            CellValue::Integer(0) => Ok(ConversionResult::Converted(CellValue::Boolean(false))),
            CellValue::Integer(1) => Ok(ConversionResult::Converted(CellValue::Boolean(true))),
            CellValue::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "ja" => {
                    Ok(ConversionResult::Converted(CellValue::Boolean(true)))
                }
                "false" | "0" | "no" | "nein" => {
                    Ok(ConversionResult::Converted(CellValue::Boolean(false)))
                }
                _ => quarantine("invalid_boolean_text"),
            },
            _ => quarantine("unsupported_conversion_to_boolean"),
        },
        FieldType::Date => match value {
            CellValue::Date(d) => Ok(ConversionResult::Converted(CellValue::Date(*d))),
            CellValue::Text(s) => match s.trim().parse::<IsoDate>() {
                Ok(d) => Ok(ConversionResult::Converted(CellValue::Date(d))),
                Err(_) => quarantine("invalid_iso_date_text"),
            },
            _ => quarantine("unsupported_conversion_to_date"),
        },
        FieldType::DateTime => match value {
            CellValue::DateTime(ms) | CellValue::Integer(ms) => {
                Ok(ConversionResult::Converted(CellValue::DateTime(*ms)))
            }
            CellValue::Text(s) => match s.trim().parse::<i64>() {
                Ok(ms) => Ok(ConversionResult::Converted(CellValue::DateTime(ms))),
                Err(_) => quarantine("invalid_datetime_ms_text"),
            },
            _ => quarantine("unsupported_conversion_to_datetime"),
        },
        FieldType::Duration => match value {
            CellValue::Duration(ms) | CellValue::Integer(ms) => {
                Ok(ConversionResult::Converted(CellValue::Duration(*ms)))
            }
            CellValue::Text(s) => match s.trim().parse::<i64>() {
                Ok(ms) => Ok(ConversionResult::Converted(CellValue::Duration(ms))),
                Err(_) => quarantine("invalid_duration_ms_text"),
            },
            _ => quarantine("unsupported_conversion_to_duration"),
        },
        FieldType::SingleSelect => match value {
            CellValue::SingleSelect(id) => {
                if target_config.select_options.iter().any(|o| &o.id == id) {
                    Ok(ConversionResult::Converted(CellValue::SingleSelect(
                        id.clone(),
                    )))
                } else {
                    quarantine("unknown_select_option")
                }
            }
            CellValue::Text(s) => {
                let raw = s.trim();
                if let Some(opt) = target_config.select_options.iter().find(|o| o.id == raw) {
                    return Ok(ConversionResult::Converted(CellValue::SingleSelect(
                        opt.id.clone(),
                    )));
                }
                let raw_lower = raw.to_lowercase();
                let mut label_matches = target_config
                    .select_options
                    .iter()
                    .filter(|o| o.label.to_lowercase() == raw_lower);
                if let Some(first) = label_matches.next()
                    && label_matches.next().is_none()
                {
                    return Ok(ConversionResult::Converted(CellValue::SingleSelect(
                        first.id.clone(),
                    )));
                }
                quarantine("unknown_or_ambiguous_select_option")
            }
            _ => quarantine("unsupported_conversion_to_single_select"),
        },
        FieldType::MultiSelect => match value {
            CellValue::MultiSelect(ids) => {
                if ids
                    .iter()
                    .all(|id| target_config.select_options.iter().any(|o| &o.id == id))
                {
                    Ok(ConversionResult::Converted(CellValue::MultiSelect(
                        ids.clone(),
                    )))
                } else {
                    quarantine("unknown_multi_select_option")
                }
            }
            CellValue::SingleSelect(id) => {
                if target_config.select_options.iter().any(|o| &o.id == id) {
                    Ok(ConversionResult::Converted(CellValue::MultiSelect(vec![
                        id.clone(),
                    ])))
                } else {
                    quarantine("unknown_multi_select_option")
                }
            }
            _ => quarantine("unsupported_conversion_to_multi_select"),
        },
        FieldType::Json => match value {
            CellValue::Json(v) => Ok(ConversionResult::Converted(CellValue::Json(v.clone()))),
            CellValue::Text(s) => match serde_json::from_str::<serde_json::Value>(s) {
                Ok(v) => Ok(ConversionResult::Converted(CellValue::Json(v))),
                Err(_) => quarantine("invalid_json_text"),
            },
            other => Ok(ConversionResult::Converted(CellValue::Json(
                serde_json::to_value(other)?,
            ))),
        },
        FieldType::Attachment => match value {
            CellValue::Attachments(h) => Ok(ConversionResult::Converted(CellValue::Attachments(
                h.clone(),
            ))),
            _ => quarantine("unsupported_conversion_to_attachment"),
        },
        FieldType::Relation1ToN => match value {
            CellValue::Relation(rid) => Ok(ConversionResult::Converted(CellValue::Relation(*rid))),
            _ => quarantine("unsupported_conversion_to_relation"),
        },
        FieldType::RelationManyToMany | FieldType::Formula | FieldType::Rollup => {
            quarantine("target_field_type_cannot_store_direct_values")
        }
    }
}

fn text_has_nonzero_significand(trimmed: &str) -> bool {
    let significand = trimmed.split(['e', 'E']).next().unwrap_or(trimmed);
    significand.bytes().any(|b| (b'1'..=b'9').contains(&b))
}

fn cell_value_to_text(value: &CellValue) -> Result<String, StorageError> {
    Ok(match value {
        CellValue::Null => String::new(),
        CellValue::Text(s) | CellValue::SingleSelect(s) => s.clone(),
        CellValue::Integer(n) | CellValue::DateTime(n) | CellValue::Duration(n) => n.to_string(),
        CellValue::Decimal(d) => d.to_string(),
        CellValue::Float(f) => f.to_string(),
        CellValue::Boolean(b) => b.to_string(),
        CellValue::Date(d) => d.to_string(),
        CellValue::MultiSelect(ids) => ids.join(", "),
        CellValue::Relation(rid) => rid.to_string(),
        CellValue::Attachments(hashes) => hashes
            .iter()
            .map(BlobHash::to_hex)
            .collect::<Vec<_>>()
            .join(", "),
        CellValue::Json(v) => serde_json::to_string(v)?,
    })
}
