# ADR-0004: Scripting-Engine (QuickJS-ng), Sandbox, Formel-DAG, `.d.ts`-Codegen & Mobile-Effizienz

- **Status:** Accepted
- **Datum:** 2026-12-28
- **Entscheider:** Colin (Founder), Orchestrator (Architekt)
- **Bezug:** [ADR-0001](0001-stack-monorepo-and-rendering.md), [ADR-0002](0002-sqlite-data-model-and-migrations.md)

---

## Kontext

Skra benötigt Standard-JavaScript als Skript- und Formelsprache (für Nutzer und KI-Agenten), ohne die App durch unsichere Skripte (z. B. importierte `.skra`-Vorlagen oder fehlerhafte KI-Skripte) zu gefährden und ohne Performance oder Smartphone-Akku durch unnötige Neuberechnungen zu belasten.

---

## Entscheidungen

### 1. JavaScript-Engine: QuickJS-ng (`rquickjs`) hinter `ScriptRuntime`-Trait
- **Primäre Engine:** **QuickJS-ng** über `rquickjs` in `skra-script`, strikt gekapselt hinter dem bereits bestehenden `ScriptRuntime`-Trait.
- **Warum praktisch konkurrenzlos für Skra:**
  - Winziger Footprint (~500 KB), ~300 µs Kaltstart, ES2023+, identisches Verhalten auf Android, Linux, Windows und macOS.
  - **Reference Counting statt schwerem Tracing-GC:** Deterministische, sofortige Speicherfreigabe ohne GC-Pausen — ideal für mobile Geräte mit begrenztem RAM.
  - **Kein JIT:** 100 % kompatibel mit Androids W^X-Sicherheitsrichtlinien.
  - **Native Sandbox-Hooks:** Eingebaute Memory-, Stack- und Interrupt-Limits direkt auf Engine-Ebene.
- **Bytecode-Precompilation & Context-Pooling:** Formeln und Skripte werden beim Laden/Speichern einmalig in QuickJS-Bytecode kompiliert und gecacht; pro Worker-Thread wird ein sauber isolierter Context-Pool wiederverwendet, statt pro Zeile eine neue Runtime zu starten.

### 2. Dreistufiges Sandbox-Modell (Default-Deny)
Auch bei einer lokalen App ist Sandboxing Pflicht — wegen **geteilter `.skra`-Vorlagen** (Schutz vor Makro-RCE) und **fehlerhafter Nutzer-/KI-Skripte** (Endlosschleifen, OOM, Trigger-Zyklen):

1. **Stufe 1 — Formeln (strikt pure & read-only, immer aktiv):**
   - Kein Dateisystem-, Netzwerk-, Shell-, OS- oder `eval`-Zugriff; keine Web-APIs.
   - Strikte Ressourcenbudgets (Default-Richtwert: z. B. 4 MB RAM, 50 ms Timeout, begrenzter Stack via QuickJS Interrupt-Handler).
   - Ausschließlich Lesezugriff auf den aktuellen Datensatz und verknüpfte Relationen; null Schreibzugriff.
2. **Stufe 2 — Action-Skripte & Trigger (Button-Aktionen, `onSave`, Automations):**
   - Schreibzugriff ausschließlich über die **Skra-Command-Schicht** (`db.*`) innerhalb einer SQLite-Transaktion → automatische Validierung, OpLog-Protokollierung, Undo-Fähigkeit und sauberer `ROLLBACK` bei Fehler oder Timeout.
   - Höheres, aber fest begrenztes Budget (z. B. 32 MB RAM, 2 s Timeout) sowie hartes **Trigger-Re-Entrancy-Limit** (z. B. max. Tiefe 8 gegen Endlos-Trigger-Schleifen).
3. **Stufe 3 — Optionale explizite Capabilities (später, z. B. externe HTTP-Webhooks / BYOK-Aufrufe):**
   - Standardmäßig komplett deaktiviert. Muss pro Datenbank und Ziel-Domain sichtbar vom Nutzer freigegeben werden.
   - Beim Import fremder `.skra`-Archive werden enthaltene Skripte standardmäßig als **untrusted** markiert, bis der Nutzer sie explizit freigibt.

