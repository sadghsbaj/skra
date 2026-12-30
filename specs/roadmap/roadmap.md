# Skra Roadmap

- **Stand:** 2026-12-30
- **Basis:** [ADR-0001](../adrs/0001-stack-monorepo-and-rendering.md) bis [ADR-0006](../adrs/0006-desktop-client-gpui-and-spike.md), Architektur-Specs `01`–`10` & [Marktstudie](../research/00-synthesis.md)

Diese Roadmap gliedert den Aufbau von Skra in sauber testbare, aufeinander aufbauende Milestones. Jeder Milestone schließt mit grünen Quality-Gates (`cargo tier2`, ab M1 zusätzlich Benchmarks/Property-Tests und schrittweise `cargo-mutants`/`cargo-fuzz`) ab.

---

## M0 — Fundament, Architektur & Basis-Scaffold *(Abgeschlossen)*
- Monorepo-Workspace (`crates/skra-*`, `xtask/`, `schemas/`, `apps/`, `specs/`), Apache-2.0, `README.md`, `AGENTS.md`.
- Tiered Checks (`cargo tier1` / `tier2` / `tier3`), Supply-Chain-Policy (`deny.toml`), CI-Workflow.
- Architektur-ADRs (`0001`–`0005`) und 5-Winkel-Marktstudie (`specs/research/`).

---

## M1 — Storage-Kern, Datenmodell & Atomare Migrationen *(Abgeschlossen)*
**Crates:** `skra-model`, `skra-storage`, `skra-cli`
- Ordner-Bundle-Verwaltung (`manifest.json`, `data.sqlite`, `blobs/<2-char>/<blake3>` inkl. Crash-sicherem Temp+Rename & Inline-Tier `< 64 KB`).
- `rusqlite` (`bundled`) mit verpflichtenden PRAGMAs (`application_id`, `user_version`, WAL, `foreign_keys = ON`, `quick_check`/`integrity_check`).
- Vollständiger System-Katalog (`_skra_meta`, `_skra_tables`, `_skra_columns`, `_skra_relations`, `_skra_blobs`, `_skra_cell_issues`, `_skra_migrations`).
- Semantisches Typensystem inkl. exaktem `Decimal`, UUIDv7, `api_name`, Soft-Delete, Soft-/Hard-Constraints und Quarantäne (`_skra_cell_issues`).
- Physische Nutzertabellen (`t_<id>`, `c_<id>`) + automatisch gepflegte lesbare SQLite-`VIEW`s.
- Transaktionale `SchemaOp`-Engine: atomarer 12-Schritte-Table-Rebuild, `SAVEPOINT`-Dry-Run mit Impact-Report, automatisches Pre-Migration-Backup (SQLite Online-Backup-API).
- Einheitlicher **Command-Layer** mit Undo/Redo-Basis.
- **Verifikation:** Hohe Unit-/Integrationstest-Abdeckung, Property-Tests (`proptest`) auf Migrations-/Invarianten-Korrektheit, erste `cargo-fuzz`-Targets und Criterion-Benchmarks.

---

