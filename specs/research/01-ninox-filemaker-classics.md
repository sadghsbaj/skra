# Studie 01: Klassische lokale & Low-Code-Datenbank-Apps (2024–2026)

- **Fokus:** Ninox, FileMaker (Claris), Tap Forms (5 & Pro), Memento Database, HanDBase & Sailforms.
- **Quellenbasis:** Reddit (`r/filemaker`, `r/NinoxDB`, `r/tapforms`, `r/handbase`, `r/androidapps`, `r/selfhosted`), offizielle Foren (`forum.ninox.com`, `community.claris.com`, `tapforms.com/forums`, `mementodb.fider.io`), Hersteller-Dokus und Mac Power Users (2024–2026).

---

## 1. Kernfunktionen: Was diese Systeme stark macht

Die Langlebigkeit dieser Tools (15–35 Jahre) beruht nicht auf Spreadsheet-Optik, sondern auf der Kombination aus **relationaler Datenintegrität, maßgeschneiderten Eingabemasken, lokaler Geschäftslogik und physischer Ausgabe (Druck/PDF/Etiketten/Hardware)**.

### Ninox
- **Untertabellen mit Komposition:** Explizite Trennung zwischen loser Verknüpfung (Kunde → Projekt) und fester Komposition (Rechnung → Rechnungspositionen mit Cascading Delete).
- **Modulare Formulare:** Spaltenraster, Tabs, eingebettete Untertabellen und bedingte Sichtbarkeit (`Nur anzeigen, wenn`).
- **Aktions-Buttons:** Direkt im Formular platzierbare Schaltflächen für mehrstufige Workflows per Klick (z. B. Projektphasen anlegen, Status wechseln + PDF erzeugen + archivieren).
- **Dynamische Auswahlfelder (abhängige Dropdowns):** Optionen werden live aus anderen Tabellen gefiltert (Projekt wählen → zweites Feld zeigt nur passende Arbeitspakete).
- **Relationen via Dot-Notation:** Schneller Zugriff auf verknüpfte Kinddatensätze ohne manuelle SQL-Joins.

### Claris FileMaker
- **Find Mode (Query by Form):** Das am schmerzlichsten vermisste Einzelfeature bei Abwanderungen zu Airtable/SQL. `Ctrl/Cmd+F` schaltet das aktive Eingabeformular direkt in einen Ad-hoc-Suchmodus (`>500`, Datumsbereiche, Mehrfach-Anfragen als visuelle ODER-Logik, „Omit“ zum Ausschließen), ohne gespeicherte Views zu verändern.
- **Portale:** Master-Detail-Ansichten (Treffermenge links, Detailformular rechts ohne Ansichts-Wechsel), gefilterte Teilmengen, Dashboards.
- **Sub-Summary-Reports:** Gruppierungsberichte direkt aus sortierten Treffermengen ohne separaten Report-Generator.
- **Script Triggers + echter Script Debugger & Data Viewer:** Event-Hooks kombiniert mit Step-by-Step-Debugger und Live-Variablen-Inspektor.

### Tap Forms (5 & Pro)
- **SQLite + SQLCipher (AES-Verschlüsselung):** Lokale SQLite-Datenbank mit Master-Passwort-Verschlüsselung und Wartung (`VACUUM`, `REINDEX`, `ANALYZE`).
- **Getrennte Bildschirm-, Druck- und Etiketten-Layouts:** Über **1.000 Avery-Etiketten-Vorlagen** inkl. Barcode-/QR-Platzierung und Mehrfach-Datensatz-pro-Seite-Druck.
- **JavaScript-Scripting** für berechnete Felder und Formular-Skripte.

### Memento Database
- **Mobile-Hardware-Tiefe (Android-First):** Barcode/QR/ISBN/EAN-Scan, **NFC-Tags** (Lagerkiste scannen → öffnet Datensatz), GPS/Karte, Audio, Signaturen, Fotos.
- **No-Code-zu-JS-Brücke:** Visuelle Automationsregeln lassen sich direkt in bearbeitbares JavaScript konvertieren.

### HanDBase & Sailforms
- **HanDBase:** Extrem schneller, ressourcensparender Offline-Betrieb, präziser Form Designer, mächtige Ad-hoc-Filter.
- **Sailforms:** Lokale Transaktionslogik über *Connections & Remote Forms* (z. B. automatisches Addieren/Subtrahieren von Lagerbeständen bei Änderung/Löschung verknüpfter Einträge) und Ein-Tipp-Command-Buttons.

