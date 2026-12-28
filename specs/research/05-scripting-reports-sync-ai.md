# Studie 05: Querschnitt — Scripting/Formeln, PDF-Reports, Import/Export, Sync-Horrorstories & KI-Realität (2024–2026)

- **Fokus:** Die 5 kritischsten Querschnitts-Problemfelder quer über Ninox, Airtable, Notion, Grist, Baserow, NocoDB, Coda, FileMaker, Obsidian, Logseq, Joplin, Anytype und Tap Forms.
- **Quellenbasis:** Reddit (`r/Airtable`, `r/Notion`, `r/typst`, `r/joplinapp`, `r/Anytype`, `r/ObsidianMD`, `r/logseq`, `r/localfirst`, `r/filemaker`, `r/Database`), Hacker News, offizielle Produktforen (Ninox, Airtable, Baserow, Tap Forms, Obsidian, Joplin), Zerodha Engineering Blog und Typst/Grist-Dokumentationen (2024–2026).

---

## 1. Scripting & Formeln

### Vergleich der Paradigmen
- **Excel-Formeln:** Geringste Einstiegshürde und direktes reaktives Feedback, zerfallen aber rasch in unwartbare verschachtelte `IF()`-Ketten ohne Debugger/Tests; „Python in Excel“ über Azure-Container scheitert an Latenz, fehlendem Offline-Betrieb und Datenschutz.
- **JavaScript (Airtable Scripting, Embedded QuickJS):** Mainstream-Sprache, starke LLM-Qualität, in QuickJS-ng extrem kleine Latenz & sauberes Sandboxing. Hauptschmerz in Airtable: das **Field-Name-vs.-Field-ID-Dilemma** (`getCellValue("Status")` bricht beim Umbenennen; `fldAbc123` ist unlesbar), harte 30–120 s Timeouts und erzwungene 50er-Update-Batches.
- **Python (Grist):** Unter Entwicklern beliebt (Standardbibliothek, Trigger-Formeln inkl. `AltText`-Fallback bei Typfehlern), aber **hohe Einstiegshürde für Nicht-Programmierer**, Sandbox-Konfigurationsaufwand beim Self-Hosting (`GRIST_SANDBOX_FLAVOR`) und fehlender Step-Debugger im Browser-Editor.
- **Proprietäre DSLs (Airtable Formulas, Notion Formulas 2.0, Coda, Ninox Script):**
  - *Airtable:* Einzeilige Eingabebox, kein lokales Variablen-Scoping, nur Plain-Text-Output, Grid-Lag ab ~100k Zeilen.
  - *Notion Formulas 2.0:* Undokumentierte Property-Data-Limits und **stilles Scheitern** (falsche/leere Werte ohne Fehlermeldung) bei zu großer „Citation Depth“ verschachtelter Rollups.
  - *Ninox Script:* Kein Step-Debugger (`alert()`-Workarounds), kein Git/Diffing, $O(m \times n)$-Performance-Einbrüche bei `for`/`select`, abweichendes Verhalten zwischen Client und Server (`do as server`).

### Zentrale Konsequenzen für Skra
- **Zwei-Stufen-Modell:** (1) Einfache, reaktive Alltagsausdrücke & visuelle Rollups/Filter für Fachanwender (ohne volle JS-Hürde wie bei Grist-Python), (2) vollwertiges QuickJS-ng + automatisch aus dem SQLite-Schema generiertes `.d.ts` (Null-Safety, Autovervollständigung, statische Typprüfung).
- **Lösung des Airtable-Rename-Problems:** Stabile interne Spalten-IDs (`c_<id>`) + lesbares `api_name` im Code + automatische AST-Migration / Impact-Report bei bewusstem Umbenennen.

---

## 2. Drucken & PDF-Reports (Rechnungen, Angebote, Etiketten, Listen)

### Warum PDF/Reporting fast überall scheitert
- **Airtable Page Designer:** Hart auf **1 Seite** beschränkt (schneidet mehrseitige Rechnungen ab), nicht automatisierbar (kein API-/Automation-Trigger), läuft nicht in Interfaces → erzwingt teure Dritt-Abos (DocsAutomator, DocuMint, CraftMyPDF) oder fragile Make+Google-Docs-Ketten.
- **Web-/Browser-Druck (Notion, Baserow, NocoDB, Grist):** `@media print` und Headless-Chrome brechen Tabellenzeilen mitten durch, erzeugen verwaiste Summenblöcke („Orphan Totals“) und driften zwischen Plattformen.
- **Ninox:** Starrer nativer Druck-Editor bei Mehrseitigkeit; die Carbone.io-Integration überträgt standardmäßig alle tief verknüpften Untertabellen/Anhänge als JSON und bricht am **60-MB-Limit** still ab.
- **Warum MS Access & FileMaker 2026 noch überleben:** Native **Banded Report Engines** (Seitenkopf, Gruppenkopf, Detail, Gruppenfuß, Seitenfuß) mit millimetergenauem Mehrseiten-Fluss und Etikettenbögen ohne CSS-Kampf.

