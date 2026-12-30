# Skra Roadmap

- **Stand:** 2026-12-30
- **Basis:** [ADR-0001](../adrs/0001-stack-monorepo-and-rendering.md) bis [ADR-0005](../adrs/0005-views-reports-i18n-and-parsing.md) & [Marktstudie](../research/00-synthesis.md)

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

## M5 — Erster Client: Desktop-App (Tauri v2 — Windows, Linux, macOS)
*(Bewusst vor Android: schneller UI-/DevTools-/HMR-Iterationszyklus und sofortiges lokales Dogfooding gegen den fertigen Rust-Core. Android bleibt durch das NDK-Cross-Compile-Gate ab M3 sowie Render-IR/UniFFI ab M4 von Anfang an erstklassig abgesichert.)*
**App:** `apps/desktop/`
- Tauri v2 + `tauri-specta` v2 (gepinnte Versionen) gegen denselben Rust-Core.
- React 19 (React Compiler) + TypeScript, TanStack Table + TanStack Virtual, TanStack Query, Zustand v5 (Tabs, Split-Panes, Detail-Drawer, History), React Aria Components (`en` + `de`), Vanilla CSS Modules + generierte M3-Token-Variablen.
- `Ctrl+K` Command Palette (React Aria `Dialog` + `Autocomplete`), `motion/react` (mit gemeinsamen Spring-Tokens, `NumberFlow`, `Torph`, `prefers-reduced-motion`).
- Pointer-Event-DnD (`dnd-kit` für Listen/Spalten/Kanban + eigener Pointer-Events-/XState-v5-Controller für das 2D-Dashboard-Grid gegen die Rust-Reflow-Engine; OS-File-Drops via Tauri v2).
- Interne Dev-Gallery & Playwright-E2E-/Screenshot-Tests gegen die Render-IR.

---

## M6 — Zweiter Client: Native Android-App (Kotlin + Jetpack Compose + Material 3 Expressive)
**App:** `apps/android/`
- Native Kotlin + Jetpack Compose + Material 3 Expressive (`1.5+`, Dynamic Color, `MaterialTheme.motionScheme`, `SharedTransitionLayout`, `en` + `de` via `strings.xml`) direkt gegen die bereits verifizierte `skra-ffi`- & Render-IR-Schicht.
- Adaptive Architektur (`NavigationSuiteScaffold`, `ListDetailPaneScaffold`) für Smartphones (Listen-/Karten-Default + Formular-Bottom-Sheet + 1-Tap-Grid mit Sticky-Spalte & Predictive-Back-Schutz), Tablets (Master-Detail + Split-Screen-Resilienz) und Android-Laptops (Desktop Windowing, `captionBar`, Multi-Instance, Hover, Rechtsklick, volle Keyboard-Shortcuts).
- Volle Schema-, Formel-, View- und Dashboard-Bearbeitung offline auf dem Gerät (keine Companion-Degradierung).
- Zero-Permission Photo Picker & SAF (Import/Export/Backup), Glance-Widgets, App-Shortcuts, Share-Sheet-Intake (`ACTION_SEND`).
- **Performance- & Paritäts-Gate:** Baseline Profiles + R8 Full Mode + Macrobenchmark auf Budget-Hardware (< 500 ms Kaltstart, 60/120 fps) sowie **Cross-Platform Golden Visual Tests** (Android Roborazzi/Paparazzi vs. Desktop Playwright gegen dieselbe Render-IR).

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
- **Optionale Erweiterungen:** Offline Barcode-/QR-Scan auf Android (CameraX + ZXing), optionale lokale Verschlüsselung at-rest (SQLCipher-Evaluierung), Community-Template-Export/-Import, weitere Cloud-Adapter (Google Drive, Dropbox) und perspektivisch visueller Banded-Report-Designer.
