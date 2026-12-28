# Skra

> Local-first, high-performance relational database & dashboard platform powered by Rust + SQLite — built for native Android (Material 3 Expressive) and cross-platform Desktop (Tauri).

*From Old Norse / Icelandic **skrá** — record, registry, catalog, file.*

## Core Principles

- **Local-first & zero lock-in:** Your databases live locally as standard SQLite-backed `.skra` files with first-class export (SQLite, CSV, Excel, reports).
- **Memory-safe Rust core:** Single source of truth for storage, migrations, queries, sandboxed JS scripting, CRDT sync, and dashboard Render-IR.
- **Native Android first:** Built for Kotlin + Jetpack Compose + Material 3 Expressive across phones, tablets, and Android laptops — plus Tauri v2 Desktop (Windows, Linux, macOS).
- **No forced cloud, seamless multi-device sync:** Transport-independent cell-level CRDT/HLC engine supporting automatic LAN P2P sync and bring-your-own storage connectors.
- **AI-native by design:** Clean command layer, standard JavaScript scripting with schema-generated `.d.ts` definitions, and strict declarative JSON view schemas (no bundled local LLM bloat).

## Repository Layout

```text
├── crates/
│   ├── skra-model/      # Domain types, UUIDv7 IDs, HLC timestamps, schema & Render-IR contracts
│   ├── skra-storage/    # SQLite engine, transactional migrations, integrity checks, export
│   ├── skra-query/      # Query planner, keyset pagination, formula dependency DAG
│   ├── skra-script/     # Sandboxed JS runtime abstraction
│   ├── skra-sync/       # Cell-level CRDT operation log & deterministic conflict resolution
│   ├── skra-ffi/        # Coarse-grained UniFFI facade for native Android
│   └── skra-cli/        # CLI & agentic automation entrypoint
├── xtask/               # Tiered verification & workspace automation runner
├── schemas/             # Shared JSON Schemas & M3 Expressive design tokens
├── apps/                # Native Android & Tauri Desktop clients (added in upcoming milestones)
└── specs/               # Architecture Decision Records (ADRs), specs, roadmap, and plans
```

## Quick Verification

```bash
# Tier 1: Fast local gate (rustfmt, clippy -D warnings, tests)
cargo tier1

# Tier 2: Pre-push gate (Tier 1 + doc-tests + cargo-deny/cargo-audit if installed)
cargo tier2

# CLI smoke check
cargo run -p skra-cli -- info
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
