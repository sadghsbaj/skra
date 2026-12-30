# 10 — Record Editing, Input Grammar, Validation & Subtables

Verbindliche Spezifikation für das Anlegen, Bearbeiten, Validieren und Verketten von Datensätzen auf **Desktop (`apps/desktop`, GPUI)** und **Android (`apps/android`, Kotlin/Compose M3 Expressive + Navigation 3)** — aufbauend auf [09-shell-and-macro-layout.md](09-shell-and-macro-layout.md) und `skra-action`.

---

## 1. Editing-Flächen & Plattform-Adaption

### Desktop (GPUI) — 4 verzahnte Flächen
1. **Direktes Tabellen-Grid:** Virtualisiertes High-Density-Grid für schnelle Reihen- und Zellen-Eingaben.
2. **Live-synchronisierter rechter Detail-Drawer (`Leertaste`, `420–560 px`):** Zeigt den aktuell markierten Datensatz. Navigiert der Nutzer im Grid mit `↑`/`↓`, aktualisiert sich der Drawer verzögerungsfrei auf die neue Zeile.
3. **Vollbild-Formular-Tab (`Ctrl/Cmd+Shift+Enter`):** Ruhige Formularansicht (max. `760 px` zentriert; `1440 px` bei Master-Detail) mit direkter `Vorheriger`/`Nächster`-Navigation für datenintensive Datensätze und lange Texte.
4. **Schnellanlage:** Inline-Ghost-Row (`+`) direkt am Tabellenende sowie globales Quick-Add (`Ctrl/Cmd+Shift+N` oder `Ctrl+K`).

### Android (Kotlin / Compose M3 Expressive + Navigation 3)
- **Smartphone (`< 600 dp`):**
  - Standardmäßig adaptive **Card-/Listenansicht** (kein erzwungenes Mini-Excel auf 390 dp). Auf Cards sind **1-Tap-Mikro-Edits** direkt möglich (`Boolean`-Checkbox, primäre `SingleSelect`-Status-Pill).
  - Tippen auf eine Card öffnet eine **sofort bearbeitbare Vollbild-Datensatz-Route** (Nav3) — **kein** extra „Bearbeiten“-Umschalter.
  - **FAB → Quick-Add-Bottom-Sheet:** Ein einzelnes Sheet mit `imePadding()`-Feld-Chips, `+ Weiterer`-Modus für schnelle Serien-Erfassung und gestuften In-Place-Pickern (**keine** verschachtelten Modals).
  - **Gesten:** Swipe-Links = Tier-1-Soft-Delete + Undo-Snackbar; Swipe-Rechts = primäre Quick-Action; Long-Press = Multi-Select + `HorizontalFloatingToolbar` am unteren Rand.
- **Tablet / DeX / Googlebook (`>= 600 dp`):**
  - Automatische reaktive Erkennung von Touch, `PRECISE_POINTER` (Maus/Trackpad/Tastatur) und S-Pen-Handschrift ohne manuellen Modus-Umschalter.
  - Nav3 `ListDetailSceneStrategy` + `movableContentOf` für ruckelfreies Master-Detail-Editing beim Fenster-Resize.

---

## 2. Eingabe- & Klick-Grammatik (Maus, Tastatur, Touch)

### Formular & Detail-Drawer (alle Plattformen)
- **Immer 1 Klick / 1 Tap = direkt bearbeiten.** Ein Klick in ein Text-, Zahlen- oder Auswahlfeld setzt sofort den Cursor bzw. öffnet den Picker.

### Tabellen-Grid — Maus (Hybrid-Regel)
Reines 1-Klick-sofort-Cursor auf jeder Zelle zerstört `Ctrl+C`, `Entf`, `Leertaste` (Inspector) und Drag-Range-Selektion. Deshalb gilt im Grid:
- **Checkbox (`Boolean`):** **1 Klick** direkt aufs Kästchen schaltet sofort um.
- **Text / Zahl / Währung / Prozent / E-Mail / URL / Telefon:** **1 Klick** markiert die Zelle. **Sobald der Nutzer einfach lostippt**, startet sofort der Editiermodus (kein Doppelklick zum Tippen nötig). **Doppelklick**, `Enter` oder `F2` öffnen den Cursor im bestehenden Text.
- **Picker (`SingleSelect`, `MultiSelect`, `Date`, `DateTime`, `Relation`):** **1 Klick** markiert die Zelle; **1 Klick direkt auf Pill/Chevron-Trigger**, ein **2. Klick auf die bereits markierte Zelle** oder `Enter`/`Leertaste` öffnen den Picker sofort.

### Tabellen-Grid — Touch (Tablet & optionales Mobile-Grid)
- Konsequent **1. Tap = Zelle/Zeile markieren & Inspector aktualisieren** (verhindert versehentliches Aufpoppen der Tastatur beim Scrollen), **2. Tap = bearbeiten**.

