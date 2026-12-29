# ADR-0001: Projektname, Lizenz, Tech-Stack, Monorepo & Dashboard-Rendering

- **Status:** Accepted
- **Datum:** 2026-12-28
- **Entscheider:** Colin (Founder), Orchestrator (Architekt)

---

## Kontext

Wir bauen eine lokale, hochperformante, extrem datensichere relationale Datenbank-App (ohne Cloud-Zwang, Open Source, AI-Native von Tag 1) mit Fokus auf:
1. **Android** (nativ: Kotlin + Jetpack Compose + Material 3 Expressive — Smartphones, Tablets, Android-Laptops)
2. **Desktop** (Cross-Plattform: Windows, Linux, nachrangig macOS — ohne Electron)

Gesucht waren: ein unverwechselbarer Name, eine passende Open-Source-Lizenz, eine skalierbare Repository-Architektur sowie ein klares Konzept für konsistentes Dashboard-Rendering zwischen nativem Android und Desktop.

---

## Entscheidungen

### 1. Projektname: **Skra**
- Herkunft: Altnordisch / Isländisch *skrá* (Register, Datensatz, Chronik, Datei).
- Kurz, international eindeutig aussprech- und schreibbar, kollisionsfrei im DB-Ökosystem.
- Konventionen:
  - Arbeitsformat: Ordner-Bundle (`data.sqlite` + `blobs/` + `manifest.json`, Details in ADR-0002)
  - Portables Archiv-/Exportformat: `*.skra` (ZIP-Container)
  - CLI-Binary: `skra`
  - Rust-Crates: `skra-*`

### 2. Lizenz: **Apache-2.0**
- Permissiv, wirtschafts- und contributor-freundlich, inkl. explizitem Patentschutz — Standard im Rust- und Infrastruktur-Ökosystem.

### 3. Plattform- & Tech-Stack
- **Shared Core:** **Rust** (Edition 2024, Memory-Safe, `#![forbid(unsafe_code)]` in allen Pure-Rust-Core-Crates) + **SQLite via `rusqlite` (`bundled`)** (WAL-Modus, `PRAGMA foreign_keys = ON`, echte physische SQLite-Tabellen + Metadaten-Katalog, UUIDv7-IDs).
- **Android UI:** Native **Kotlin + Jetpack Compose + Material 3 Expressive** (stabil seit Compose Material 3 `1.5.0`), angebunden an den Rust-Core über **UniFFI** (bevorzugt nativer JNI-Backend-Pfad, grobgranulare gebatchte/gefensterte FFI-Grenze).
- **Desktop UI:** **Tauri v2** (Windows, Linux, macOS) — dünner UI-Client über demselben Rust-Core:
  - **IPC-Bridge:** `tauri-specta` v2 (gepinnte Versionen) für End-to-End-typsichere TypeScript-Bindings für Commands & Events.
  - **UI-Basis:** **React 19 + TypeScript** (mit React Compiler), **TanStack Table + TanStack Virtual**, **TanStack Query** (Read-Cache über Tauri IPC, invalidiert über Rust-Core-Events), **Zustand v5** (Client-UI- & Tab-/Split-Pane-Navigation-State inkl. History; kein React Router, kein `dockview-react` zum Start).
  - **Komponenten & Command Palette:** **React Aria Components** (inkl. `<Form>` mit Rust-Validierungsfehlern und eigener `Ctrl+K`-Command-Palette auf Basis von `Dialog` + `Autocomplete` + `ListBox` statt `cmdk`).
  - **Styling:** Ausschließlich **natives modernes CSS** (CSS Modules + `@layer` + Nesting + CSS Custom Properties aus `schemas/tokens/`) — kein Tailwind, kein Mix zweier Styling-Systeme.
  - **State-Machines & Verzicht auf unnötige Layer:** **Gezieltes XState v5** ausschließlich für komplexe UI-Interaktions-Automaten (Inline-Grid-Editor, Dashboard-Drag-and-Drop-Builder, Sync-Pairing-Flow). Kein Effect-TS, kein Zod (Typen über `tauri-specta`, Geschäftsvalidierung zentral in Rust), kein React Hook Form, kein Storybook (stattdessen kleine interne Dev-Gallery für Komponenten & Visual-Tests).
  - **Drag & Drop (Pointer-Events, kein natives HTML5-DnD wegen Linux-WebKitGTK/Wayland-Quirks):** `dnd-kit` für Listen/Spalten/Kanban/Sidebar + eigener Pointer-Events-/XState-Controller für das 2D-Dashboard-Grid (mit gemeinsamer Reflow-/Kollisionslogik im Rust-Core); OS-Datei-Drops über Tauri-v2-Events.
  - **Motion & Morphs:** `motion/react` (Spring-Physik + `layout`/`layoutId`-Morphs) auf Basis gemeinsamer Motion-Tokens aus `schemas/tokens/` (gespiegelt zu Android `MaterialTheme.motionScheme`: Spatial vs. Effects Springs), ergänzt durch `NumberFlow` (KPI-/Aggregations-Zahlen) und `Torph` (Status-/Text-Morphs) — strikt nur auf strukturellen UI-Elementen, niemals auf virtualisierten Tabellenzellen; `prefers-reduced-motion` verpflichtend.