## M2 — Query-Engine, Relationen, Suche & Import/Export *(Abgeschlossen)*
**Crates:** `skra-query`, `skra-storage`, `skra-cli`
- Keyset-paginierte Viewport-Queries (O(log N) bei 100k+ Zeilen) + `sqlite3_progress_handler`-Cancellation.
- Filter-Builder (verschachtelte `AND`/`OR`-Gruppen, Relation-Filter, relative Daten), Mehrfach-Sortierung, Gruppierung & Summary-Views (`GROUP BY`).
- 1:N-, N:M- und Kompositions-Relationen, Lookups, Rollups (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`), dynamisch gefilterte Auswahlfelder.
- Globale FTS5-Volltextsuche (< 50 ms), „Query by Form“-Suchmodell sowie deterministischer **Smart-Date- & Quick-Filter-Parser** (`de` / `en`).
- Erstklassiger Import/Export: CSV/Excel/JSON-Import mit Encoding-/Delimiter-Erkennung, Null-Führende-Ziffern-Schutz, gespeicherten **Import-Profilen mit Upsert** & FK-Auflösung; Export als `.skra`-ZIP-Archiv, flache `.sqlite`, CSV (inkl. Formula-Injection-Schutz), `.xlsx` und Git-fähiger Schema-/App-Text-Dump.

---

## M3 — Sandboxed JavaScript, Formel-DAG, `.d.ts`-Codegen & Sync-Kern *(Abgeschlossen)*
**Crates:** `skra-script`, `skra-query`, `skra-cli`
- Einbindung von **QuickJS-ng (`rquickjs`)** hinter `ScriptRuntime`-Trait inkl. Bytecode-Precompilation, Context-Pool und harten Memory-/Stack-/Timeout-Limits (Default-Deny-Sandbox).
- Inkrementeller **Formel-DAG** mit Zyklenerkennung beim Speichern, materialisierten Cache-Spalten (null JS beim Scrollen), Markierung volatiler Formeln (`now()`, `today()`) und **Trigger-Formeln** (schreibend in editierbare Zellen).
- Action-Skripte & Trigger (`onCreate`, `onUpdate`, `onDelete`) gekapselt in SQLite-Transaktionen mit Re-Entrancy-Limit; Stacktraces, Trace-Timeline, Dry-Run-Test und eingebauter **Formula-Timer / Profiler**.
- Deterministische **`.d.ts`-Generierung** aus dem Katalog (inkl. Select-Literal-Unions und typisierter Relationen) + `skra schema types`.
- **Android-NDK-Gate:** CI-Cross-Compile-Prüfung des gesamten Rust-Cores (inkl. `rusqlite` + `rquickjs`) gegen `aarch64-linux-android` und `x86_64-linux-android`.

---

## M4 — Shared Contracts, Render-IR, Vektor-Charts & UniFFI-Grenze *(Abgeschlossen)*
**Crates & Verträge:** `schemas/`, `skra-model`, `skra-query`, `skra-render`, `skra-ffi`, `xtask/`
- Gemeinsame `schemas/tokens/` (M3-Expressive Farbrollen, Spacing, Radii, Typografie, Spatial-/Effects-Motion-Springs) + Codegen-Tasks in `xtask/` (für Kotlin & CSS Custom Properties).
- Deklarative JSON-Schemas (`schemas/views/`) für Liste, Tabelle, Custom-Formular (inkl. Untertabellen & Buttons), Kanban, Kalender, Galerie, Dashboards & **Widget-Linking („Select By“)**.
- Rust **Render-IR** inkl. locale-bewusster Formatierung (`en` / `de`), 12-Spalten-Grid-Reflow- & Kollisions-Mathematik sowie **Vektor-Szene für Charts** (Bar, Line/Area, Donut/Pie, Scatter, Sparkline).
- Grobgranulare **UniFFI-Fassade** (`skra-ffi`, nativer JNI-Backend-Pfad, synchrone UniFFI-Aufrufe auf Android via `Dispatchers.IO` ausgeführt + kooperatives `FfiCancelToken`) inkl. typisierter i18n-Error-Codes.

---

## M4b — Unified Action Bus, Engine Format v6 & API-Parität *(Abgeschlossen)*
**Crates:** `skra-model`, `skra-storage`, `skra-action`, `skra-cli`, `xtask`
- Engine Format v6: `api_name` für Views/Dashboards/Import-Profile, gerätelokales `_skra_idempotency` & `_skra_audit_log`, `caller_kind`/`caller_id` auf `_skra_undo_log`, strikt monotones `_updated_at`, einheitliche `change_seq`/`revision` + `#[serde(deny_unknown_fields)]` auf Input-DTOs.
- `crates/skra-action`: Erschöpfende `ActionId`/`ActionMeta`-Registry (Compile-Time-Parität über UI, KI/BYOK, CLI, IPC, MCP, HTTP, Android), `CatalogResolver` (`api_name` + UUIDv7), `CallerContext` + 4-Stufen-Risiko/Scope-Durchsetzung, universelles `dry_run: true` (`SAVEPOINT`), `record.upsert`, Blast-Radius-Circuit-Breaker, Shared-Rust Command-Palette-Ranking.
- `cargo xtask codegen-schemas --check` in `tier1` (`schemars` aus `skra-ffi` ausgeschlossen) + `check-api-compat` in `tier2` + CI-Alignment auf Android NDK r30 LTS.

---

## M5 — Erster Client: Native Desktop-App (GPUI + `gpui-kit` — Windows, Linux, macOS)
*(Gemäß [ADR-0006](../adrs/0006-desktop-client-gpui-and-spike.md) — Tauri v2 nach lokalen Benchmarks ersetzt durch 100 % nativen GPU-Desktop-Client direkt gegen die Rust-Crates.)*
**App & Crates:** `apps/desktop/`, `crates/skra-ipc`
- GPUI `0.3.x` + `gpui-kit` `1.2.x` + `mold`-Linker + Headless-Lavapipe-PNG-Visual-Tests (`skra-desktop-preview`).
- Shell & Record Editing gemäß [09-shell-and-macro-layout.md](../architecture/09-shell-and-macro-layout.md), [10-record-editing.md](../architecture/10-record-editing.md) & [07-client-design-system-and-preferences.md](../architecture/07-client-design-system-and-preferences.md): Neutral-Inverted-OKLCH-Tokens (Standard + High Contrast), Squircle-Geometrie, 1 DB pro Fenster (Multi-Window), konfigurierbare Titlebar (`Integrated` | `Native` | `Borderless` mit Tiling-WM-Auto-Erkennung), komplett einfahrbare & anpassbare Sidebar, optionale OS-Vibrancy/Mica, anpassbare Statusleiste, App-Skalierung, Custom Fonts, Cubic-Bezier + gezielte Springs.
- Shared-Rust `Ctrl+K` Command Palette, 100k-Zeilen virtualisierte Tabellen, `Daten ↔ Struktur`-Wechsel, direkte GPU-`canvas()`-Charts aus `skra-render`, Drag-&-Drop Dashboard-Grid, 3-stufiges Lösch-Muster (Soft-Delete/Undo-Toast, Inline-Morph, Hold-to-Delete).
- `crates/skra-ipc` (UDS `0600` / Windows Named Pipe + `File::try_lock()` + `BundleIdentity`), `skra` CLI (JSON/NDJSON/`watch`/POSIX-Exit-Codes), Read-Only-Default MCP `stdio`, natives Desktop-Approval-Sheet & Activity-Timeline, opt-in Local HTTP (`127.0.0.1`).

---

## M6 — Zweiter Client: Native Android-App (Kotlin + Jetpack Compose + Material 3 Expressive)
**App:** `apps/android/`
- Native Kotlin + Jetpack Compose + Material 3 Expressive (`material3` + `material3-adaptive`), **Jetpack Navigation 3** (`androidx.navigation3`), **`haze`** (dezentes Frosted Chrome mit Solid-Fallback), **`androidx.datastore:datastore-preferences`**, **`coil3`**, explizites manuelles DI (`AppContainer`, kein Hilt-Overhead), **Lucide**-Icons & **Squircle**-Formen, gegen `skra-ffi` (NDK r30 LTS, 16-KB-Page-Size).
- Adaptive Shell (`NavigationSuiteScaffold`, `movableContentOf`, `ListDetail`/`SupportingPane`) für Smartphones (Bottom-Bar, gezielter FAB, Bottom-Sheets), Tablets (Galaxy Tab S9 FE / S Pen / DeX) und Android-Desktops (Googlebook `desktop_api37`, `captionBar`, Multi-Instance, `PRECISE_POINTER`, volle Keyboard-Shortcuts inkl. `Ctrl+K` Command Palette).
- Volle Schema-, Formel-, View- und Dashboard-Bearbeitung offline auf dem Gerät (keine Companion-Degradierung), Neutral-Inverted-Default + Material You Opt-in, Custom-Font-Import (`.ttf`/`.otf`), App-Skalierung.
- Zero-Permission Photo Picker & SAF, Share-Sheet-Intake (`ShareCaptureActivity`), Read-Only-Deep-Links, opt-in Tasker/MacroDroid-Automation (Android Keystore Secret).
- **CLI-Workflow & Performance-Gate:** `android preview render :app --daemon` (Headless-Compose-PNG-Loop), Baseline Profiles + R8 Full Mode + Macrobenchmark (< 500 ms Kaltstart, 60/120 fps).

---

## M7 — Multi-Device-Sync & Post-Quantum-E2EE *(Core in M3 vorgezogen; Cloud-Adapter & Client-UI in M7)*
**Crates:** `skra-sync`, `skra-storage`, Android (`WorkManager`), Desktop
- Zellenbasiertes HLC-OpLog (`_skra_oplog`) + Konflikt-Historie (`_skra_conflicts`) + Konflikt-Center-UI (1-Klick-Wiederherstellung, Update-vs.-Delete-Markierung).
- Versionierter E2EE-Envelope (`XChaCha20-Poly1305`, `BLAKE3`, `Argon2id`-Recovery-Key), QR-Code-/Copy-Code-Pairing und alle **4 Sync-Schutzschilde** (unabhängige Auto-Snapshots, Massenlöschungs-Fail-Safe, defensive Delta-Validierung + Start-Fresh-Schutz, aktive Cloud-Ordner-Warnung).
- Transport-Adapter (`SyncBackend`):
  1. Lokaler Sync-Ordner (100 % Syncthing-/rsync-sicher)
  2. WebDAV / Nextcloud & S3-kompatibel
  3. LAN-/WLAN-Direktsync (`mdns-sd` + `rustls` TLS 1.3 `X25519MLKEM768`)
- Lazy/On-Demand Blob-Sync für Smartphones mit begrenztem Speicher + Compaction/Checkpoints.
- **Verifikation:** Umfangreiche Chaos-/Property-Tests (beliebige Paket-Reihenfolge, Duplikate, Netzabbrüche, Clock-Skew, Konvergenz-Beweise).

---

## M8 — Typst-Reports, AI-Schnittstellen & Feinschliff
- **Zweischichtige Typst-Engine (in Rust):** Kuratierte, visuell konfigurierbare Vorlagen (DIN-5008-Rechnung/Angebot inkl. PDF/A-3 **ZUGFeRD / Factur-X**, Avery/Zweckform/Thermodruck-Etiketten mit Start-Offset, gruppierte Listen) + direkter `.typ`-Editor mit Live-Preview & Stapel-Generierung.
- **Freiwillige AI-Schnittstellen (Zero-AI-by-Default):** Read-Only-Default-MCP-Server (Desktop) mit typisierten Schreib-Tools (Dry-Run-Diff + Human-in-the-Loop) und optionales BYOK (inkl. lokaler OpenAI-kompatibler Endpunkte) für Schema/Formel/Template-Generierung & Batch-Extraktion.
- **Optionale Erweiterungen (Post-1.0 / Future):**
  - **Wear OS Companion-App (fokussiert, ohne eigenen Rust-Core auf der Uhr):** Angepinnte KPI-Tiles, Zifferblatt-Complications und 1-Tap Quick-Capture (Zähler, Checkbox, kurze Sprachnotiz) über Googles Wearable Data Layer API (`WearableListenerService` weckt die Android-App im Hintergrund auf und ruft gezielt `skra-action` auf).
  - Reaktive Datenbank-/Tabellen-Konstanten (zentrale Parameter im Formel-DAG, z. B. MwSt.-Sätze), Offline Barcode-/QR-Scan auf Android (CameraX + ZXing), optionale lokale Verschlüsselung at-rest (SQLCipher-Evaluierung), Community-Template-Export/-Import, weitere Cloud-Adapter (Google Drive, Dropbox) und perspektivisch visueller Banded-Report-Designer.
