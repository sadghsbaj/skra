# Studie 00: Gesamtsynthese — Marktchancen, Nutzerbedürfnisse & Konsequenzen für Skra

- **Datum:** 2026-12-28
- **Basis:** 5 unabhängige Tiefenstudien über klassische lokale DBs, moderne Tabellen-Hybride/OSS, Local-First/PKM, Mobile/Android-UX sowie Scripting, PDF-Reports, Import/Export, Sync und KI (2024–2026).

### Einzelberichte
1. [01-ninox-filemaker-classics.md](01-ninox-filemaker-classics.md) — Ninox, FileMaker, Tap Forms, Memento Database, HanDBase & Sailforms
2. [02-modern-tables-and-oss.md](02-modern-tables-and-oss.md) — Airtable, Notion Databases, Grist, Baserow, NocoDB, Teable, Coda & SmartSuite
3. [03-local-first-and-pkm.md](03-local-first-and-pkm.md) — Obsidian Bases/Dataview, Anytype, Capacities, Logseq DB, Tana, AppFlowy & AFFiNE
4. [04-mobile-and-android-ux.md](04-mobile-and-android-ux.md) — Mobile- & Android-UX (Smartphone, Tablet, Android-Laptop, FOSS-Ökosystem)
5. [05-scripting-reports-sync-ai.md](05-scripting-reports-sync-ai.md) — Scripting/Formeln, PDF-Reports, Import/Export, Sync-Horrorstories & KI-Realität

---

## 1. Das Gesamtbild: Warum Skra eine riesige, reale Marktlücke trifft

Über alle 5 Studien hinweg zeigt sich 2026 ein auffällig konsistentes Bild: **Es existiert derzeit kein einziges Tool, das diese fünf Eigenschaften vereint:**

1. **Echtes Local-First auf offenem, lesbarem SQLite** (ohne opake CRDT-/Protobuf-/EAV-Blobs wie AppFlowy, Anytype, Logseq DB — und ohne Cloud-Zwang wie Airtable/Notion/Ninox).
2. **Echte relationale Tiefe & Formulare** (1:N, N:M, Kompositions-Untertabellen, echte Foreign Keys & Constraints, Master-Detail-Formulare — nicht nur flache PKM-Listen).
3. **Natives, blitzschnelles Android (Material 3 Expressive)** für Budget-Handys, Tablets und Android-Laptops statt träger WebView-Wrapper oder Apple-Only-Ausschluss (FileMaker, Tap Forms).
4. **Hohe Skalierung (> 100k Zeilen, große Anhänge) ohne RAM- oder Paywall-Mauer** (im Gegensatz zu Grists 20-MB-RAM-Grenze, Notions 50-Zeilen-Offline-Limit und Airtables Record-/Preisklippen).
5. **Verlässliche OSI-Open-Source-Lizenz (Apache-2.0) ohne View-Paywalls und ohne KI-Spam** (nach massiven Vertrauensbrüchen 2024–2026 bei Airtable, Notion, Coda, Ninox, NocoDB, Baserow, Tap Forms und Grist).

---

## 2. Was Nutzer quer durch alle Lager am meisten LIEBEN (und für Skra Pflicht ist)

1. **„Excel-Ersatz an einem Nachmittag“ mit echtem Datenmodell:** Bestehende CSV/Excel importieren, Relationen ziehen, sofort in mehreren Views arbeiten (Liste, Tabelle, Formular, Kanban, Kalender, Galerie, Dashboard).
2. **Maßgeschneiderte Formulare + eingebettete Untertabellen (Ninox/FileMaker):** Rechnung + Positionen inline in einer Maske, mit Tabs, Sektionen, bedingt sichtbaren Feldern, **abhängigen Dropdowns** und **Aktions-Buttons** (Coda/Ninox).
3. **Reaktive Master-Detail-Seiten ohne Code (Grist „Select By“):** Klick auf Kunde links filtert automatisch Rechnungen und Detail-Karte rechts.
4. **Sofortige Ad-hoc-Suche ohne View-Umbau (FileMaker „Find Mode“):** Direkt im Formular/in der Tabelle mit Operatoren (`>500`, Datumsbereiche, ODER, Ausschließen) filtern.
5. **Physische Alltags-Brücken:**
   - **Android:** Offline Barcode-/QR-Scanner (optional NFC), Beleg-/Foto-Scan, Quick-Capture-Widgets, Share-Sheet-Intake, Einhand-Bedienung.
   - **Output:** Saubere, mehrseitige PDF-Rechnungen (DIN 5008 + ZUGFeRD/Factur-X via Typst PDF/A-3) und **Etikettenbögen** (Avery/Zweckform inkl. Start-Offset für angebrochene Bögen).
