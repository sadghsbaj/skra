# Studie 02: Moderne Tabellen-/Datenbank-Hybride & Open-Source-Konkurrenz (2024–2026)

- **Fokus:** Airtable, Notion Databases, Grist, Baserow, NocoDB, Teable, Coda (Superhuman Docs), SmartSuite.
- **Quellenbasis:** Reddit (`r/Airtable`, `r/Notion`, `r/selfhosted`, `r/codaio`, `r/smartsuite`), Hacker News, Grist Community Forum, GitHub-Issues und offizielle Dokumentationen (2024–2026).

---

## 1. Kernfeatures, die diese Tools so beliebt machen

### 1.1 Multiple Views auf derselben Datenquelle
Die Trennung von Datenhaltung und Darstellung ist der zentrale Durchbruch gegenüber klassischen Spreadsheets:
- **Grid / Tabelle:** Schnelle Masseneingabe, Tastaturnavigation, Inline-Bearbeitung, Gruppierung und Spaltensummen.
- **Kanban:** Status-gestützte Workflows (Pipelines, Tickets, Redaktionspläne) per Drag-and-Drop.
- **Kalender & Timeline/Gantt:** Termin-, Ressourcen- und Projektplanung direkt auf Datumsfeldern.
- **Galerie / Karten:** Visuelle Kataloge (Inventar, Kontakte, Medien mit Vorschaubildern).
- **Formulare:** Strukturierte Datenerfassung ohne Zugriff auf die Roh-Tabelle.

SmartSuite und Airtable punkten mit breiten nativen Views (inkl. Map, Chart, Timeline), während Grist auf frei kombinierbare Mehr-Widget-Seiten setzt.

### 1.2 Linked Records, Lookups und Rollups
- **Linked Records** ersetzen fehleranfällige `SVERWEIS`/`VLOOKUP`-Ketten durch visuelle Verknüpfungsspalten (Kunden → Projekte → Aufgaben).
- **Lookups & Rollups** ziehen und aggregieren verknüpfte Werte automatisch (Summen, Durchschnitte, Anzahl, Min/Max, bedingte Filter).
- **SmartSuite** hebt sich durch native **Cross-Solution-Links** über Lösungsgrenzen hinweg ab.

### 1.3 Interfaces, Dashboards und Action-Buttons
- **Airtable Interfaces:** Maßgeschneiderte Ansichten, KPI-Dashboards und vereinfachte Bearbeitungsmasken, die die komplexe Tabellenstruktur verbergen.
- **Coda (Buttons & Canvas):** Interaktive Tabellen + **Action-Buttons**, die per Klick komplexe Zustandsänderungen, Zeilen-Updates oder Automationen ohne externe Tools auslösen.
- **Notion:** Document-First — jede Tabellenzeile ist zugleich ein vollwertiges Rich-Text-Dokument.

### 1.4 Grists Alleinstellungsmerkmale (besonders wertvolle Architektur-Referenz)
- **Einzelnes `.grist`-SQLite-Format:** Nutzertabellen existieren als reale SQLite-Tabellen, Metadaten unter `_gristsys_*` in derselben Datei.
- **Widget-Linking („Select By“):** Mehrere Widgets (Tabellen, Detail-Karten, Diagramme) auf einer Seite reagieren aufeinander — Klick auf einen Kunden in Tabelle A filtert automatisch Tabelle B (Rechnungen) und zeigt Karte C (Details): echtes Master-Detail ohne Code.
- **Summary Tables:** Reaktive `GROUP BY`-Tabellen mit `$group`-Aggregationen, die sich wie normale Tabellen weiter verknüpfen und visualisieren lassen.
- **Trigger-Formeln vs. reguläre Formeln:** Reguläre Formeln sind schreibgeschützt und dynamisch berechnet; **Trigger-Formeln** schreiben einmalig oder ereignisbasiert in editierbare Zellen (Datenbereinigung wie `value.trim()`, automatische Zeitstempel, bedingte Defaults).
- **Granulare Access Rules & Formula Timer:** Eingebautes Diagnose-Werkzeug (**Formula Timer**), das exakt misst, welche Formelspalte beim Laden oder Editieren Zeit frisst.

### 1.5 CSV-Import, Templates und Logik-Ebenen
- Schneller Einstieg über Excel/CSV-Import (inkl. Typ-Erkennung) und Templates.
- **Teable** kombiniert 1:1-Mapping auf physische PostgreSQL-Tabellen mit virtualisiertem Grid-Rendering und SQL-Query-Pushdown.

---

## 2. Was Nutzer konkret im Alltag LIEBEN

