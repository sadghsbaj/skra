//! Command-line interface for Skra (local diagnostics, scripting, and future AI/MCP bridge).

use skra_query::MAX_PAGE_SIZE;
use skra_script::ScriptLimits;
use skra_storage::{CATALOG_SCHEMA_VERSION, StoragePolicy};

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("info") => print_info(),
        Some("--version" | "-V") => println!("skra {}", env!("CARGO_PKG_VERSION")),
        _ => print_usage(),
    }
}

fn print_info() {
    let policy = StoragePolicy::default();
    let limits = ScriptLimits::default();
    println!("Skra v{}", env!("CARGO_PKG_VERSION"));
    println!("  catalog_schema_version : {}", CATALOG_SCHEMA_VERSION.0);
    println!("  wal_mode               : {}", policy.wal_mode);
    println!("  enforce_foreign_keys   : {}", policy.enforce_foreign_keys);
    println!("  max_page_size          : {MAX_PAGE_SIZE}");
    println!("  script_timeout_ms      : {}", limits.timeout_ms);
}

fn print_usage() {
    println!(
        "Skra v{} — local-first relational database engine",
        env!("CARGO_PKG_VERSION")
    );
    println!();
    println!("Usage:");
    println!("  skra info        Print engine configuration & invariants");
    println!("  skra --version   Print version");
}
