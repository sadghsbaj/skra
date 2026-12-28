# Studie 03: Local-First- & PKM-/Personal-Database-Welle (2024–2026)

- **Fokus:** Obsidian (Dataview & Obsidian Bases), Anytype, Capacities, Logseq (inkl. Logseq DB), Tana, AppFlowy und AFFiNE.
- **Quellenbasis:** Reddit (`r/ObsidianMD`, `r/Anytype`, `r/capacitiesapp`, `r/logseq`, `r/TanaInc`, `r/AppFlowy`, `r/Affine`, `r/PKMS`, `r/foss`), Hacker News, offizielle Foren, Changelogs und GitHub-Issues (2024–2026).

---

## 1. Warum Nutzer zu Local-First wechseln — und was sie wirklich lieben

1. **„No Spinners“ (sofortige Reaktionszeit):** Lokale Suche, Filterung und Navigation ohne Netzwerklatenz (oft referenziert über Ink & Switchs *Seven Ideals of Local-First Software*).
2. **Echtes Dateneigentum („File over App“):** Flucht vor Preiserhöhungen, Account-Sperren und Private-Equity-Übernahmen. Software gilt als vergänglich, Daten müssen Jahrzehnte überdauern.
3. **Flucht vor aufgezwungenem AI-Bloat & Abo-Inflation:** 2024–2026 eines der lautesten Themen auf `r/Notion`, `r/TanaInc` und Hacker News — Nutzer hassen zwangsweise gebündelte KI-Credits und KI-Spam, während Offline-Betrieb und Tabellen-Performance stagnieren.
4. **Kompromisslose Offline-Zuverlässigkeit:** Bewusste Unterscheidung zwischen Account-gebundenem Offline-Cache und echtem, anonym nutzbarem Local-First.
5. **Struktur ohne schweres DB-Engineering:** Schnelles Erfassen (Quick Capture), verzögerungsfreie Volltextsuche und klare Typisierung (Objekt-Typen, Supertags, Properties).

---

## 2. Was PKM- & Local-First-Tools bei strukturierten Daten gut machen

- **Obsidian Bases (seit v1.9.10 Aug 2025, stark ausgebaut 2025/2026):** Liest aus dem internen Metadaten-Cache statt JS-Queries neu auszuführen (flüssig auch bei 30.000+ Notizen). Visuelle Filter, Gruppierung, Tabellen-Summaries, Formelspalten, Tastaturnavigation, Spreadsheet-Copy/Paste, offene `.base`-YAML-Dateien und Notion-/CSV-Import. **DataviewJS** bleibt die programmierbare Power-User-Schicht.
- **Capacities:** Klarstes Objekt-Mental-Model im PKM-Feld (typisiertes Objekt + vordefinierte Layouts, visuelle Karten, *Smart Queries*) mit extrem flacher Einstiegshürde.
- **Tana:** **Supertags** als Benchmark für flexible Typisierung inkl. Feld-Vererbung, dynamischer Live-Search-Nodes, Commands und starkem mobilem Quick Capture (inkl. Spracheingabe).
- **Anytype:** Konsequente lokale Datenhaltung, E2EE, LAN-P2P-Sync ohne Cloud-Pflicht.
- **Logseq DB (SQLite-Version, Beta-Meilensteine 2025/2026):** Bestätigt die Überlegenheit von SQLite gegenüber flachen Dateien + In-Memory-DataScript bei Ladezeit, Scrolling und komplexen Abfragen.
- **AppFlowy:** Rust-Backend, echte bidirektionale Relationen, Rollups, Gruppierung nach Relationen und Formel-Engine (`prop()`, `if`/`ifs`, Listen-/Datumsfunktionen).
- **AFFiNE:** Stark bei Dokument + Whiteboard (Edgeless Mode), weniger bei relationaler Tiefe.

---

## 3. Was Nutzer HASSEN und wo PKM-Tools als Datenbanken scheitern