1. **Sofortige „Custom Software“ ohne Boilerplate:** Passgenaue Werkzeuge (CRM, Inventar, Auftragsverwaltung, Forschung) in Stunden statt Wochen.
2. **Der „Linked-Records-Aha-Moment“:** Daten einmal pflegen, überall aktuell halten.
3. **Single Source of Truth für verschiedene Ansichten:** Grid, Kanban, Timeline und Dashboard auf denselben Datensätzen.
4. **Kombination aus Kontext und Struktur:** *„Notion is where we think; Airtable is where we compute.“*
5. **Reaktive Master-Detail-Ansichten (Grist):** Ohne Seitenwechsel oder Modals links durchklicken und rechts Details + Untertabellen sehen.
6. **Coda-Buttons im Tagesgeschäft:** Wiederkehrende mehrstufige Abläufe auf einen Klick legen.
7. **Datenhoheit bei SQLite-Tools (Grist):** Standard-SQLite-Dateien jederzeit extern inspizierbar und sicherbar.
8. **Teables gefühlte Grid-Geschwindigkeit** selbst bei großen Tabellen.

---

## 3. Was Nutzer HASSEN — und wo harte Grenzen liegen

### 3.1 Künstliche Row-/Record-Limits und Paywalls
- **Airtable:** Kumulative Limits pro Base (Free: **1.000 Records**, Team $20/Seat: **50.000**, Business $45/Seat: **125.000**, Enterprise: 500k+, HyperDB erst als Enterprise-Add-on). Hartes **API-Limit von 5 req/s pro Base** in *allen* Tarifen.
- **SmartSuite:** 5.000 Records (Team, min. 3 Seats), 100.000 (Pro, min. 5 Seats), 400.000 (Enterprise, min. 10 Seats).
- **Grist Cloud:** Free 5.000 Zeilen, Pro 100.000 Zeilen pro Dokument.
- **Baserow (Self-Hosted-Paywall):** Selbst beim eigenen Hosting sind Standard-Views (**Kanban, Kalender, Timeline**), Zeilenfärbung und feingranulare Rechte hinter bezahlten Lizenzen gesperrt.

### 3.2 Performance-Einbrüche und Architektur-Flaschenhälse
- **Notion Databases:** Bricht häufig schon bei wenigen hundert bis 1.000–2.000 Zeilen ein (Block-pro-Zeile-Architektur, 100-Zeilen-Chunks, Layout-Sprünge, hoher RAM-Verbrauch).
- **Coda:** Mehrsekündige UI-Freezes beim Tippen ab einigen tausend Zeilen und verschachtelten Formeln; Nutzer bauen manuelle „Archiv-Tabellen“.
- **Airtable:** Ab ca. 100k–250k Records oder komplexen Rollup-Ketten spürbar träge; Lookups laufen teils in Timeouts.
- **Grist (Die „20-MB-RAM-Falle“):** Lädt das aktive SQLite-Dokument **vollständig in den RAM** für die Python-Data-Engine. Grist selbst nennt **20 MB (~100k Zeilen)** als Richtwert; ab 50–100 MB steigen Ladezeiten, RAM-Spitzen und Formel-Neuberechnungen stark an.
- **Baserow:** Schwerer Multi-Container-Stack (Django, PostgreSQL, Celery, Redis), hoher RAM-Verbrauch auf kleinen VPS.
- **NocoDB:** Im SQLite-Betrieb degradieren Concurrency und Tabellen > 100k Zeilen; zudem Export-/Pagination-Grenzen.

### 3.3 Cloud-Zwang und kaputte Offline-Modi
- Airtable, Coda, SmartSuite, Baserow, NocoDB und Teable sind ohne stabiles Netz faktisch unbenutzbar.
- **Notions Offline-Modus (Mitte 2025) als abschreckendes Beispiel:** Im Free-Plan manuell Seite für Seite aktivierbar; Paid cacht nur 20 letzte + 20 favorisierte Seiten; keine Synchronisation des Offline-Status zwischen Geräten; Unterseiten fehlen; **hartes 50-Zeilen-Limit** für Datenbanken (nur erste View); Linked Views, Formeln und Buttons brechen.

### 3.4 Preissprünge, Account-Risiken und Open-Source-Vertrauensbrüche (2024–2026)
- **Airtable:** Abschaffung des Plus-Tarifs (Preisverdopplung bis -verdreifachung) sowie Ende 2025 Wegfall anteiliger Gutschriften (Prorated Credits) bei Downgrades → massiver Backlash auf `r/Airtable`.
- **Coda → Grammarly → Superhuman Docs (Ende 2024–2026):** Übernahme, Abrechnungs-Chaos unter neuem Namen mit Chargebacks und daraus folgenden automatisierten Kontosperrungen/Datenverlusten sowie aufgezwungener KI-Fokus.
- **NocoDB (Januar 2026):** Lizenzwechsel von **AGPL-3.0** auf **Sustainable Use License (SUL v1.0, Fair-Code, nicht OSI)** → deutlicher Vertrauensverlust in `r/selfhosted`.
- **Grist (August/September 2026, v1.7.18):** Verschiebung von OIDC/SAML-SSO aus Apache-2.0 `grist-core` in proprietäres `grist-ee` („SSO Tax“-Debatte).