6. **„No Spinners“ & echtes „File over App“:** Kaltstart < 500 ms, Offline-Volltextsuche < 50 ms, Daten jederzeit direkt per `sqlite3` lesbar.

---

## 3. Was Nutzer am stärksten HASSEN (die größten Abwanderungsgründe)

| Schmerzpunkt | Typische Opfer im Markt | Skras Architektur-Antwort |
| :--- | :--- | :--- |
| **Preissprünge, Abo-Zwang, Lizenzwechsel** | Airtable, Ninox, Coda/Superhuman, Tap Forms Pro, NocoDB (SUL), Baserow (View-Paywall) | Dauerhaft Apache-2.0, 0 Account-Zwang, 0 Zeilen-/View-Limits |
| **Kaputter/halbherziger Offline-Modus** | Notion (50-Zeilen-Limit, manuelles Pinning), Airtable, NocoDB, Baserow, Coda | 100 % Local-First; alles funktioniert offline inkl. Schema, Formeln & Suche |
| **Träge WebView-Android-Apps & Grid-Zwang** | Notion, Airtable, Ninox, Obsidian (alt), Anytype | 100 % natives Kotlin + Compose + M3 Expressive; Smartphone-Default = Liste/Karten + Formular-Sheet |
| **Opake Binärformate trotz „Local-First“** | AppFlowy (RocksDB `yrs`-Blobs), Anytype (Protobuf), Logseq DB (EAV-Blobs), FileMaker | Normale physische SQLite-Tabellen + automatisch gepflegte lesbare SQLite-`VIEW`s |
| **Sync-Datenverlust & SQLite-Korruption** | iCloud+Obsidian, Syncthing+SQLite, Joplin (Massenlöschung), Anytype (Start-Fresh), Tap Forms | Append-Only E2EE-OpLog-Chunks (nie live `data.sqlite` syncen) + unabhängige Auto-Snapshots + Massenlöschungs-Fail-Safe |
| **Kaputtes PDF-/Rechnungs-Drucken** | Airtable Page Designer (1-Seiten-Limit), Ninox (Carbone 60-MB-Limit), Notion/Obsidian | Eingebettetes Typst (Millisekunden, Mehrseitigkeit, PDF/A-3/ZUGFeRD) + konfigurierbare Vorlagen |
| **Aufdringlicher KI-Spam & Credit-Abos** | Notion AI (Spacebar-Hijacking, Zwangsbündelung), Coda, Airtable Omni | Zero-AI-by-Default, echter Kill-Switch, BYOK/lokale Endpunkte, Read-Only-Default-MCP |
| **Stille Datenzerstörung bei Import & Schema-Wechsel** | Excel/CSV (führende Nullen, Datums-Heuristik), NocoDB/Notion Typwechsel, Airtable 2h-URLs | Import-Dry-Run ohne stille Destruktion, Quarantäne (`_skra_cell_issues`), atomare Migrationen mit Pre-Backup |

---

## 4. Konkrete neue Erkenntnisse & Ergänzungen für Skras Architektur / Produktplan

Unsere bisherigen ADRs (`0001`–`0004`) wurden durch alle 5 Studien **massiv bestätigt** (insbesondere: reguläre SQLite-Tabellen + Views, Tiered Blob Storage in `blobs/<2-char>/<blake3>`, Append-Only E2EE-OpLog statt Datei-Sync, QuickJS-ng + `.d.ts`, natives Android M3 Expressive, Zero-AI-by-Default).

Darüber hinaus haben die Studien **10 konkrete, hochwirksame Ergänzungen** aufgedeckt, die wir gezielt in unsere kommenden Specs (`ADR-0005` + Produkt-Blueprint + ADR-Updates) aufnehmen sollten:

