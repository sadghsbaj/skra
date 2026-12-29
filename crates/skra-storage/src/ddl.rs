//! Safe SQL identifier quoting, physical `STRICT` table & join-table DDL generation,
//! index management, and automatic regeneration of human-readable SQLite `VIEW`s.

use core::fmt::Write as _;

use rusqlite::Connection;
use skra_model::{ColumnDef, Enforcement, FieldType, RelationDef, TableDef};

use crate::catalog;
use crate::error::StorageError;

/// Safely double-quotes an SQLite identifier, escaping internal `"` characters.
#[must_use]
pub fn quote_ident(ident: &str) -> String {
    let mut out = String::with_capacity(ident.len() + 2);
    out.push('"');
    for ch in ident.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// Builds the column definition SQL snippet for a single physical column.
pub(crate) fn column_ddl_clause(
    col: &ColumnDef,
    relation: Option<&RelationDef>,
    target_physical_table: Option<&str>,
) -> Option<String> {
    let strict_type = col.field_type.sqlite_strict_type()?;
    let col_q = quote_ident(&col.physical_name);
    let mut clause = format!("{col_q} {strict_type} NULL");

    if col.field_type == FieldType::Boolean {
        let _ = write!(clause, " CHECK({col_q} IS NULL OR {col_q} IN (0, 1))");
    }

    if col.field_type == FieldType::Relation1ToN
        && let (Some(rel), Some(target_phys)) = (relation, target_physical_table)
    {
        let target_q = quote_ident(target_phys);
        let on_delete = rel.on_delete.sqlite_clause();
        let _ = write!(
            clause,
            " CHECK({col_q} IS NULL OR length({col_q}) = 16) REFERENCES {target_q}(_id) ON DELETE {on_delete}"
        );
    }

    Some(clause)
}

/// Creates a physical `STRICT` user table (under `physical_name`) and all its indexes.
pub(crate) fn create_physical_table(
    conn: &Connection,
    physical_name: &str,
    columns: &[ColumnDef],
    relations: &[RelationDef],
    tables: &[TableDef],
) -> Result<(), StorageError> {
    let mut col_defs = vec![
        "_id BLOB PRIMARY KEY NOT NULL CHECK(length(_id) = 16)".to_owned(),
        "_created_at INTEGER NOT NULL".to_owned(),
        "_updated_at INTEGER NOT NULL".to_owned(),
        "_deleted_at INTEGER NULL".to_owned(),
    ];

    for col in columns {
        let rel = relations.iter().find(|r| r.source_column_id == col.id);
        let target_phys = rel.and_then(|r| {
            tables
                .iter()
                .find(|t| t.id == r.target_table_id)
                .map(|t| t.physical_name.as_str())
        });
        if let Some(clause) = column_ddl_clause(col, rel, target_phys) {
            col_defs.push(clause);
        }
    }

    let table_q = quote_ident(physical_name);
    let sql = format!(
        "CREATE TABLE {table_q} (\n    {}\n) STRICT",
        col_defs.join(",\n    ")
    );
    conn.execute_batch(&sql)?;
    Ok(())
}

/// Creates standard active-record, `updated_at`, FK, and hard/soft `UNIQUE` indexes on `physical_name`.
pub(crate) fn create_table_indexes(
    conn: &Connection,
    physical_name: &str,
    columns: &[ColumnDef],
) -> Result<(), StorageError> {
    let table_q = quote_ident(physical_name);
    let active_idx = quote_ident(&format!("idx_{physical_name}_active_id"));
    let updated_idx = quote_ident(&format!("idx_{physical_name}_active_updated"));
    conn.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS {active_idx} ON {table_q}(_id) WHERE _deleted_at IS NULL;
         CREATE INDEX IF NOT EXISTS {updated_idx} ON {table_q}(_updated_at, _id) WHERE _deleted_at IS NULL;"
    ))?;

    for col in columns {
        if col.archived_at.is_some() || !col.field_type.has_physical_column() {
            continue;
        }
        let col_q = quote_ident(&col.physical_name);
        if col.field_type == FieldType::Relation1ToN {
            let fk_idx = quote_ident(&format!("idx_{physical_name}_{}_fk", col.physical_name));
            conn.execute_batch(&format!(
                "CREATE INDEX IF NOT EXISTS {fk_idx} ON {table_q}({col_q}, _id) WHERE _deleted_at IS NULL;"
            ))?;
        }
        match col.constraints.unique {
            Some(Enforcement::Hard) => {
                let uniq_idx =
                    quote_ident(&format!("idx_{physical_name}_{}_uniq", col.physical_name));
                conn.execute_batch(&format!(
                    "CREATE UNIQUE INDEX IF NOT EXISTS {uniq_idx} ON {table_q}({col_q}) WHERE _deleted_at IS NULL AND {col_q} IS NOT NULL;"
                ))?;
            }
            Some(Enforcement::Soft) => {
                let soft_idx = quote_ident(&format!(
                    "idx_{physical_name}_{}_soft_uniq",
                    col.physical_name
                ));
                conn.execute_batch(&format!(
                    "CREATE INDEX IF NOT EXISTS {soft_idx} ON {table_q}({col_q}) WHERE _deleted_at IS NULL AND {col_q} IS NOT NULL;"
                ))?;
            }
            None => {}
        }
    }

    Ok(())
}