### 3.1 Verwirrende Mental Models & Struktur-Krücken
- **Anytype:** Jahrelange Verwirrung durch künstliche Begriffe (*Sets* vs. *Collections* vs. *Relations*); späte Umbenennung in v0.46/v0.47 (*Queries* / *Properties*) brach bestehende Guides; verschachtelte Vorlagen erzeugen oft ungewollt global verknüpfte Instanzen.
- **Tana:** Steile Programmier-Lernkurve mit lückenhafter Doku (Nutzer kaufen teils Creator-Kurse).
- **Obsidian Bases („One-File-per-Row“-Dilemma):** Jede einzelne Tabellenzeile muss eine eigene `.md`-Datei sein — 5.000 Inventarposten oder Ausgaben vermüllen Dateibaum, Sync und Suche.

### 3.2 Fehlende echte relationale Datenbank-Fähigkeiten
- **Obsidian Bases:** Keine relationale DB, sondern ein Flat-File-Property-Index. Formeln arbeiten nur auf dem Frontmatter der aktuellen Datei; echte Multi-Table-Joins, Foreign Keys und mehrstufige Rollups fehlen.
- **Anytype:** Spaltensummen sind **rein visuelle Footer-Werte**; zeilenbezogene Formeln (z. B. `Preis * Menge`) existieren nicht; Footer-Werte sind nicht referenzierbar oder filterbar.
- **Capacities:** Keine Tabellenformeln, keine Multi-DB-Rollups; selbst *Smart Queries* hinter dem Pro-Abo ($9,99–11,99/Monat).
- **AFFiNE:** Bidirektionale Relationen, Rollups und Formelspalten jahrelang offene Kern-Baustellen (`#8881`, `#10988`).

### 3.3 Schwache Tabellen- und Bulk-Edit-UX
- In Obsidian Bases mussten Community-Plugins (*Bases Multi-Row Edit*) für sicheres Massenbearbeiten mit Vorschau und Undo nachgerüstet werden.
- Anytype leidet unter unhandlichem Spalten-Resizing und schlechten Mobile-Tabellen; AppFlowy und AFFiNE kämpfen mit Excel-Copy/Paste und eingeschränkten Massen-Exporten.

### 3.4 Performance-Einbrüche bei großen Datenmengen
- **Obsidian Dataview:** 15–20 s Ladezeit und Tipp-Lag bei 20k–35k Notizen.
- **AppFlowy:** Dokumentierte UI-Freezes (10–40 s) bei wachsenden Workspaces.
- **AFFiNE & Anytype:** Spürbare Latenz-/CPU-Spitzen bei aktiviertem Sync bzw. tief verschachtelten Objekten.

### 3.5 Mobile-Schmerz & Sync-Frust
- **Obsidian & Logseq Android:** Mehrsekündige Kaltstarts und blockierender Start-Sync zwingen Nutzer zu separaten Quick-Capture-Apps (*Zettel Notes*, *Markor*).
- **Sync-Kosten & künstliche Quotas:** Obsidian Sync ($4–8/Monat, 1–10 GB); Anytype Free nur **100 MB** Remote-Backup (sofort voll bei PDFs/Fotos); Syncthing erzeugt Datei-Konflikte; AppFlowy-Mobile-Sync zeigt Race Conditions; Self-Hosting bei AppFlowy/AFFiNE erfordert schwere Multi-Container-Stacks und nervt teils mit künstlichen Self-Hosting-Upload-Quotas und Cloud-Upsell-Bannern.

