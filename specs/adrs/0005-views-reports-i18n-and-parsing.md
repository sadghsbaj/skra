# ADR-0005: Views, Dashboards, Render-IR, Suche, Typst-Reports, i18n & AI-Grenzen

- **Status:** Accepted
- **Datum:** 2026-12-29
- **Entscheider:** Colin (Founder), Orchestrator (Architekt)
- **Bezug:** [ADR-0001](0001-stack-monorepo-and-rendering.md), [ADR-0002](0002-sqlite-data-model-and-migrations.md), [ADR-0003](0003-sync-and-encryption.md), [ADR-0004](0004-scripting-formulas-and-mobile-efficiency.md), [Studien-Synthese](../research/00-synthesis.md)

---

## Kontext

Auf Basis der fünf Markt- und UX-Studien (`specs/research/`) legen wir verbindlich fest, wie Ansichten, Formulare, Dashboards, Suche/Filter-Parsing, Druck/PDF-Reports, Internationalisierung (i18n/l10n) und optionale KI-Schnittstellen über Android und Desktop konsistent zusammenspielen.

---

## Entscheidungen

### 1. Ansichten- & Formular-Modell (deklaratives JSON-Schema + Render-IR)
Alle Ansichten und Formulare sind streng vom physischen Datenmodell getrennt (vermeidet FileMaker-Graph-Bloat) und werden als strikt typisierte JSON-Definitionen (`schemas/views/`) in `_skra_views` / `_skra_dashboards` gespeichert.

- **Standard-Tabellen-Views (keine View-Paywalls):**
  1. **Liste / Karten (Smartphone-Default):** Dichte, scannbare Primäransicht auf Compact-Displays (< 600 dp); Bearbeitung über dediziertes Formular / Bottom Sheet.
  2. **Tabellen-Grid (Desktop-/Tablet-Default, 1-Tap auf Smartphone):** Virtualisiert über keyset-paginierte Rust-Windows; mehrstufige Gruppierung, Spalten-/Gruppen-Fußzeilen, eingefrorene Primärspalte, Excel-kompatibles Bereichs-Copy/Paste, sicheres Multi-Row-Bulk-Edit mit Vorschau & Undo.
  3. **Custom-Formulare (responsives Raster, kein Pixel-Canvas):** Sektionen, Tabs, Mehrspalten-Layout, bedingt sichtbare Felder, **eingebettete Kompositions-Untertabellen** (Ninox-Muster), **dynamisch gefilterte Auswahlfelder** (abhängige Dropdowns) und **Aktions-Buttons**.
  4. **Kanban-Board** (nach Select/Relation gruppiert, inkl. Spalten-Summen).
  5. **Kalender & Timeline/Gantt** (auf Datums-/Zeitraum-Feldern).
  6. **Galerie** (Cover-Thumbnails aus Inline-Blobs).
  7. **Summary-Views (`GROUP BY`):** Reaktive Aggregations-Tabellen direkt per SQLite-Pushdown (Grist-Konzept).

### 2. Dashboards, Widget-Linking & Cross-Platform-Parität
- **12-Spalten-Render-IR im Rust-Core:** Rust löst Queries, Formeln, Aggregationen, bedingte Formatierung, locale-bewusste Formatierung und deterministische Grid-Reflow-Regeln (12 → 4/2/1 Spalten für schmale Displays) zentral auf.
- **Widget-Linking („Select By“ wie Grist):** Widgets auf derselben Seite können deklarativ an die Auswahl eines Quell-Widgets gekoppelt werden (z. B. Klick auf Kunde in Liste A filtert Rechnungen in Tabelle B und Detail-Karte C) — echtes Master-Detail ohne Code.
- **Globale Dashboard-Filter:** Filter-Widgets (z. B. Zeitraum, Status, Kategorie) steuern verbundene Widgets gleichzeitig.
- **Vektor-Charts aus Rust:** Kerntypen (Bar, Line/Area, Donut/Pie, Scatter, Sparkline) werden im Rust-Core als theming-fähige Vektor-Szene (Koordinaten, Achsen, Labels, Hit-Test-Boxen, semantische M3-Farbrollen) berechnet und auf Android (`Canvas`) sowie Desktop (`<svg>`) identisch gerendert.
- **Gemeinsame Design- & Motion-Tokens (`schemas/tokens/`):** M3-Expressive-Farbrollen, Abstände, Radien, Typografie sowie Spatial- vs. Effects-Springs als Single Source of Truth.