### Tastatur-Navigation & Row Pinning
- **Tastatur:** `Tab`/`Shift+Tab` (Commit + nächste/vorherige Spalte, an letzter Spalte Zeilenumbruch), `Enter` (Commit + eine Zeile nach unten), `Shift+Enter` (Zeilenumbruch in Langtext), `Esc` (Zellen-Edit verwerfen; zweites `Esc` schließt Drawer/Auswahl), `Ctrl/Cmd+D` (Wert der Zelle darüber übernehmen), `Ctrl/Cmd+;` (aktuelles Datum einsetzen).
- **Row Pinning:** Fällt eine gerade bearbeitete Zeile durch eine Änderung aus dem aktiven Filter oder ändert ihre Sortierposition, bleibt sie ruhig an ihrer visuellen Stelle verankert (mit dezentem Indikator), bis der Fokus die Zeile verlässt — kein Wegspringen mitten beim `Tab`-Wechsel.

---

## 3. Feld-Picker, Rechenausdrücke & Cursor-Stabilität

### Schnelle Picker
- **`SingleSelect`:** Tippen filtert live, `Enter` übernimmt & schließt (Mobile: 2-Tap-Regel — Feld antippen, Option antippen schließt sofort).
- **`MultiSelect`:** Bleibt zum Mehrfach-Toggeln offen (`Esc` oder Fokus-Verlust schließt).
- **`Date` / `DateTime`:** Deterministischer DE/EN-Parser (`heute`, `morgen`, `+7d`, `15.3`) mit Live-Vorschau + kompaktem Kalender-Popup.
- **`Relation`:** Zeigt Primärwert + 1–2 Kontextspalten + direktes `+ Neu` im Picker.

### Inline-Rechenausdrücke in Zahlenfeldern (`Integer`, `Decimal`, `Currency`, `Percent`)
- **Shared Core-Evaluator:** ~120–150 Zeilen reiner Rust-Parser auf Basis von exaktem `Decimal` (keine `f64`-Rundungsfehler, kein QuickJS-Overhead, 100 % identisch auf Desktop und Android).
- **Strikte Grenze:** Ausschließlich Grundrechenarten (`+`, `-`, `*`, `/`) und Klammern `()`. **Keine** Variablen, **keine** Zellreferenzen, **keine** Funktionen. Gespeichert wird immer der **berechnete Endwert**, nicht der Ausdruck.
- **Locale & Edge Cases:**
  1. Tausender- und Dezimaltrennzeichen richten sich nach dem aktiven `Locale` (`1.200,50 + 19,50` in DE vs. `1,200.50 + 19.50` in EN).
  2. Negative Zahlen (`-50`) bleiben normale Werte; erst ein Operator (`-50+10`) oder führendes `=` (`=-50`) aktiviert den Rechner.
  3. Division durch `0`, offene Klammern oder Überlauf scheitern fail-closed beim Commit mit kurzem Hinweis — die Eingabe wird nie gelöscht.

### Cursor- & Layout-Stabilität (kein Springen beim Hineinklicken)
- **Identische Geometrie:** Anzeige- und Editiermodus einer Zelle teilen exakt dieselbe Schriftgröße, `tabular-nums`, horizontale Ausrichtung (Zahlen/Währung rechtsbündig) und Innenabstände, damit Ziffern beim Aktivieren auf derselben Baseline bleiben.
- **Stationäre Affix-Slots:** Einheiten und Währungssymbole (`€`, `%`) sitzen in einem festen, ruhigen Rand-Slot außerhalb des editierbaren Textbereichs — beim Klick auf `1.200,50 €` bleibt `€` unbewegt stehen, während der Cursor sauber in `1200,50` landet.
- **Shift-freie Rechen-Vorschau:** Sobald ein Rechenausdruck erkannt wird, erscheint die Live-Vorschau (`= 142,80`) als schwebende bzw. an der Feldkante angedockte Mikro-Pill **ohne Layout-Shift** (kurzer 120-ms-Fade/Slide; unter `Reduced Motion` nur Fade), sodass Ausdruck und Cursor niemals verschoben werden.

### Abgrenzung zu Formel-/Rollup-Spalten & Konstanten
- **Berechnete Spalten (`Formula`, `Rollup`):** Visuell klar, aber unaufdringlich gekennzeichnet (**`fx`** bzw. **`Σ`**, `tabular-nums`), im Grid **read-only, aber markier- und kopierbar**. Ein Klick auf eine Formelzelle expandiert niemals rohen Formel-Code in der engen Zelle — Formelbearbeitung erfolgt ausschließlich im Spalten-Editor / Formel-Panel.
- **Gezieltes In-Place-Update:** Bei Neuberechnung über den Formel-DAG patchen nur die betroffenen Zellen mit einem kurzen, ruhigen Highlight-Pulse (kein Voll-Tabellen-Redraw).
- **Reaktive Datenbank-/Tabellen-Konstanten** (z. B. zentraler MwSt.-Satz) gehören ausschließlich in die **Formel-/Skript-Schicht** (`skra-script`-DAG, perspektivisch als DB-Parameter) — niemals in statische Inline-Rechenfelder, damit keine falsche Reaktivität vorgetäuscht wird.