### Was Nutzer konkret brauchen
1. **Rechnungen & Angebote:** Mehrseitige Positionslisten mit wiederholten Tabellenköpfen, `keep-together`-Schutz gegen verwaiste Summen-/Unterschriftsblöcke, „Seite X von Y“, **DIN-5008**-Layout (Falzmarken, Fensterkuvert), EPC-QR-Code und — im EU-/DACH-B2B-Bereich seit 2025 zentral — **PDF/A-3 mit eingebettetem ZUGFeRD / Factur-X XML**.
2. **Etiketten & Barcodes:** Millimetergenaue Bogen-Raster (Avery/Zweckform) inklusive **Start-Offset** für angebrochene Etikettenbögen, Thermodrucker-Formate (Zebra, Dymo, Brother) und native Vektor-Barcodes (QR, EAN-13, Code128).
3. **Gruppierte Berichte & Stapel-Export:** Banded-Gruppierung mit Zwischen-/Gesamtsummen und Ein-Klick-/Skript-Stapelgenerierung (z. B. 50 Monatsrechnungen offline ohne Pro-PDF-Gebühr).

### Konsequenzen für Skra (Typst-Engine)
- **Stärke von Typst (in Rust eingebettet):** Deterministische Paginierung in Millisekunden ohne Headless-Browser (Referenzfall Zerodha: **1,5+ Mio. PDFs in 25 Minuten** nach Wechsel von Puppeteer/LaTeX zu Typst); native `#pdf.attach()`-Unterstützung für **PDF/A-3 (ZUGFeRD / Factur-X)**.
- **Zentrales UX-Risiko:** Typst ist **kein WYSIWYG** — nicht-technische Nutzer scheitern an rohem `.typ`-Markup.
- **Lösung (Zwei Schichten):** (1) Kuratierte, visuell konfigurierbare Standard-Vorlagen (DIN-5008-Rechnung/Angebot, Lieferschein, Avery-/Thermodruck-Etiketten mit Offset, gruppierte Liste) mit Feld-Mapping, Logo, Farben und Steuerregeln (perspektivisch visueller Banded-Designer → generiert Typst); (2) direkter `.typ`-Codezugang mit Live-Preview für Power-User und KI.

---

## 3. Import, Export & Migrationen

### Woran CSV-/Excel-Imports in der Praxis scheitern
1. **Stille Datenzerstörung durch Typ-Heuristiken:** Abgeschnittene führende Nullen bei PLZ/SKUs (`02134` → `2134`), aggressive Datums-Umwandlung (`SEPT2`, `MARCH3`), lautlos vertauschte Tag/Monat-Formate (`04-05-2024`).
2. **Encoding- & Delimiter-Chaos:** UTF-8 vs. Windows-1252 („Mojibake“ bei Umlauten), europäisches Semikolon (`;`) + Komma-Dezimalzahlen, Zeilenumbrüche in Textfeldern.
3. **Opake Abbrüche ohne Zeilendiagnose:** Notion bricht stumm mit *„Failed“* ab; Baserow hängt teils mitten im Import bei komplexen Relationen; Airtable entfernte bei UI-Updates zeitweise zentrale Merge-/Skip-Optionen.
4. **Fehlendes Upsert & Schema-Drift:** Wiederkehrende Imports (Bankumsätze, Shop-Exporte) erfordern wiederverwendbare **Import-Profile mit Upsert über Schlüsselspalten** und Relation-Lookup.
5. **CSV Formula Injection beim Export:** Textzellen mit führendem `=`, `+`, `-`, `@` werden in Excel als Formeln ausgeführt, falls nicht optional escaped.

### Woran Schema-Änderungen & Exporte scheitern
- **Destruktive Typwechsel:** Dokumentierte Fälle in NocoDB (Typwechsel leerte ganze Spalten) und Notion (stilles Verwerfen inkompatibler Werte).
- **Lock-in-Exporte:** Notion-Exporte flachen Relationen/Formeln/Views ab und hängen bei > 1.000 Seiten; Airtables signierte Attachment-URLs im CSV-Export **verfallen nach ~2 Stunden** (tote Links im Backup!).