---

## 2. Was echte Nutzer lieben (Workflows & Muster)

1. **„Excel-Ersatz an einem Nachmittag“:** CSV importieren, Relationen ziehen, Eingabeformular bauen — am selben Tag ein produktives Mini-ERP, Inventar- oder Zeiterfassungssystem.
2. **Echte Feld- und Keller-Tauglichkeit (100 % Offline):** Lager, Baustelle, Feldforschung, Fahrzeug-/Wartungslogs, Hausrat, Sammlungen.
3. **Workflow-spezifische Formulare statt 40-Spalten-Grid:** Große Buttons, vorausgefüllte Werte, Tabs und dynamische Dropdowns statt unbenutzbarer breiter Tabellen.
4. **Reibungsfreie Ad-hoc-Suche (FileMaker Find Mode):** Transientes Slicing & Dicing direkt im Formular.
5. **Datenhoheit & Planbarkeit:** Kein Abo-Zwang, kein Cloud-Ausfallrisiko.
6. **Physische Brücken:** Datensatz erfassen → Barcode-Etikett drucken / Rechnung als PDF erzeugen / per NFC oder Barcode wiederfinden.

---

## 3. Was Nutzer hassen & warum sie abwandern

### Ninox
- **Preissprünge & Cloud-Druck:** Weg von der einmaligen Mac-App (~39,99 $) hin zu jährlichen Pro-User-Cloud-Abos (Starter ~11 €, Team ~22–25 €, Business 40 €/User/Monat + AI-Credits).
- **Unsichere Zukunft lokaler DBs (Ninox 4):** Roadmap fokussiert Cloud-Parität; fehlende feste Zusage für lokale Standalone-/iCloud-DBs schürt massive Lock-in-Angst.
- **Ninox-Skript (NX) ohne Debugger & Laufzeit-Tücken:** Kein Step-by-Step-Debugger, keine Rekursionssicherung bei Triggern (Endlosschleifen frieren UI/Server ein), `select()`-Performance-Kollapse in Formeln, divergierendes Verhalten zwischen lokalem Client und Server (`do as server`, `do as transaction`).
- **Druck-/PDF-Frustration:** Starrer nativer Druck-Editor bei mehrseitigen Tabellen; Carbone.io-Integration serialisiert standardmäßig den gesamten Datensatz inkl. Anhängen als JSON und bricht ab **60 MB** still ab; Rich-Text-Verluste.
- **Schwache Web-Wrapper-UX & Android:** Träge bei großen DBs, UI-Freezes, instabiler Offline-Betrieb auf Android.
- **Starres Formular-Layout:** Keine echte Responsivität; Desktop-Formulare zerfallen mobil.

### Claris FileMaker
- **Kostenmauer & 5-Nutzer-Minimum:** Mindestens ~1.050–1.320 $/Jahr (Server/Cloud), gestrichene FileMaker Runtime (seit FM 19).
- **Kein natives Android:** Seit über einem Jahrzehnt kein FileMaker Go für Android (WebDirect hat keinen Offline-Modus).
- **Graph Bloat:** Vermischung von Datenmodell und UI-Kontext im Relationship Graph (Table-Occurrence-Netze).
- **Proprietärer Lock-in:** Layouts, Skripte und Logik im binären `.fmp12` gefangen.

### Tap Forms (5 → Pro)
- **Abo-Wechsel (Mai 2025):** Tap Forms Pro startete abo-only (~49,99 $/Jahr); erst nach Gegenwind kam eine Lifetime-Lizenz (~299 $).
- **Entfernung von CouchDB/Cloudant-Sync:** Power-User verloren Self-Hosted-NAS-Sync; zudem Sync-Probleme bei bildreichen DBs (> 400 MB).
- **Strikt Apple-only** (kein Android, kein Windows, kein Linux) und kein voller Layout-Editor auf iOS/iPadOS.

### Memento Database
- **Cloud-Zwang für Sync & Abo-Limits:** Kein nativer lokaler LAN-P2P-Sync; Sync praktisch nur über Memento Cloud (Free 100 MB / max. 3 Cloud-Bibliotheken).
- **Veraltete JS-Engine (Mozilla Rhino):** Hinkt modernem ECMAScript hinterher.
- **Altbackener Java-Desktop-Client** & schwache Druck-/PDF-Ausgabe.