/// Synchronizes hard/soft `UNIQUE` partial indexes for a single column (create or drop).
pub(crate) fn sync_column_unique_index(
    conn: &Connection,
    physical_table: &str,
    col: &ColumnDef,
) -> Result<(), StorageError> {
    let idx_name = quote_ident(&format!("idx_{physical_table}_{}_uniq", col.physical_name));
    let soft_idx_name = quote_ident(&format!(
        "idx_{physical_table}_{}_soft_uniq",
        col.physical_name
    ));
    conn.execute_batch(&format!(
        "DROP INDEX IF EXISTS {idx_name};
         DROP INDEX IF EXISTS {soft_idx_name};"
    ))?;
    if col.archived_at.is_none() && col.field_type.has_physical_column() {
        let table_q = quote_ident(physical_table);
        let col_q = quote_ident(&col.physical_name);
        match col.constraints.unique {
            Some(Enforcement::Hard) => {
                conn.execute_batch(&format!(
                    "CREATE UNIQUE INDEX {idx_name} ON {table_q}({col_q}) WHERE _deleted_at IS NULL AND {col_q} IS NOT NULL;"
                ))?;
            }
            Some(Enforcement::Soft) => {
                conn.execute_batch(&format!(
                    "CREATE INDEX {soft_idx_name} ON {table_q}({col_q}) WHERE _deleted_at IS NULL AND {col_q} IS NOT NULL;"
                ))?;
            }
            None => {}
        }
    }
    Ok(())
}

/// Ensures the partial FK lookup index exists for an active `Relation1ToN` column.
pub(crate) fn sync_column_fk_index(
    conn: &Connection,
    physical_table: &str,
    col: &ColumnDef,
) -> Result<(), StorageError> {
    if col.archived_at.is_none() && col.field_type == FieldType::Relation1ToN {
        let table_q = quote_ident(physical_table);
        let col_q = quote_ident(&col.physical_name);
        let fk_idx = quote_ident(&format!("idx_{physical_table}_{}_fk", col.physical_name));
        conn.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS {fk_idx} ON {table_q}({col_q}, _id) WHERE _deleted_at IS NULL;"
        ))?;
    }
    Ok(())
}