### Konsequenzen für Skra
- Import-Wizard mit Encoding-/Delimiter-Erkennung, **keiner stillen Typ-Destruktion** (führende Nullen bleiben standardmäßig Text; Datumsformat explizit bestätigen), Zeilen-Quarantäne (`_skra_cell_issues`) statt kryptischem Abbruch und **gespeicherten Import-Profilen mit Upsert & FK-Auflösung**.
- Optionaler **CSV-Formula-Injection-Schutz** beim Export; verlustfreies Vollarchiv (`.skra`-ZIP inkl. `data.sqlite` + `blobs/` + Schema-Manifest).

---

## 4. Sync-Horrorstories bei Local-First-Apps

### Konkrete reale Datenverlust-Fälle (2024–2026)
1. **Obsidian + iCloud Drive:** *„Optimize Mac Storage“* erzeugte 0-Byte-Dateien und leere Notizen überschrieben befüllte Notizen; iCloud unter Windows produzierte massenhaft Konfliktduplikate; sofortiges Sperren des Handys brach den Flush ab. Gerettet wurden Nutzer durch Obsidians **lokales File-Recovery-Plugin**, nicht durch den Cloud-Sync.
2. **Logseq:** Dual-Cloud-Setups und Mobile-Quick-Notes vor Abschluss des Start-Syncs führten zu stillen Überschreibungen; Logseq-DB-Betas erzeugten nach Updates teils korrupte lokale DBs.
3. **Joplin:** Ein fälschlich als leer gemeldetes Sync-Ziel propagierte Massenlöschungen auf lokale Geräte → führte zur Einführung eines harten **Massenlöschungs-Fail-Safes**; zusätzlich wiederkehrende Berichte über entkoppelte Anhänge nach Resyncs.
4. **Anytype:** Login per Recovery-Phrase auf neuem Gerät vor abgeschlossenem P2P-Handshake erzeugte dokumentierte „Start-Fresh“-Überschreibungen; Verlust der Seed-Phrase bedeutet endgültigen Totalverlust.
5. **SQLite + Dateisync (Syncthing/Dropbox/iCloud) & Tap Forms:** Asynchrones Kopieren von `.db` + `-wal`/`-shm` erzeugt **`database disk image is malformed`** und Split-Brain. Im Tap-Forms-Forum (2024–2026) häuften sich iCloud-Überschreibungen und feldtypspezifische Sync-Bugs.
6. **CRDT-Postmortems (HN / `r/localfirst`):**
   - **„Viral Bugs“:** Korrupte Client-Zustände replizierten sich über CRDTs viral auf alle verbundenen Geräte.
   - **Konvergenz ≠ Geschäftslogik:** Zwei Offline-Geräte vergeben dieselbe Rechnungsnummer — ein reines LWW-CRDT akzeptiert beide kommentarlos.

### Was echtes Nutzervertrauen schafft (4 Pflicht-Schutzmaßnahmen für Skra)
1. **Unabhängige lokale Auto-Snapshots („Sync ist kein Backup“):** Punktuelle lokale Backups via SQLite Online-Backup-API (physisch isoliert vom Sync-State) vor Großmerges und Migrationen.
2. **Massenlöschungs-Fail-Safe (Joplin-Lehre):** Löscht ein eingehender Sync-Batch mehr als einen konfigurierbaren Schwellwert (z. B. > 20 % oder > 50 Datensätze), pausiert der Sync automatisch bis zur expliziten Nutzerfreigabe.
3. **Defensive Validierung eingehender Deltas + „Start-Fresh“-Schutz:** Jeder Remote-Op wird vor dem Anwenden streng gegen Schema & Invarianten validiert (Schutz vor „Viral Bugs“); beim Erst-Pairing eines leeren Geräts darf ein leerer Stand niemals einen bestehenden Peer überschreiben.
4. **Aktive Cloud-Ordner-Warnung:** Erkennt Skra, dass ein Live-DB-Ordner in iCloud, Dropbox, OneDrive oder einem aktiven Syncthing-Ordner liegt, erscheint eine klare Warnung mit Verweis auf Skras eigenen Local-Folder-Sync-Adapter.

---

## 5. KI in Datenbank-Apps (2025–2026 Realität)