### A. Datenmodell, Formeln & Scripting
1. **Zwei-Stufen-Formel-/Logik-UX (Lehre aus Grist vs. Excel & Memento):** 80 % der Alltagsfälle (Filter, Rollups, Lookups, Validierungen, bedingte Formatierung, einfache Spaltenformeln) müssen **100 % visuell / no-code** bedienbar sein; QuickJS-ng + `.d.ts` ist die nahtlose Power-User-Schicht — idealerweise inkl. **„Als JS anzeigen/konvertieren“** (Memento-Brücke).
2. **Trigger-Formeln explizit neben berechneten Formeln (Grist-Konzept):** Schreibende Trigger-Formeln für automatische Datenbereinigung (`trim`, Normalisierung), Zeitstempel und bedingte Defaults in editierbaren Zellen.
3. **Eingebauter Formula- & Script-Profiler + Debugger (Grist + FileMaker vs. Ninox):** Sichtbare Laufzeitmessung pro Formel/Query („Formula Timer“) plus klare Stacktraces/Trace-Inspektor für Skripte.
4. **Explizite Unterscheidung Referenz-Relation vs. Komposition (Ninox)** + **dynamisch gefilterte Auswahlfelder (abhängige Dropdowns)** + **optionale lokale SQLCipher-Verschlüsselung at-rest** (Tap Forms).
5. **Deterministischer Text-Dump für Git-Versionierung:** Exportierbares Schema-/View-/Skript-Manifest in sauberem Text/JSON/JS (löst den jahrzehntealten FileMaker-/Ninox-Black-Box-Schmerz).

### B. Views, Dashboards, Suche & Reports
6. **Widget-Linking („Select By“ wie Grist) + Summary-Views (`GROUP BY`):** Reaktive Master-Detail-Seiten ohne Code.
7. **Ad-hoc „Query by Form“ (inspiriert von FileMaker Find Mode):** Direktes Suchen/Filtern im Formular inkl. Operatoren, Bereichen, ODER-Anfragen und Ausschließen.
8. **Typst unbedingt zweischichtig ausliefern:** Nie nur rohen `.typ`-Code für normale Nutzer — kuratierte, visuell parametrisierbare Vorlagen (**DIN-5008-Rechnung/Angebot inkl. PDF/A-3 ZUGFeRD/Factur-X**, **Etikettenbögen Avery/Zweckform mit Start-Offset**, **gruppierte Sub-Summary-Listen**) an der Oberfläche, voller `.typ`-Zugang + Live-Preview darunter.

### C. Sync-Sicherheit & Import/Export (4 harte Schutzmechanismen ergänzen!)
9. **Sync-Schutzschilde (Erweiterung zu ADR-0003):**
   - **Unabhängige lokale Auto-Snapshots** (SQLite Online-Backup-API, physisch getrennt vom Sync-State — *„Sync ist kein Backup“*).
   - **Massenlöschungs-Fail-Safe** (Joplin-Lehre: Sync pausiert ab Schwellwert zur Nutzerfreigabe).
   - **Defensive Invarianten-Validierung eingehender Deltas** (Schutz vor „Viral CRDT Bugs“) + **„Start-Fresh“-Schutz** beim Erst-Pairing eines leeren Geräts (Anytype-Lehre).
   - **Aktive Warnung**, falls ein Live-DB-Ordner in iCloud/Dropbox/OneDrive/Syncthing abgelegt wird.
10. **First-Class Import-Profile & Schutz beim Export:** Gespeicherte Import-Profile mit **Upsert über Schlüsselspalten** + FK-Auflösung, keine stille Zerstörung führender Nullen (`02134`) oder mehrdeutiger Daten, plus optionaler **CSV-Formula-Injection-Schutz** (`=`, `+`, `-`, `@`) beim Export.

### D. Android-Spezifika (für Android-Architektur-Spec)
- **Smartphone-Default = Listen-/Kartenansicht + Formular-Bottom-Sheet** (Grid als 1-Tap-Zweitansicht mit Sticky-Spalte und Edge-Padding gegen Android-14–16-Predictive-Back-Konflikte).
- **Zero-Permission-Dateizugriff** (Android Photo Picker + SAF), **FOSS-Kamera/Barcode/OCR ohne Google-Play-Services-Zwang** (F-Droid-kompatibel), **niemals gerootete Geräte/Custom-ROMs blockieren** (Ninox-Anti-Pattern).
- **Baseline Profiles + R8 Full Mode** für < 500 ms Kaltstart auch auf günstigen 4–6-GB-Smartphones; **Android Desktop Windowing** (`ListDetailPaneScaffold`, `captionBar`, Multi-Instance, Hover, Rechtsklick, volle Keyboard-Shortcuts).
- **Quick Capture:** Glance-Widgets, Launcher-Shortcuts, Quick-Settings-Tile, Share-Sheet (`ACTION_SEND`).