/// Creates a physical `STRICT` M:N join table `r_<hex32>` and its active lookup indexes.
pub(crate) fn create_join_table(
    conn: &Connection,
    join_table_name: &str,
    source_physical: &str,
    target_physical: &str,
) -> Result<(), StorageError> {
    let join_q = quote_ident(join_table_name);
    let src_q = quote_ident(source_physical);
    let dst_q = quote_ident(target_physical);
    let rev_idx = quote_ident(&format!("idx_{join_table_name}_target"));
    let src_idx = quote_ident(&format!("idx_{join_table_name}_source_active"));
    conn.execute_batch(&format!(
        "CREATE TABLE {join_q} (
            _source_id  BLOB NOT NULL CHECK(length(_source_id) = 16) REFERENCES {src_q}(_id) ON DELETE CASCADE,
            _target_id  BLOB NOT NULL CHECK(length(_target_id) = 16) REFERENCES {dst_q}(_id) ON DELETE CASCADE,
            _sort_order INTEGER NOT NULL DEFAULT 0,
            _created_at INTEGER NOT NULL,
            _deleted_at INTEGER NULL,
            PRIMARY KEY (_source_id, _target_id)
        ) STRICT;
        CREATE INDEX {rev_idx} ON {join_q}(_target_id) WHERE _deleted_at IS NULL;
        CREATE INDEX {src_idx} ON {join_q}(_source_id, _sort_order, _target_id) WHERE _deleted_at IS NULL;"
    ))?;
    Ok(())
}

/// Drops all existing user `VIEW`s (must run before `DROP TABLE` / `ALTER TABLE RENAME`
/// during SQLite's 12-step table rebuild so `ALTER TABLE` never trips on dangling views).
pub(crate) fn drop_all_readable_views(conn: &Connection) -> Result<(), StorageError> {
    let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'view'")?;
    let existing_views: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for view_name in existing_views {
        let q = quote_ident(&view_name);
        conn.execute_batch(&format!("DROP VIEW IF EXISTS {q};"))?;
    }
    Ok(())
}

/// Drops all existing user `VIEW`s and regenerates readable SQLite `VIEW`s for all active tables.
pub(crate) fn rebuild_readable_views(conn: &Connection) -> Result<(), StorageError> {
    drop_all_readable_views(conn)?;

    let tables = catalog::load_all_tables(conn)?;
    let all_cols = catalog::load_all_columns(conn)?;

    for table in tables.iter().filter(|t| t.archived_at.is_none()) {
        let mut select_exprs = vec![
            "lower(hex(_id)) AS \"_id\"".to_owned(),
            "_created_at".to_owned(),
            "_updated_at".to_owned(),
        ];

        for col in all_cols
            .iter()
            .filter(|c| c.table_id == table.id && c.archived_at.is_none())
        {
            if !col.field_type.has_physical_column() {
                continue;
            }
            let phys_q = quote_ident(&col.physical_name);
            let disp_q = quote_ident(col.display_name.as_str());

            let expr = match col.field_type {
                FieldType::Decimal => {
                    let divisor = pow10_f64(col.type_config.decimal_scale);
                    format!("CAST({phys_q} AS REAL) / {divisor:.1} AS {disp_q}")
                }
                FieldType::Formula => {
                    if let Some(fcfg) = &col.type_config.formula
                        && !fcfg.volatile
                        && fcfg.result_type == skra_model::FormulaResultType::Decimal
                    {
                        let divisor = pow10_f64(fcfg.decimal_scale);
                        format!("CAST({phys_q} AS REAL) / {divisor:.1} AS {disp_q}")
                    } else {
                        format!("{phys_q} AS {disp_q}")
                    }
                }
                FieldType::Relation1ToN => {
                    format!(
                        "CASE WHEN {phys_q} IS NOT NULL THEN lower(hex({phys_q})) END AS {disp_q}"
                    )
                }
                _ => format!("{phys_q} AS {disp_q}"),
            };
            select_exprs.push(expr);
        }

        let view_q = quote_ident(table.display_name.as_str());
        let phys_table_q = quote_ident(&table.physical_name);
        let sql = format!(
            "CREATE VIEW {view_q} AS SELECT {} FROM {phys_table_q} WHERE _deleted_at IS NULL;",
            select_exprs.join(", ")
        );
        conn.execute_batch(&sql)?;
    }

    Ok(())
}

const fn pow10_f64(scale: u8) -> f64 {
    match scale {
        0 => 1.0,
        1 => 10.0,
        2 => 100.0,
        3 => 1_000.0,
        4 => 10_000.0,
        5 => 100_000.0,
        _ => 1_000_000.0,
    }
}