### 3.5 Schwache Formular-Layouts im Vergleich zu FileMaker / Ninox / MS Access
- Native Formulare in Airtable, Notion, Baserow und NocoDB erfassen immer nur **eine Tabelle** — kein Auftrag + Auftragspositionen inline in einer Maske.
- Airtable-Nutzer müssen teure Dritt-Tools (**Fillout, Jotform, Tally**) vorschalten.
- Kaum brauchbare Druck-/Rechnungs-/Etiketten-Layouts.

### 3.6 Schlechte Mobile-Apps
- Grist, Baserow, NocoDB und Teable bieten keine nativen, offline-fähigen Mobile-Apps.
- Airtable und Notion Mobile gelten als Nachgedanken (doppelte Interfaces nötig, kein stabiler Offline-Feldeinsatz, hohe Latenz).

### 3.7 Fehlende echte Datenintegrität, brüchige Migrationen & schwache Exports
- **„Fake Primary Field“ (Airtable & Notion):** Erste Spalte erzwingt keine Eindeutigkeit → Duplikate brechen Verknüpfungen und CSV-Imports („first-met record“).
- **Fehlende referentielle Integrität:** Keine echten `ON DELETE RESTRICT / CASCADE / SET NULL`-Regeln oder Transaktionsgrenzen mit Abhängigkeitsvorschau.
- **Verlustbehaftete Exports & CSV-Frust:** Notions Markdown-/CSV-Exports verlieren Relationen/Views/Formeln; Airtable strich zeitweise wichtige CSV-Merge-Optionen; Grists unveränderliche interne Row-IDs erschweren Legacy-Imports.
- **NocoDB Metadaten-Desync:** Getrennte Metadaten-DB (`NC_DB`) vs. eigentliche SQL-DB führt bei direkten Schema-Änderungen regelmäßig zu kaputten Views und Upgrade-Regressionen (z. B. `v2026.12.0`).

---

## 4. Konkrete Learnings und Warnungen für Skra

### Unbedingt übernehmen
1. **Atomare SQLite-Katalog-Integration (wie Grist, ohne NocoDB-Desync):** Metadaten (`_skra_*`) und echte physische Nutzertabellen in derselben SQLite-Datei (bereits in ADR-0002 verankert).
2. **SQL-Query-Pushdown + Virtualisierung (wie Teable, aber auf SQLite + Rust):** Filtern, Sortieren, Gruppieren, Paginieren und Standard-Rollups laufen über echte SQLite-Indizes statt im RAM.
3. **Grist-Highlights adaptieren:**
   - **Widget-Linking („Select By“)** für reaktive Master-Detail-Dashboards ohne Code.
   - **Trigger-Formeln** (schreibend bei Create/Update für Normalisierung/Defaults) sauber getrennt von dynamischen Berechnungsfeldern.
   - **Summary-Views (`GROUP BY`)** direkt aus SQLite.
   - **Formula-/Script-Profiler (analog Grist Formula Timer)** als eingebautes Diagnose-Panel für langsame Formeln/Queries.
4. **Master-Detail-Formulare mit eingebetteten Untertabellen** (schließt die größte Lücke gegenüber Ninox/FileMaker).
5. **Action-Buttons (wie Coda)** direkt an sandboxed JS-Skripte und Rust-Commands bindbar.

### Kritische Warnungen
1. **Die Grist-20-MB-RAM-Falle vermeiden:** Niemals die ganze DB in den RAM laden — materialisierte Formelspalten + inkrementeller DAG + Keyset-Pagination (bereits in ADR-0001/0004).
2. **Zwei-Stufen-Logik statt reinem Code-Zwang:** 80 % der Alltagsfälle (Filter, Rollups, Lookups, Validierungen, bedingte Formatierung, einfache Formeln) müssen **100 % visuell/no-code** funktionieren; JS bleibt die saubere Power-User-Schicht.
3. **Echte optionale `UNIQUE`-Constraints (auch mehrspaltig) & `ON DELETE`-Regeln mit Vorschau** statt „Fake Primary Field“.
4. **Erstklassiger CSV-/Excel-Import mit Upsert/Merge** über frei wählbare Match-Spalten und automatischer FK-Auflösung.
5. **Verlässliches Apache-2.0 ohne künstliche Limits oder View-Paywalls** als starker Vertrauensvorteil im Markt 2026.

---

## 5. Quellen & Referenzen
- Airtable Pricing & Support (`airtable.com/pricing`, `support.airtable.com`), `r/Airtable` (2024–2026).
- Notion Offline-Doku (`notion.help/help/use-notion-pages-offline`), `r/Notion` (2024–2026).
- Grist (`github.com/gristlabs/grist-core`, `grist-desktop`, `support.getgrist.com/limits/`, `formula-timer/`, `linking-widgets/`, `formulas/`, `access-rules/`, `community.getgrist.com`).
- Baserow (`github.com/baserow/baserow`), NocoDB (`github.com/nocodb/nocodb` inkl. SUL-Lizenzwechsel Jan 2026 & Issues), Teable (`github.com/teableio/teable`), SmartSuite (`smartsuite.com/pricing`), Coda / Superhuman Docs (`r/codaio`, Hacker News, `r/selfhosted`).
