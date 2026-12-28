# Specs & Projekt-Dokumentation

Dieser Ordner ist die zentrale **Single Source of Truth** für Vision, Architekturentscheidungen, Spezifikationen und Pläne dieses Projekts.

## Ordnerstruktur (geplant)

Unterordner werden jeweils erst angelegt, sobald wir in der entsprechenden Phase sind — kein unnötiger Boilerplate vorab:

```text
specs/
├── README.md              # Diese Übersicht & Arbeitsweise
├── braindumps/            # Ungefilterte Ideen, Visionen & Diskussionsgrundlagen
│   └── 001-initial-vision.md
├── adrs/                  # Architecture Decision Records (warum wir X statt Y gewählt haben)
├── architecture/          # Technische System-, Datenmodell-, Security- & Schnittstellen-Specs
├── roadmap/               # Phasen & Milestones
└── plans/                 # Konkrete, ausführbare Umsetzungspläne pro Milestone/Feature
```

## Rollenverteilung & Arbeitsweise

- **Founder & Visionär (Colin):** Produktvision, Prioritäten, finale Entscheidungen bei Produkt- und Richtungsfragen.
- **Orchestrator & Architekt (AI):** Technische Gesamtverantwortung, Architektur, Code-Qualität, Git-Hygiene, Security, Test-Strategie und Koordination von Subagenten (inkl. paralleler Arbeit / Git Worktrees, wo sinnvoll).
- **Ehrliches Sparring:** Der Orchestrator nickt Ideen nicht blind ab, sondern weist aktiv auf versteckte Komplexität, Skalierungsfallen, Security-Risiken und bessere Alternativen hin.
- **Slow & Steady:** Erst sauber durchdenken, abwägen und festhalten — dann erst scaffolden und implementieren.

## Aktueller Stand

- **Projektname & Lizenz:** **Skra** (`Apache-2.0`) — festgehalten in [ADR-0001](adrs/0001-stack-monorepo-and-rendering.md).
- **Phase 1 – Basis-Scaffold:** Abgeschlossen gemäß [Plan 0001](plans/0001-base-scaffold.md) (`cargo tier2` grün, 0 Warnings).
- **Nächste Schritte:** ADR-0002 (SQLite-Datenmodell & Migrationen), ADR-0003 (Sync-OpLog & HLC), ADR-0004 (JS-Runtime-Spike mit QuickJS-ng), danach Roadmap & Milestone 1.