### 3. Suche, „Query by Form“ & deterministischer Smart-Date-/Filter-Parser
- **Globale Blitzsuche (`Ctrl+K` / Android-Suche):** FTS5-Volltextsuche über die gesamte Datenbank (< 50 ms) plus direkter Sprung zu Tabellen, Views, Datensätzen und Commands.
- **Ad-hoc „Query by Form“ (inspiriert von FileMaker Find Mode):** Umschaltbarer Suchmodus direkt auf dem aktiven Formular/Grid mit Vergleichsoperatoren (`>500`, Datumsbereiche), Mehrfach-ODER-Bedingungen und Ausschließen — ohne gespeicherte Views zu verändern.
- **Deterministischer Smart-Date- & Quick-Filter-Parser (`skra-query`):**
  - **Smart-Date-/Duration-Input** (Todoist-Muster, z. B. `heute`, `morgen`, `+3d`, `nächster freitag`, `15.03.`, `next fri`, `in 2 weeks`) mit explizitem `Locale`-Kontext (`de` / `en`) und **verpflichtender Live-Vorschau als Chip** (`→ Fr, 02.01.2027`), damit niemals still ein falsches Datum gespeichert wird.
  - **Strukturierte Quick-Filter-Syntax:** z. B. `status:offen betrag>500 fällig:<heute+7d`.
  - **Bewusste Grenze:** Keine komplexe Freitext-Satz-NLP-Grammatik; für echte Freitext-Abfragen greift später optional BYOK-KI.

### 4. Zweischichtige Druck-, PDF- & Etiketten-Engine (Typst in Rust)
- **Engine:** Eingebettetes **Typst** (in-process in Rust) statt Headless-Browser/Print-CSS → deterministische Mehrseitigkeit in Millisekunden, wiederholte Tabellenköpfe, `keep-together`-Schutz gegen verwaiste Summenblöcke, native Vektor-Barcodes/QR-Codes und `#pdf.attach()` für **PDF/A-3 (ZUGFeRD / Factur-X)**.
- **Zwei Schichten (Lösung der Nicht-WYSIWYG-Hürde):**
  1. **Schicht 1 — Kuratierte, visuell konfigurierbare Vorlagen:** Standard-Templates für DIN-5008-Rechnung/Angebot/Lieferschein, **Etikettenbögen (Avery/Zweckform & Thermodrucker inkl. Start-Offset für angebrochene Bögen)** und gruppierte Sub-Summary-Listen — bedienbar per Feld-Mapping, Logo, Farben und Optionen ohne Typst-Code.
  2. **Schicht 2 — Power-User & KI:** Direkter Zugang zum `.typ`-Template inkl. Live-Preview und Schema-Datenvorschau. Ein vollwertiger visueller Banded-Designer ist bewusst für eine spätere Ausbaustufe vorgesehen.

### 5. Internationalisierung (i18n / l10n) von Tag 1
- **Start-Sprachen:** **Englisch (`en`, verbindliche Source of Truth)** + **Deutsch (`de`)**; weitere Sprachen später sauber über Community-Übersetzungen ergänzbar.
- **Architektur über 3 Schichten:**
  1. **Speicherung (SQLite):** Immer 100 % kulturunabhängig (kanonisches `Decimal`, ISO-Datum `YYYY-MM-DD`, UTC Epoch-ms).
  2. **Rust Core:** Gibt für Fehler/Status ausschließlich **typisierte Codes + Parameter** zurück (keine hartcodierten UI-Texte) und übernimmt locale-bewusste Wert-Formatierung in der Render-IR sowie das `Locale`-Parsing (`de` / `en`).
  3. **Clients:** Native Standards — Android `strings.xml` (`values/` + `values-de/`, inkl. Plurale & RTL), Desktop typsichere Übersetzungs-Bundles mit Build-Check auf fehlende Keys und Fallback auf `en`.

### 6. Daten-Austausch, Hardware-Scope & KI-Leitplanken
- **Import/Export:** Gespeicherte **Import-Profile** mit First-Class-**Upsert** (Schlüsselspalte + FK-Auflösung), Encoding-/Delimiter-Erkennung ohne stille Typ-Zerstörung (führende Nullen bleiben Text; Datumsformat explizit bestätigen), Quarantäne fehlerhafter Zeilen in `_skra_cell_issues`, optionaler **CSV-Formula-Injection-Schutz** beim Export und deterministischer **Git-fähiger Text-Dump** von Schema, Views und Skripten.
- **Mobile-Hardware (bewusster Scope):** Kein gebündeltes On-Device-OCR in der Basis-App (externe FOSS-Scanner via Android Share-Sheet); Barcode-/QR-Scan optional als schlankes späteres Android-Feature ohne Google-Play-Services-Zwang (CameraX + ZXing).
- **KI-Leitplanken:** **Zero-AI-by-Default** mit vollständigem Kill-Switch (keinerlei sichtbare KI-UI ohne Konfiguration), **Read-Only-Default-MCP** pro freigegebener DB/Tabelle (Schreib-Tools nur mit Dry-Run-Diff & Human-in-the-Loop), optionales **BYOK** (inkl. lokaler OpenAI-kompatibler Endpunkte) ohne eigene Token-Marge.

---

## Konsequenzen

- **Positiv:** Vollständige visuelle und funktionale Konsistenz zwischen Android und Desktop, keine WYSIWYG-Falle bei Typst, i18n ohne schmerzhaftes Nachrüsten, hohe Produkt-Schärfe ohne Everything-App- oder AI-Bloat.
- **Trade-offs:** Erfordert konsequente Pflege der `schemas/`-Verträge und strikte Disziplin, keine UI-Texte in Rust hartzucodieren.
