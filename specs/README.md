# Specs & Projekt-Dokumentation

Dieser Ordner ist die zentrale **Single Source of Truth** für Vision, Architekturentscheidungen, Spezifikationen und Pläne dieses Projekts.

## Ordnerstruktur (geplant)

Unterordner werden jeweils erst angelegt, sobald wir in der entsprechenden Phase sind — kein unnötiger Boilerplate vorab:

```text
specs/
├── README.md              # Diese Übersicht & Arbeitsweise
├── braindumps/            # Ungefilterte Ideen, Visionen & Diskussionsgrundlagen
│   └── 001-initial-vision.md
├── research/              # Markt-, Nutzer-, UX- & Wettbewerbsstudien
│   ├── 00-synthesis.md
│   ├── 01-ninox-filemaker-classics.md
│   ├── 02-modern-tables-and-oss.md
│   ├── 03-local-first-and-pkm.md
│   ├── 04-mobile-and-android-ux.md
│   └── 05-scripting-reports-sync-ai.md
├── adrs/                  # Architecture Decision Records (warum wir X statt Y gewählt haben)
│   ├── 0001-stack-monorepo-and-rendering.md
│   ├── 0002-sqlite-data-model-and-migrations.md
│   ├── 0003-sync-and-encryption.md
│   ├── 0004-scripting-formulas-and-mobile-efficiency.md
│   ├── 0005-views-reports-i18n-and-parsing.md
│   └── 0006-desktop-client-gpui-and-spike.md
├── architecture/          # Technische System-, Datenmodell-, Security- & Schnittstellen-Specs
│   ├── 01-storage-core.md
│   ├── 02-query-engine.md
│   ├── 03-scripting-and-formulas.md
│   ├── 04-sync-and-encryption.md
│   ├── 05-render-ir-contracts-and-ffi.md
│   ├── 06-desktop-gpui-patterns.md
│   ├── 07-client-design-system-and-preferences.md
│   ├── 08-automation-cli-ipc-and-mcp.md
│   ├── 09-shell-and-macro-layout.md
│   ├── 10-record-editing.md
│   └── 11-ui-components.md
├── roadmap/               # Phasen & Milestones
│   └── roadmap.md
├── reviews/               # Strukturierte Codebase-Reviews, Red-Team-Audits & Verifikations-Logs
│   ├── README.md
│   ├── TEMPLATE.md
│   └── 001-rust-core-m0-m3-full-audit.md
└── plans/                 # Konkrete, ausführbare Umsetzungspläne pro Milestone/Feature
    ├── 0001-base-scaffold.md
    ├── 0002-m1-storage-core.md
    ├── 0003-m2-query-engine.md
    ├── 0004-m2b-scripting-and-formulas.md
    ├── 0005-m3-sync-and-encryption.md
    ├── 0006-pre-m5-core-contracts-and-ffi.md
    └── 0007-m5-desktop-gpui-client.md
```

## Rollenverteilung & Arbeitsweise

- **Founder & Visionär (Colin):** Produktvision, Prioritäten, finale Entscheidungen bei Produkt- und Richtungsfragen.
- **Orchestrator & Architekt (AI):** Technische Gesamtverantwortung, Architektur, Code-Qualität, Git-Hygiene, Security, Test-Strategie und Koordination von Subagenten (inkl. paralleler Arbeit / Git Worktrees, wo sinnvoll).
- **Ehrliches Sparring:** Der Orchestrator nickt Ideen nicht blind ab, sondern weist aktiv auf versteckte Komplexität, Skalierungsfallen, Security-Risiken und bessere Alternativen hin.
- **Slow & Steady:** Erst sauber durchdenken, abwägen und festhalten — dann erst scaffolden und implementieren.

## Aktueller Stand

- **Projektname & Lizenz:** **Skra** (`Apache-2.0`) — [ADR-0001](adrs/0001-stack-monorepo-and-rendering.md).
- **Architektur-Fundament (ADRs abgeschlossen):**
  - [ADR-0001](adrs/0001-stack-monorepo-and-rendering.md) — Stack, Monorepo, Render-IR, Motion & Tiered Gates
  - [ADR-0002](adrs/0002-sqlite-data-model-and-migrations.md) — Ordner-Bundle, Tiered Blobs, SQLite-Schema & Migrationen
  - [ADR-0003](adrs/0003-sync-and-encryption.md) — Sync-OpLog, HLC, PQ-Verschlüsselung & 4 Schutzschilde
  - [ADR-0004](adrs/0004-scripting-formulas-and-mobile-efficiency.md) — QuickJS-ng, Sandbox, Formel-DAG, `.d.ts` & Mobile-Effizienz
  - [ADR-0005](adrs/0005-views-reports-i18n-and-parsing.md) — Views, Widget-Linking, Find Mode, Typst-Reports, i18n & AI-Grenzen
  - [ADR-0006](adrs/0006-desktop-client-gpui-and-spike.md) — Native Desktop Client mit GPUI + `gpui-kit` (`Accepted` nach bestandenem Go/No-Go-Spike)
- **Client-Design-System & Preferences:** [specs/architecture/07-client-design-system-and-preferences.md](architecture/07-client-design-system-and-preferences.md) (Neutral Inverted Default, High Contrast, Reduced Motion, Desktop/Touch Density, Frosted Glass & Android Nav3/Haze-Stack).
- **Programmatische Schnittstellen & Automation-Security:** [specs/architecture/08-automation-cli-ipc-and-mcp.md](architecture/08-automation-cli-ipc-and-mcp.md) (`skra-action` Unified Action Bus, Compile-Time/CI-Parität, Engine-v6-Idempotency & Audit-Log, Desktop-IPC-Multiplexer, MCP `stdio`, opt-in Local HTTP & Android Automation).
- **App Shell & Makro-Layout:** [specs/architecture/09-shell-and-macro-layout.md](architecture/09-shell-and-macro-layout.md) (Flächen-/Squircle-Optik, Titlebar-Modi inkl. Tiling-WM-Erkennung, anpassbare Sidebar, 5-Stufen-Responsive, 3-stufiges Lösch-Muster, Animationen).
- **Record Editing & Eingabe-Grammatik:** [specs/architecture/10-record-editing.md](architecture/10-record-editing.md) (Hybrid-Klick im Grid, Live-Inspector, Row Pinning, Inline-Rechenausdrücke mit Shift-freier Vorschau, Validate-on-Commit + Pulse-Effekt, OCC-Rebase, Untertabellen & Bulk-Editing).
- **Desktop UI-Komponenten-Referenz:** [specs/architecture/11-ui-components.md](architecture/11-ui-components.md) (abgenommene Primitives, API-Einstieg & strikte UX-Regeln; automatisch gegen Drift geprüft via `xtask desktop-check`).
- **Markt- & Nutzerstudie:** [specs/research/00-synthesis.md](research/00-synthesis.md) (5 Einzelstudien).
- **Roadmap:** [specs/roadmap/roadmap.md](roadmap/roadmap.md) (M0, **M1 Storage Core**, **M2 Query Engine & Import/Export**, **M3 QuickJS-ng Sandbox, Formel-DAG, `.d.ts` & Sync-Core**, sowie **M4 Shared Contracts, `skra-render` Render-IR/Charts, `skra-ffi` UniFFI & Android-NDK-Gate** umgesetzt → nächster Milestone: **M5 Desktop-App**).
