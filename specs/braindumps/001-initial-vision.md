# Braindump 001 – Initiale Vision & Anforderungen

- **Datum:** 2026-12-28
- **Status:** Abgeschlossen → überführt in [ADR-0001](../adrs/0001-stack-monorepo-and-rendering.md)
- **Projektname:** **Skra** (Apache-2.0)

---

## 1. Motivation & Grundidee

Eine moderne, **lokale, relationale Datenbank-App** (inspiriert von Konzepten wie Ninox, aber bewusst anders gedacht):

- **Kein Cloud-Zwang:** Komplett lokal nutzbar. Keine klassische Web-App zum Start.
- **Kein Vendor-Lock-in (Anti-Apple-Philosophie):** Nutzer besitzen ihre Daten vollständig und können jederzeit sauber exportieren (SQLite, Excel, CSV, ggf. Reports/PDF).
- **Open Source:** Startet komplett als Open-Source-Projekt (Public Repository). Monetarisierung ist aktuell kein Ziel (ohne es kategorisch für alle Ewigkeit auszuschließen).
- **Qualität & Performance:** Extrem performant, absolut datensicher (Datenverlust oder stille Datenkorruption sind ein absolutes No-Go).

---

## 2. Zielplattformen & Prioritäten

1. **Android (Primärfokus — Ökosystem stärken):**
   - **Native App** in **Kotlin** mit **Material 3 Expressive** (flüssige Animationen, dynamisches Farbschema / Material You, Systemschriftart, minimal nötige Berechtigungen).
   - Alle Geräteklassen: günstige bis High-End-Smartphones (klein & groß), **Tablets** (Ideal-Formfaktor) sowie künftige **Android-basierte Laptops / Desktop-Formfaktoren**.
2. **Desktop (Tauri — kein Electron):**
   - Cross-Plattform über **Tauri**:
     - Priorität: **Windows** und **Linux**
     - Sekundär: **macOS** (mitliefern, sofern über Tauri sauber machbar, kein hoher Sonderaufwand).
   - Bewusstsein vorhanden, dass Tauri je nach OS die native WebView/Rendering-Engine nutzt.
3. **Explizit nicht im Fokus (vorerst):**
   - iOS / iPadOS (iPhone, iPad)
   - Klassische Cloud-/Web-Anwendung

---

## 3. Technischer Stack (Ideenstand)

### 3.1 Gemeinsamer Kern (Rust + SQLite)
- **Rust (Memory-Safe):** Ein gemeinsamer, hochperformanter, sauber getesteter Core für Android (nativ eingebunden) und Desktop (Tauri).
- **SQLite:** Lokale Speicher-Engine mit sauberen Schemata, deterministischen Migrationen, maximaler Datenintegrität und Benchmarks.

### 3.2 Scripting-Sprache (JavaScript statt proprietärer DSL)
- Keine proprietäre Skriptsprache wie Ninox-Skript — stattdessen **JavaScript** (Kernsprache + eigene App-API/Library, keine Web-APIs).
- **Hauptvorteil:** Sowohl Entwickler als auch externe/integrierte KI-Agenten beherrschen Standard-JavaScript hervorragend.
- **Pragmatische Engine-Entscheidung:** Zuerst **QuickJS-ng (`rquickjs`)** im Rust-Core (und ggf. `boa_engine` als Pure-Rust-Vergleich) auf Performance, Flexibilität, Sandboxing und Android-Cross-Compilation prüfen. Nur falls bestehende Engines zu unflexibel, langsam oder nervig einzubinden wären, käme ein eigenes JS-Subset überhaupt in Frage.

### 3.3 UI, Dashboards & Ansichten
- **UX-Anspruch:** Übersichtliche Oberfläche, viel **Progressive Disclosure**, dennoch extrem mächtig.
- **Android Material 3 Expressive:** Seit **Compose Material 3 1.5.0** (Nov 2026) sind die M3-Expressive-APIs stabil — wir bauen direkt auf aktuellem stabilem Jetpack Compose + M3 Expressive.
- **Interaktion:**
  - Drag & Drop (auch touch-optimiert auf Smartphones/Tablets).
  - Virtualisierte Tabellen für hohe Performance bei großen Datenmengen.
  - Ansichten/Dashboards komplett zusammenklickbar (niemand muss Code schreiben).
- **Repräsentation von Dashboards/Ansichten (Richtung geklärt):**
  - **Kein** HTML/CSS-Rendering für interaktive native Dashboards — stattdessen ein schlankes, strikt typisiertes **deklaratives JSON-Komponentenschema**, das sowohl Android (Compose/M3) als auch Desktop (Tauri) nativ rendern und das KI-Agenten sauber generieren können.
  - Für **Druckansichten / PDF-Reports** bleibt ein separates Dokument-Format (z. B. **Typst** in Rust oder HTML→PDF) eine Option.
- **Offene Strukturfrage:** Wie werden Datenbanken organisiert? (Workspaces, Ordner, Tabellen, Pages, Dashboards, Views?)

