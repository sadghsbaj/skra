# Plan 0001: Basis-Scaffold für Skra

- **Status:** Abgeschlossen
- **Datum:** 2026-12-28
- **Basis:** [ADR-0001](../adrs/0001-stack-monorepo-and-rendering.md)

## Ziel

Ein sauberes, minimal-schlankes, sofort bau- und testbares **Grundgerüst** für **Skra** (ohne vorzeitige Hello-World-Android/Tauri-Apps), mit:
- Rust-Workspace (`crates/skra-*` + `xtask/`) mit strikten Workspace-Lints & Edition 2024
- Geteilter Vertrags- & Platzhalterstruktur (`schemas/`, `apps/`)
- Supply-Chain-, Formatierungs- und Test-Konfiguration (`deny.toml`, `rustfmt.toml`, `.config/nextest.toml`, `rust-toolchain.toml`)
- Tiered-CI-Workflow-Grundgerüst (`.github/workflows/ci.yml`)
- Apache-2.0 `LICENSE`, `README.md`, `.gitignore`
- Initialisiertem Git-Repository mit **SSH-signiertem** Initial-Commit

## Schritte

1. **Workspace & Crates anlegen:**
   - Root `Cargo.toml` (Edition 2024, `resolver = "3"`, strikte `[workspace.lints]`, `default-members`)
   - Minimale Crate-Skelette mit klaren Modulverträgen und ersten Rauch-/Invarianten-Tests:
     - `crates/skra-model`
     - `crates/skra-storage`
     - `crates/skra-query`
     - `crates/skra-script`
     - `crates/skra-sync`
     - `crates/skra-ffi`
     - `crates/skra-cli`
   - `xtask/` mit Subcommands `tier1`, `tier2`, `tier3` (nutzt `cargo-nextest` automatisch wenn installiert, sonst Fallback auf `cargo test`).
2. **Struktur & Konfiguration anlegen:**
   - `LICENSE` (Apache-2.0), `README.md`, `.gitignore`, `.editorconfig`
   - `rust-toolchain.toml`, `rustfmt.toml`, `deny.toml`, `.config/nextest.toml`
   - `schemas/README.md`, `apps/README.md`
   - `.github/workflows/ci.yml` (Tier 1 & Tier 2 Checks, minimale Permissions)
3. **Verifikation:**
   - `cargo run -p xtask -- tier1` muss vollständig grün durchlaufen (Formatting, Clippy `-D warnings`, alle Tests).
4. **Git-Setup:**
   - `git init -b main`
   - Sauberer, SSH-signierter Initial-Commit (verifiziert via `git log --show-signature -1`).
   - *(Hinweis: Öffentliches GitHub-Repo via `gh` erstellen wir erst nach explizitem Go zum Namen `Skra` & Push.)*