### 3. Formel-Abhängigkeitsgraph (DAG) & Auswertungsstrategie
- **Statische Abhängigkeitsanalyse (`skra-script`):** Beim Speichern einer Formel extrahiert Skra alle referenzierten Spalten und Relationen und pflegt einen gerichteten azyklischen Graphen (DAG).
- **Sofortige Zyklenerkennung:** Zirkuläre Abhängigkeiten (`A → B → A`) werden beim Speichern abgewiesen, nie erst zur Laufzeit.
- **Inkrementelle Neuberechnung:** Bei Änderung einer Zelle berechnet der DAG nur die tatsächlich betroffenen abhängigen Zellen in topologischer Reihenfolge neu — niemals die gesamte Tabelle.
- **Materialisiert vs. Volatil:**
  - **Deterministische Formeln** werden in Cache-Spalten materialisiert → `ORDER BY` und `WHERE` nutzen native SQLite-Indizes; beim Scrollen durch 100k Zeilen läuft **kein einziges JS**.
  - **Volatile Formeln** (z. B. `now()`, `today()`) werden als nicht-materialisierbar markiert und ausschließlich für den sichtbaren Viewport / on-demand berechnet (kein Hintergrund-Polling).
- **Optionaler Rust-Fast-Path (datengetrieben):** Wir starten bewusst mit einer einzigen Semantik-Engine (QuickJS-ng mit Bytecode-Cache), um JS-Semantik-Drift zu vermeiden. Erst wenn Benchmarks echte Hotspots bei Massen-Neuberechnungen zeigen, beschleunigen wir einfache reine Ausdrücke (Arithmetik, Vergleiche, Aggregations-Pushdown nach SQLite) über einen 100 % JS-äquivalenten Fast-Path.

### 4. First-Class `api_name` & Generierte `.d.ts`-Typdefinitionen
- **Entkopplung von UI-Label und Skript-Bezeichner:** Jede Tabelle und Spalte erhält zusätzlich zu `physical_name` (`t_<id>`/`c_<id>`) und `display_name` (frei, inkl. Leerzeichen/Umlaute) einen stabilen, validierten **`api_name`** (z. B. `netto_preis`).
  - Reine Umbenennungen des UI-Labels brechen damit **keine** Formeln oder Skripte.
  - Bewusste Änderungen am `api_name` melden im Migrations-Dry-Run (ADR-0002) exakt alle betroffenen Formeln und Skripte.
- **Deterministische `.d.ts`-Generierung (`skra-script` / `skra-cli`):**
  - Aus dem Katalog (`_skra_tables`, `_skra_columns`, `_skra_relations`, `SingleSelect`/`MultiSelect`-Optionen) generiert Skra automatisch vollständige TypeScript-Definitionen (inkl. Literal-Unions für Select-Optionen, typisierte Relation-Queries, `Decimal`-Typ und Sandbox-API).
  - Nutzbar für externe Chatbots (Copy/Export via UI & `skra schema types`), künftige BYOK-KI-Assistenten und Code-Completion im Skript-Editor.

### 5. Systemweite Performance- & Akku-Architektur (Mobile & Desktop)
1. **Strikt event-getrieben (0 % Idle-CPU):** Keine Hintergrund-Polling-Loops für UI, Formeln oder Sync. Im Ruhezustand verbraucht Skra keine CPU.
2. **Sofortige Cancellation:** Lange SQLite-Abfragen (`sqlite3_progress_handler`) und JS-Läufe (QuickJS Interrupt-Handler) brechen sofort ab, wenn der Nutzer weiterscrollt, die Eingabe ändert oder das Fenster schließt.
3. **Viewport-First & Bounding:** Tabellen und Listen laden ausschließlich keyset-paginierte Fenster (`MAX_PAGE_SIZE`); Thumbnails `< 64 KB` liegen inline in SQLite, große Bilder/PDFs werden nur on-demand gestreamt.
4. **Adaptive Android-Hintergrundhygiene:** LAN-Sync läuft nur bei geöffneter App; BYO-Cloud-Background-Sync nutzt ausschließlich Android `WorkManager` mit Akku-/Netzwerk-Constraints (keine WakeLocks, keine dauerhaften Foreground-Services).
5. **Continuous Benchmarking:** Kritische Pfade (100k-Row-Keyset-Scroll, Formel-DAG-Cascade, QuickJS-Batch-Eval, OpLog-Merge) werden ab Milestone 1 über reproduzierbare Criterion-Benchmarks abgesichert.

---

## Konsequenzen

- **Positiv:** Vollständige Standard-JS-Kompatibilität, Schutz gegen bösartige Vorlagen und Endlosschleifen, O(betroffene Zellen)-Formelupdates ohne Scroll-JS, extrem KI-freundliche `.d.ts`-Typen und niedrige Akku-/RAM-Last auf mobilen Geräten.
- **Trade-offs:** `rquickjs` bringt eine C-Dependency (QuickJS-ng) in den NDK-Cross-Compile-Build — dies wird frühzeitig über CI-Cross-Compile-Checks für `aarch64-linux-android` und `x86_64-linux-android` abgesichert.