---

## 4. Speicher-Lebenszyklus, Validierung, Pulse-Feedback & Konflikte

### Auto-Save + bedingter lokaler Draft
- **Bestehende Datensätze:** Auto-Save bei Commit/Fokus-Verlust. Bei langen Textfeldern zusätzlich `600–800 ms` Idle-Debounce + erzwungener Flush bei Blur oder App-Pause.
- **Neue Datensätze:**
  - Ohne unerfüllte `Enforcement::Hard`-Pflichtfelder: sofortiges Einfügen; bricht der Nutzer mit `Esc` ab, ohne einen Wert geändert zu haben, wird der unberührte Datensatz lautlos verworfen.
  - Mit offenen `Enforcement::Hard`-Pflichtfeldern: lokaler Draft-Zustand bis zum bewussten Abschluss, damit keine kaputten Halb-Zeilen in der DB oder im Sync-OpLog entstehen.

### Validierung & animierter Pulse-Effekt
Grundregel: **„Erst beim Bestätigen prüfen, beim Tippen sofort beruhigen.“**
- **Ruhezustand & während des Tippens:** Keine roten Rahmen oder Fehlertexte während man noch tippt. Pflichtfelder sind lediglich ruhig markiert (dezentes `*` am Label).
- **Bei ungültigem Commit / fehlendem Pflichtfeld:**
  - **Animierter Pulse-Effekt:** 1–2 kurze, saubere Ring-/Glow-Pulse (~400 ms) direkt am betroffenen Feld — semantisches **Rot** bei `Enforcement::Hard` (blockiert Speichern), **Amber/Orange** bei `Enforcement::Soft` (Hinweis, Speichern bleibt erlaubt). Nach dem Pulse beruhigt sich das Feld in einen dezenten Rahmen + einzeilige Erklärung direkt unter dem Feld.
  - **`Reduced Motion`:** Ersetzt den Pulse durch einen ruhigen `150 ms`-Opacity-Fade auf Rahmen und Hinweis.
  - **Sofortige Beruhigung:** Sobald der Nutzer im Feld weiter tippt, stoppt der Pulse und der Warnzustand blendet sich zurück.

### Zweistufiges Undo & OCC-Konfliktbehandlung
- **Zweistufiges Undo:** Während eine Zelle aktiv im Texteditor ist, greift lokales Text-Undo (`Ctrl/Cmd+Z`). Nach Commit greift das transaktionale DB-Undo über `_skra_undo_log` (`undo_own_tx`): 1 Zellen-Edit = 1 Undo; Bulk-Edit, Multi-Cell-Paste, Soft-Delete oder Action-Skript = 1 atomares Undo + Undo-Toast.
- **OCC-Sync-Konflikte (`_updated_at`):**
  - Hat Sync/CLI/MCP im Hintergrund eine **andere Spalte** derselben Zeile geändert: automatischer **Non-Overlapping Rebase** ohne Unterbrechung.
  - Nur bei echtem **Same-Cell-Konflikt**: nicht-modales Inline-Konflikt-Popover an der Zelle (*„Meins behalten“* / *„Neuen Stand übernehmen“*) — getippte Eingaben werden nie still überschrieben.

---

## 5. Untertabellen, Aktionen & Bulk-Editing

- **Untertabellen (`Composition1ToN`):**
  - In der Eltern-Tabelle kompakter Summary-Chip (z. B. `4 Positionen · 1.420,00 €`).
  - Im Detail-Drawer und Vollbild-Formular direkt **inline editierbare Mini-Tabelle** inkl. `+`-Ghost-Row sowie 1-Klick-Umschaltung auf **Master-Detail-Split** (`select_by`). Maximal 1 Breadcrumb-Ebene, keine verschachtelten Modals.
- **Aktionen (ruhiger Tabellen-Standard + optionale Action-Spalte):**
  - **Standard:** Keine feste Action-Spalte im Grid. Zugriff über Hover-Quick-Actions (Desktop), Rechtsklick-Kontextmenü, 1–2 angepinnte Buttons oben im Detail-Drawer/Formular und kontextbewusste `Ctrl+K` Command Palette.
  - **Optional:** Nutzer können pro View gezielt eine **Action-Button-Spalte** einblenden und an die gewünschte Position ziehen.
- **Bulk-Edit & Clipboard:**
  - Ab `>= 2` markierten Zeilen erscheint am unteren Rand eine schwebende Bulk-Leiste (*Feld für N Zeilen setzen*, *Duplizieren*, *Action ausführen*, *Soft-Delete*).
  - Rechteckiges TSV-Copy/Paste (kompatibel mit Excel/LibreOffice) und Bulk-Edits laufen atomar über `skra-action` (`batch.execute` / `record.update`).