### 3.4 Multi-Device-Synchronisierung (ohne Cloud-Zwang)
- Synchronisierung zwischen Android (Handy/Tablet) und Desktop (Linux/Windows/macOS) ist **essenziell** — Datenverlust oder kaputtes Merging beim Sync wäre ein Dealbreaker.
- **Transport-unabhängiger Sync-Kern (Rust):** Operation Log + Hybrid Logical Clocks (HLC) + deterministisches Merging auf Zellenebene (CRDT/LWW + Konflikt-Historie, keine stillen Löschungen).
- **Zwei geplante Sync-Wege (kein Server-Zwang):**
  1. **Lokales Netzwerk (LAN/WLAN P2P):** Apps finden sich im selben WLAN automatisch (mDNS/DNS-SD), pairen sich sicher (z. B. QR-Code + E2E-Verschlüsselung) und synchronisieren Deltas direkt ohne Server.
  2. **Bring-Your-Own-Cloud / Storage-Konnektoren:** Optionale, austauschbare Adapter für nutzereigene Speicher (WebDAV/Nextcloud, S3, Google Drive, Dropbox, lokaler Sync-Ordner/Syncthing etc.).

### 3.5 Rust ↔ Android Integration (Recherche-Stand Ende 2026)
- Rust läuft über den Android NDK komplett **nativ** als `.so` (`arm64-v8a`, `x86_64`), aber da Jetpack Compose in ART/Kotlin läuft, existiert die **FFI-Grenze** technisch weiterhin.
- Das Tooling ist stark gereift: **UniFFI** (Proc-Macros, Async ↔ Kotlin Coroutines, nativer **JNI-Backend-Pfad** ohne JNA-Overhead) und **Gobley** für nahtlose Gradle-Integration.
- **Architekturregel:** FFI-Grenze grobgranular halten (gebatchte/gefensterte Queries & High-Level-Commands statt Aufrufen pro Zelle).

---

## 4. KI-Zeitalter von Anfang an mitdenken

- **Kein „lokaler KI-Bullshit“ eingebaut:** Keine mittelmäßigen On-Device-LLMs bündeln.
- **Stattdessen AI-Native Architektur:**
  - Saubere, strukturierte Schnittstellen von Tag 1, über die KI-Agenten (extern oder später integriert) sicher mit der Datenbank, Schemata, Abfragen und Ansichten arbeiten können.
  - Optional später: **Bring-Your-Own-API-Key (BYOK)** — flexibel genug, dass Nutzer theoretisch irgendwann auch eigene/lokale Endpunkte anbinden können, wenn die Qualität stimmt.
  - Verwendung von Standard-Sprachen/Formaten, damit Nutzer auch einfach mit externen Chatbots arbeiten können.

---

## 5. Engineering, Qualität, Git & Security

- **Orchestrierung & Subagenten:** Der Orchestrator entscheidet autonom, wann und wie viele Subagenten (auch parallel / in Git Worktrees) sinnvoll sind.
- **Git-Hygiene:**
  - Sauberes Git-Setup, öffentliche Erstellung über `gh` möglich.
  - **Signierte Commits** (SSH-Signing bereits global konfiguriert).
  - Branches, Worktrees, Reviews vor dem Push.
- **Supply-Chain-Security:** Bewusster Umgang mit Dependencies, Pinning, Audits und saubere CI-Absicherung.
- **Qualität & Testing mit schnellen Feedback-Loops:**
  - **Sehr viele Tests & hohe, sinnvolle Coverage** (kein sinnloses Coverage-Farming, aber rigorose Absicherung aller kritischen Pfade).
  - Expliziter Fokus auf **Mutation-Tests (`cargo-mutants`)**, **Fuzzing (`cargo-fuzz`)**, Property-Tests, Integrationstests, Benchmarks, striktes Linting & Formatierung.
  - **Schichtenmodell (Tiered Execution):** Schnelle Feedback-Loops im Alltag (nur relevante schnelle Tests pro kleinem Feature), tiefgehende Suites (Mutation, Fuzzing, volle Cross-Platform-Builds) in höheren Schichten / CI.
- **Dokumentationskultur:** `specs/`, ADRs, Roadmap mit Milestones, `plans/`.
- **Skalierbarkeit:** Architektur sauber und flexibel genug planen, dass sie langfristig mitwachsen kann, ohne sich jetzt in verfrühten Details zu verlieren.

---

## 6. Offene Diskussionspunkte (vor/für Scaffold & erste ADRs)

1. **Projektname / Arbeitstitel & Open-Source-Lizenz:** Name für Repo/Crate/Package-ID (z. B. `org.<name>...`) und Lizenz (Apache-2.0, MIT, AGPLv3?).
2. **Repo-Layout & Scaffold:** Monorepo (`crates/`, `apps/android/`, `apps/desktop/`, `specs/`) vs. getrennte Repos — inklusive Desktop-Frontend-Framework für Tauri (z. B. Svelte, Solid, React/TypeScript).
3. **SQLite-Datenmodell & Sync-Fundament (ADR-001/002):** Physische SQLite-Tabellen + Metadaten-Katalog + UUIDv7 + OpLog/HLC-Vorbereitung.
4. **JS-Runtime-Benchmark/Evaluation:** QuickJS-ng (`rquickjs`) vs. `boa_engine` (kurzer Prototyp/Spike im Core vor finaler Festlegung).
5. **Produkt-Mental-Model:** Datenbank-Dateien (wie Obsidian-Vaults / Ninox-DBs) vs. zentraler Workspace mit Ordnern.