### 3.6 Das „Local-First“-Lock-in-Paradoxon & Lizenz-Vertrauensbruch
Viele „Local-First“-Apps sperren Nutzer trotzdem in **opake Binärformate** ein:
- **AppFlowy:** Speichert Dokumente/DBs als binäre `yrs`-CRDT-Blobs in RocksDB — kein SQL-Zugriff; **GitHub Issue #8112** dokumentiert Totalverlust-Risiken bei fehlgeschlagenen Schema-Migrationen.
- **Anytype:** Verschlüsselte Protobuf-Strukturen, ohne App nicht lesbar; Markdown-Export verliert relationale Struktur.
- **Logseq DB:** Speichert DataScript-EAV-Datoms in Low-Level-Blobs in `db.sqlite`, nicht als normale SQL-Tabellen (erzeugte großen Community-Backlash).
- **Capacities & Tana:** Kein echtes Local-First (Capacities löscht lokalen Cache beim Logout; Tana Offline eingeschränkt und ohne E2EE).
- **Open-Washing:** Anytypes ASAL-Lizenz ist nicht OSI-konform; AFFiNE in `r/foss` wegen restriktiver Server-Lizenzen kritisiert.

### 3.7 Fehlende Reports, Drucklayouts & Geschäftsdokumente
Keines der sieben Tools löst mehrseitigen PDF-Druck (Rechnungen aus Master-Detail-Tabellen, Inventarlisten, Berichte mit Summen) sauber. Obsidian-Bases-PDF-Exports schneiden Tabellen ab; Nutzer basteln fragile Templater-/Pandoc-Workarounds.

---

## 4. Harte Abgrenzungen („Was Nutzer NICHT wollen“) & Chancen für Skra

### Guardrails (Anti-Features)
1. **Kein Everything-App- / Life-OS-Bloat** (kein Whiteboard, kein Roman-Editor, kein Chat).
2. **Kein aufgezwungener AI-Spam** und keine KI-Credit-Paywalls.
3. **Kein Fake-Open-Source** und keine künstlichen lokalen/Self-Hosting-Limits.
4. **Kein opakes Binär-Lock-in** (keine unlesbaren CRDT-/Protobuf-/EAV-Blobs als alleinige Datenquelle).
5. **Kein Account-Zwang** und kein erfundenes Spezial-Vokabular (klare Begriffe: *Tabellen, Felder, Relationen, Ansichten, Filter, Reports*).
6. **Kein blockierender Start-Sync** auf Android, der Quick Capture ausbremst.

### Zentrale Chancen für Skra
- **Echtes „File over App“ für relationale Daten:** Reguläre, normalisierte SQLite-Tabellen + lesbare SQLite-`VIEW`s (U.S. Library of Congress Langzeit-Archivformat `fdd000461`) + automatisches Backup vor jeder Migration (Lehre aus AppFlowy `#8112`).
- **Echte relationale Tiefe + Bulk-Edit mit Vorschau/Undo** bei Millisekunden-Performance auf 50k+ Zeilen.
- **Native Android-Sofort-Erfassung (< 300–500 ms Kaltstart, komplett non-blocking Background-Sync).**
- **Strukturierte Master-Detail-Reports / PDF-Druck** als klares Differenzierungsmerkmal gegenüber dem gesamten PKM-Markt.

---

## 5. Quellen & Referenzen
- Ink & Switch (*Local-First Software*: `inkandswitch.com/local-first/`), Steph Ango (*File over app*: `stephango.com/file-over-app`), SQLite (*Application File Format*: `sqlite.org/appfileformat.html`), U.S. Library of Congress (`loc.gov/preservation/digital/formats/fdd/fdd000461.shtml`).
- Obsidian (`help.obsidian.md/bases`, `obsidian.md/changelog`, `obsidian.md/pricing`, `r/ObsidianMD`, `forum.obsidian.md`).
- Anytype (`anytype.io/pricing`, `community.anytype.io`, `r/Anytype`), Capacities (`capacities.io/pricing`, `r/capacitiesapp`), Logseq (`r/logseq`, `discuss.logseq.com`), Tana (`tana.inc`, `r/TanaInc`).
- AppFlowy (`github.com/AppFlowy-IO/AppFlowy/issues/8112`, `r/AppFlowy`), AFFiNE (`github.com/toeverything/AFFiNE/issues/8881`, `#10988`, `r/Affine`, `r/foss`).
