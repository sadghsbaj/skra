# Skra

Local-first relational database engine and application built with Rust and SQLite, targeting native Android (Kotlin, Jetpack Compose, Material 3 Expressive) and Desktop (Tauri).

From Old Norse / Icelandic *skrá* (record, registry, file).

## Goals

- Local SQLite-backed databases (`data.sqlite` + content-addressed blob storage), portable `.skra` archive export, and full data export (SQLite, CSV, Excel, reports).
- Shared memory-safe Rust core for storage, migrations, queries, sandboxed JavaScript scripting, sync, and view rendering IR.
- Native Android client (phones, tablets, Android laptops) and cross-platform Desktop client (Windows, Linux, macOS).
- Multi-device sync without mandatory cloud (LAN peer-to-peer and pluggable bring-your-own storage connectors).
- Clean command interfaces and standard formats (JavaScript, typed JSON schemas) suitable for both users and AI tooling.

## Layout

```text
crates/
  skra-model/     Domain types, UUIDv7 IDs, HLC timestamps, schema & Render-IR contracts
  skra-storage/   SQLite storage, migrations, integrity checks, import/export
  skra-query/     Query execution, keyset pagination, formula dependency DAG
  skra-script/    Sandboxed JS runtime abstraction
  skra-sync/      Cell-level CRDT operation log and conflict resolution
  skra-ffi/       Coarse-grained UniFFI boundary for Android
  skra-cli/       CLI and automation entrypoint
xtask/            Workspace verification runner (tier1, tier2, tier3)
schemas/          Shared JSON Schemas and design tokens
apps/             Client apps (Android, Desktop — added in later milestones)
specs/            ADRs, architecture specs, and implementation plans
```

## Development

```bash
cargo tier1                    # Format check, clippy (-D warnings), unit tests
cargo tier2                    # Tier 1 + doc-tests + cargo-deny/cargo-audit
cargo run -p skra-cli -- info  # CLI check
```

## License

Apache License 2.0. See [LICENSE](LICENSE).