- **Zukünftige Clients (nicht im aktuellen Scope, aber durch Architektur vorbereitet):** Durch den plattformagnostischen Rust-Core und UniFFI sind spätere native Clients (z. B. iOS/iPadOS via SwiftUI oder natives Windows) ohne Core-Umbau möglich.
- **Scripting:** Standard-**JavaScript** (keine proprietäre DSL), gekapselt hinter einem `ScriptRuntime`-Trait; primäre Evaluierung mit **QuickJS-ng (`rquickjs`)** inkl. strenger Memory-/Timeout-Sandbox und schema-generierten `.d.ts`-Typdefinitionen für Menschen & KI.
- **Sync-Fundament:** Transportunabhängiger Sync-Kern im Rust-Core (Operation Log + Hybrid Logical Clocks + zellenbasiertes CRDT-Merging + Konflikt-Historie), nutzbar sowohl über **LAN/WLAN-P2P (mDNS + E2E-Verschlüsselung)** als auch über **optionale BYO-Cloud-/Storage-Konnektoren** (WebDAV, S3, Nextcloud, lokaler Sync-Ordner etc.).
- **AI-Native Architektur:** Kein gebündeltes lokales LLM; stattdessen läuft jede Mutation über eine einheitliche **Command/Action-Schicht** im Core (für UI + Undo/Redo, JS-Skripte, CLI/MCP und später optionales BYOK mit Preview/Approval).

### 4. Repository-Struktur: Cargo-Workspace-Monorepo
```text
/
├── crates/
│   ├── skra-model/      # Domain-Typen, Schema-Definitionen, UUIDv7, HLC, Commands, Render-IR
│   ├── skra-storage/    # SQLite-Engine, Migrationen, WAL, Integrity-Checks, Import/Export
│   ├── skra-query/      # Query-Planer, Keyset-Pagination, Filter/Sort, Rollups, Aggregationen, FTS5
│   ├── skra-script/     # ScriptRuntime-Trait, JS-Sandbox (QuickJS-ng), Formel-DAG & .d.ts-Codegen
│   ├── skra-sync/       # OpLog, CRDT-Merge, Transport-Trait (LAN P2P / BYO Storage)
│   ├── skra-ffi/        # UniFFI-Adapter für Android (einzige FFI-Grenze)
│   └── skra-cli/        # CLI / Debug- & AI-Schnittstelle
├── xtask/               # Typsichere Repo-Automation (Tiered Checks, Codegen, Release)
├── schemas/             # Single Source of Truth für JSON-Schemas & Design-Tokens
├── apps/
│   ├── android/         # Native Kotlin/Compose App (folgt nach Core-Grundlagen)
│   └── desktop/         # Tauri v2 Desktop App (folgt nach Core-Grundlagen)
├── specs/               # braindumps/, adrs/, architecture/, roadmap/, plans/
└── .github/workflows/   # Tiered CI & Supply-Chain-Prüfungen
```
- **Strikte Einbahnstraße:** `skra-model` hat minimale Abhängigkeiten; kein Core-Crate darf jemals von Tauri, UniFFI oder UI-Frameworks abhängen.
- **Schnelle Builds:** `default-members` im Root-`Cargo.toml` enthält nur die schnellen Core-Crates (später exkl. Tauri), damit Alltagstests in Sekunden durchlaufen.

### 5. Konsistentes Dashboard-Rendering zwischen Android & Desktop
- **Kein HTML/CSS-Rendering für interaktive Dashboards.** Stattdessen ein strikt typisiertes **deklaratives JSON-Komponentenschema** (`schemas/`).
- **Render-IR im Rust-Core:** Rust löst Queries, Formeln, Aggregationen, Locale-Formatierung, bedingte Formatierung und das logische 12-Spalten-Grid (inkl. deterministischer Reflow-Regeln für schmale Bildschirme) vollständig auf. Beide Clients rendern exakt dieselbe Render-IR.
- **Gemeinsame Design- & Motion-Tokens (M3 Expressive):** Eine gemeinsame Token-Definition (Farbrollen, Abstände, Radien, Typografie sowie Spatial- & Effects-Spring-Parameter) mappt auf Android direkt auf natives Material 3 Expressive (`Dynamic Color`, `MaterialTheme.motionScheme`, `SharedTransitionLayout`) und auf Desktop auf identische CSS-Variablen + `motion/react`-Springs.
- **Charts als Vektor-Szene aus Rust:** Diagramme werden im Core als theming-fähige Vektor-Szene berechnet und auf Android (`Canvas`) und Desktop (`<svg>`) pixelgenau identisch gezeichnet.
- **Druck/PDF-Reports:** Separates Dokument-Format (Evaluierung **Typst** vs. HTML→PDF in eigenem ADR).

### 6. Qualitäts- & Test-Strategie (Tiered Gates)
- Hohe, sinnvolle Testabdeckung inklusive Property-Tests, **Mutation-Tests (`cargo-mutants`)**, **Fuzzing (`cargo-fuzz`)** und Benchmarks.
- **Tier 1 (Sekunden, lokal bei jedem Schritt):** `rustfmt --check`, `clippy --all-targets -- -D warnings`, schnelle Unit-Tests (`cargo nextest` / `cargo test`).
- **Tier 2 (PR / Pre-Push):** Integrationstests, Property-Tests, Supply-Chain-Checks (`cargo deny`, `cargo audit`), Doc-Tests.
- **Tier 3 (Nightly / gezielt):** Mutation-Testing (`cargo mutants`), Fuzzing (`cargo fuzz`), Benchmarks, Cross-Platform-Builds (Android / Desktop).

---

## Konsequenzen

- **Positiv:** Extrem schnelle inkrementelle Rust-Iteration, klare Modulgrenzen für parallele Entwicklung (auch mit Subagenten/Worktrees), null Geschäftslogik-Duplikation, deterministisches Cross-Platform-Rendering und Supply-Chain-Hygiene von Tag 1.
- **Trade-offs:** Erfordert Disziplin beim Pflegen der `schemas/`-Verträge und des Render-IR-Designs; zusätzliche Folge-ADRs nötig für SQLite-Tabellenlayout (ADR-0002), Sync-Protokoll (ADR-0003) und JS-Runtime-Evaluation (ADR-0004).