### HanDBase & Sailforms
- **Android Scoped Storage (Android 11–15):** Fehlende SAF-Unterstützung sperrt Nutzerdaten in `/Android/data/...` ein.
- **Abandonware-Risiko:** Sailforms faktisch tot, HanDBase nur noch Minimal-Wartung — massive Nachfrage nach einem modernen Open-Source-Nachfolger.

---

## 4. Seit Jahren unerfüllte Bedürfnisse

1. **Offenes, diffbares Format & Git-Versionierung:** Binäre Black-Boxes (`.fmp12`, `.ninox`) verhindern `git diff`, Reviews und saubere Schema-Versionierung.
2. **Echte Plattform-Parität (Android + Linux + Windows + macOS).**
3. **Cloud-unabhängiger, verlässlicher Multi-Device-Sync** ohne kaputte Medien-Syncs (> 400 MB).
4. **Responsives Formular-Design** statt doppelter Pflege (Desktop vs. Mobile) und starrer Pixel-Koordinaten.
5. **Modernes JavaScript mit echtem Debugger & Rekursionsschutz.**
6. **Konsistentes, lokales PDF-, Rechnungs- und Etiketten-Drucksystem** (inkl. Mehrseitigkeit & Barcodes/QR).
7. **Kein Vendor-Lock-in** auf Basis von offenem SQLite.

---

## 5. Konkrete Learnings, Chancen & Anti-Patterns für Skra

### Unbedingt mitnehmen
1. **Explizite Trennung: Referenz-Relation vs. Komposition (Untertabelle mit Cascading Delete)** wie in Ninox.
2. **Dynamische Auswahlfelder (abhängige Dropdowns)** & **Aktions-Buttons** als Kernbausteine in Formularen.
3. **Query by Form (FileMaker Find Mode):** Ad-hoc-Suchmodus direkt im Formular (Operatoren, Bereiche, Mehrfach-ODER, Ausschließen) — riesiges Alleinstellungsmerkmal.
4. **No-Code-zu-JS-Brücke (Memento-Idee):** Visuelle Regeln/Automationen per Klick als sauberes JS inspizier- oder erweiterbar machen.
5. **Script-Debugger / Trace- & Variablen-Inspektor + harter Rekursions-/Timeout-Schutz** (löst den größten Ninox-Schmerzpunkt).
6. **Etiketten-Druck (Avery/DIN + QR/Barcode)** neben mehrseitigen PDF-Reports (Rechnungen/Listen) direkt mitdenken.
7. **Deterministischer, diffbarer Schema-/View-/Skript-Textdump** (für Git-Versionierung & AI-Agenten).
8. **Optionale lokale Verschlüsselung at-rest** (z. B. SQLCipher-Option für sensible DBs, zusätzlich zur Sync-E2EE).

### Anti-Patterns (strikt vermeiden)
- **Schema = UI-Kontext (FileMaker-Falle):** Datenmodell strikt von Views/Queries trennen.
- **Pixel-Koordinaten-Canvas (Ninox/FileMaker/Tap Forms):** Formulare strikt über responsives Grid-/Sektions-Modell definieren.
- **Ungebremste `select()`-Queries in berechneten Feldern:** $O(N^2)$-Kollapse verhindern via materialisiertem Formel-DAG & Profiler.
- **Monolithische Medien-Blobs in der DB-Datei** & **ignorierter Android-SAF-Zugriff** (beides bereits durch ADR-0002 / Tiered Storage sauber vermieden).

---

## 6. Quellen & Referenzen
- Ninox (`ninox.com/en/pricing`, `forum.ninox.com`, `r/NinoxDB`, `macpowerusers.com`).
- Claris FileMaker (`claris.com/pricing`, `community.claris.com`, `r/filemaker`, `the.fmsoup.org`).
- Tap Forms (`tapforms.com/pricing`, `tapforms.com/support`, `tapforms.com/forums`, `r/tapforms`).
- Memento Database (`mementodatabase.com/pricing`, `wiki.mementodatabase.com`, `mementodb.fider.io`, `r/androidapps`).
- HanDBase & Sailforms (`r/handbase`, `r/androidapps`, `r/software`).