### Was Nutzer tatsächlich produktiv einsetzen
1. **Strukturierte Zeilen-Extraktion & Kategorisierung:** Unstrukturierte Rohtexte (Mails, Tickets, Gesprächsnotizen) auf markierten Zeilen in Tags, Kategorien oder Zusammenfassungen überführen — explizit ausgelöst und visuell prüfbar.
2. **Formel-, SQL-, Skript- & Template-Generierung mit Schema-Kontext:** Einmalig deterministischen Code generieren lassen, der danach kostenlos, schnell und 100 % offline weiterläuft.
3. **Lokale DB + MCP-Server:** Entwickler verbinden lokale SQLite-DBs über **Model Context Protocol (MCP)** mit externen Clients (Claude, Cursor, lokale LLMs) — bewährter Sweet Spot: **Read-Only-Analyse** oder streng typisierte Tools.
4. **BYOK & lokale Endpunkte (Ollama/LM Studio):** Starke Gegenbewegung zur Abo-Müdigkeit; Nutzer sparen gegenüber gestapelten 20-$/Monat-Abos drastisch Kosten bei voller Datenkontrolle.

### Was Nutzer aktiv hassen oder abschalten
1. **Aufdringliche UI & Spacebar-Hijacking:** Notions *„Press space for AI“* und Sparkle-Buttons überall. Auf `r/Notion` kursiert 2025/2026 breit der Workaround, dem Support (`team@makenotion.com`) zu schreiben, um KI komplett aus dem Workspace entfernen zu lassen.
2. **Zwangsbündelung & Preissprünge:** Notion schaffte im Mai 2025 das separate AI-Add-on ab und bündelte volle KI in den Business-Plan ($20–24/User/Monat) + Rolling-Credit-Limits; Airtables Credit-Packs und Billing-Änderungen lösten massiven Backlash aus.
3. **„Vibe-Coding“-Datenbankmüll:** Prompt-generierte Komplett-Apps (z. B. Airtable Omni) erzeugen häufig fragile, undokumentierte Strukturen.
4. **„YOLO-MCP“-Sicherheitsrisiken:** Ungesandboxte lokale MCP-Server mit freiem Schreib-/Dateisystemzugriff gefährden lokale Daten bei Halluzinationen oder Prompt-Injection.

### Konsequenzen für Skra
- **Zero-AI-by-Default & echter Kill-Switch:** Ohne aktiven API-Key oder aktivierten MCP-Server existiert in der gesamten UI **kein einziges KI-Element**.
- **BYOK + lokale Endpunkte ohne eigene Marge.**
- **MCP standardmäßig Read-Only** pro freigegebener Datenbank/Tabelle; Schreib-Tools nur streng typisiert mit Dry-Run-Diff, Nutzerbestätigung (Human-in-the-Loop) und Transaktions-Rollback.
- **Fokus auf die zwei produktiven KI-Hebel:** (1) Schema-`.d.ts` + Typst-Template-Generierung, (2) explizit gestartete Batch-Extraktion auf markierten Zeilen inkl. vorheriger Token-/Kostenschätzung.

---

## 6. Quellen & Referenzen
- Scripting & Formeln: `r/Airtable`, Airtable Community, TableForums, Hacker News (Grist Python vs. Excel), Grist Docs (`support.getgrist.com/limits`), Infosecurity Magazine (Pyodide-Sandbox), Ninox Forum (Loops/Transactions/Client-Server), `r/Notion` (Formula 2.0 Property/Citation Limits), `r/codaio`.
- PDF & Reporting: Airtable Community & `r/Airtable` (Page Designer Limits), Ninox Forum DE (60-MB-Carbone-Limit, Seitenumbrüche), `r/Database` & `r/filemaker` (Banded Reports), Grist Invoice Tutorial & Invoice Studio (Factur-X), Zerodha Tech Blog (*1.5M PDFs in 25 min* mit Typst), Typst Docs (`pdf.attach` / PDF/A-3), `r/typst`, JTL Forum (DIN 5008 / ZUGFeRD).
- Import/Export/Migrationen: `r/Airtable`, `r/Notion`, Hacker News (NocoDB Schema-Wipe & CSV-Heuristiken), Baserow Community, NIH-Studie zu Excel-Autoformatierung, CSV-Formula-Injection-Analysen, Grist Archive Docs.
- Sync-Postmortems: Obsidian Forum & Help (iCloud / File Recovery), `r/logseq`, Joplin Forum & GitHub (Fail-Safe), `r/Anytype`, Hacker News & `r/selfhosted` (SQLite+Syncthing, Viral CRDT Bugs, CRDT vs. Domain Logic), Tap Forms Forum (2024–2026), James Long (*CRDTs for Mortals* / Actual Budget).
- KI & MCP (2025–2026): `r/Notion` (Mai-2025-Pricing, Credit-Limits, Support-Deaktivierung), `r/Airtable` (Omni/Billing), Hacker News (AI Bloat, BYOK-Kosten, Hyperterse 2.0 Typed DB-MCP, MCP Security Risks), `r/LocalLLaMA` / CarrierWave.
