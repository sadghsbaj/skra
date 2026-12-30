# 09 — App Shell, Macro Layout, Navigation & Motion Grammar

Verbindliche Makro-Shell-Spezifikation für **Desktop (`apps/desktop`, GPUI)** und **Android (`apps/android`, Kotlin/Compose M3 Expressive + Navigation 3)** — noch ohne Datensatz-Editing-Details (folgt separat).

---

## 1. Informationsarchitektur & Grundmodell

Ein identisches mentales Modell auf allen Plattformen:

```text
Datenbank (.skra-Bundle)         <-- 1 Datenbank pro Desktop-Fenster (beliebig viele Fenster)
├── Tabellen                     <-- Relationen (1:N, N:M, Komposition) ausschließlich innerhalb derselben DB
│   ├── Untertabellen            <-- Technisch normale Tabellen mit `RelationKind::Composition1ToN` (`FormItemKind::Subtable`)
│   └── Ansichten (Views)        <-- Tabelle, Kanban, Kalender, Galerie, Formular (hängen direkt an 1 Tabelle)
├── Dashboards                   <-- Eigenständige tabellenübergreifende Seiten (KPI-Cards, Charts, gekoppelte Widgets)
├── Reports / Dokumente          <-- Typst-Vorlagen (Rechnungen, Etiketten, Listen)
└── Skripte & Automation         <-- QuickJS-ng Action-Skripte & Trigger
```

### Bewusste Architektur-Grenzen
- **Keine DB-übergreifenden Live-Relationen:** Jede `.skra`-Datenbank bleibt ein eigenständiges, portierbares, separat syncbares Paket (Austausch zwischen DBs über Import/Export oder `skra-action`/CLI).
- **Untertabellen ohne Sonder-Hack:** Untertabellen sind echte Tabellen mit `Composition1ToN`-Beziehung (z. B. *Rechnung → Positionen* mit `Cascade`). In der Seitenleiste lassen sich reine Kompositions-Untertabellen standardmäßig kompakt/ausgeblendet halten, damit sie die Hauptliste nicht aufblähen; in der UI max. 1 visuelle Ebene (keine unendlich verschachtelten Tabellen-Bäume).
- **Keine lokale Benutzer-/Rechteverwaltung:** Ohne eigenen Server wäre ein lokales Rollen-/Login-System über geteilte SQLite-/Cloud-Dateien nur Scheinsicherheit. Asynchrone Nutzung über mehrere Geräte (oder Vertrauenspersonen mit gemeinsamem Sync-Key) läuft ehrlich über CRDT-/HLC-Sync (`node_id`) und Konflikt-Historie.
- **100 % Opt-in für KI & externe Schnittstellen:**
  - **KI:** Standardmäßig aus. Solange deaktiviert, erscheint nirgendwo in der Oberfläche ein KI-Button, KI-Icon oder Hinweis.
  - **Schnittstellen:** Lokale `skra` CLI funktioniert auf lokale Dateien; aktive externe Endpunkte (Local HTTP Server, MCP-Schreibzugriff, Android Tasker/Automation) sind standardmäßig **aus** und werden explizit in den Settings eingeschaltet (siehe [08-automation-cli-ipc-and-mcp.md](08-automation-cli-ipc-and-mcp.md)).

---

## 2. Visuelle Sprache der Shell: Flächen, Weißraum & Squircles

- **Unified Shell + Inset Workspace Frame (Linear/Arc-Prinzip, ohne Trennlinien):** Fenster-Grundfläche und linke Desktop-Sidebar teilen sich denselben ruhigen Grundton (keine schwebende Sidebar-Box, kein harter Farb-Balken, keine Trennlinie). Der Arbeitsbereich rechts sitzt als sanft abgerundetes Super-Ellipsen-Workspace-Panel darin (`10 px` Inset), und die Arbeits-Elemente im Main-Bereich (Karten, Dashboard-Widgets, Popovers, Modals) ruhen darauf. Ausnahme: Im **High-Contrast-Modus** schalten sich klare Rahmen für Barrierefreiheit hinzu.
- **Squircles (Super-Ellipsen) auf beiden Plattformen:**
  - **Desktop (GPUI):** Eigener GPU-Bézier-Helper (ohne externe Library) für Inseln, Cards, Buttons, Menüs und Modals.
  - **Android (Compose):** Einheitliche `SquircleShape` für Cards, Container, Sheets, Buttons und (wo stimmig) FAB, harmonisch kombiniert mit Material 3 Expressive.
- **Frosted Glass:**
  - **Desktop:** Datenflächen und interne Overlays immer 100 % solid; optionales OS-Fenster-/Sidebar-Backdrop-Setting (`Solid` [Default] | `Sidebar` | `FullWindow`).
  - **Android:** Grundflächen immer solid; schwebende Leisten, Menüs und Sheets nutzen dezentes, kontraststarkes Frosted Glass (`haze`, nicht übertrieben durchscheinend), das bei `Contrast = High` oder API < 31 automatisch auf solid zurückfällt.
- **App-eigene Skalierung (`uiScale`):** Standard = `System` (OS-DPI / Android-Font-Scale), plus manuelle Stufen (`85 %`, `90 %`, `100 %`, `110 %`, `125 %`) auf Desktop **und** Android.

---

## 3. Desktop-Window-Chrome, Titlebar & Tabs

### Konfigurierbare Titlebar (`AppPreferences.windowChrome`)
- **Keine Tabs in der Titlebar:** Tabs sitzen als eigene schlanke Leiste **unter** der Titlebar (bzw. ganz oben im Modus `Borderless`), um eine ruhige App-Optik statt Browser-Look zu wahren.
- **3 Modi:**
  1. **`Integrated`** *(Standard auf macOS, Windows, GNOME/KDE Floating)*: Schlanke App-Kopfzeile im Skra-Look (macOS native Ampel links, Windows native Win11-Buttons + Snap-Layouts rechts, Linux OS-Button-Reihenfolge).
  2. **`Native`**: Betriebssystem zeichnet seine Standard-Titelleiste; Skra zeichnet keine eigenen Fenster-Buttons.
  3. **`Borderless`** *(Auto-Default auf Tiling-WMs wie **Hyprland, Sway, Niri, i3** — erkannt über Wayland `Tiled`-State / `WmCapabilities` + `XDG_CURRENT_DESKTOP`, jederzeit in Settings überschreibbar)*: **0 px** Titlebar, keine OS-Buttons, keine Schatten/Rundungen an getilten Kanten.
- **Schutz gegen verlorene Controls:** Ist im `Borderless`-Modus zusätzlich die Sidebar zugeklappt, erscheint der DB-Switcher automatisch als kompakter Chip in der obersten Leiste (oder Statusleiste). Leere `<flex-1>`-Spacer behalten `WindowControlArea::Drag` für Floating-Fenster (`Super+V`). Ein laufendes Tier-2-AI-Approval erscheint immer als nicht-blockierendes Banner im `Root`-Layer.

---

## 4. Kern-Zonen & Responsive Skalierung (Phone → Ultrawide)

### Desktop-Zonen (1 Sidebar, 1 Tab-Zeile, max. 2–3 Panes)
- **Linke Seitenleiste (komplett einfahrbar, kein Icon-Rail):**
  - Per Drag in der Breite anpassbar (`184–360 px` Hard-Cap, nie Prozent).
  - **Progressive Disclosure:** Keine leeren Sektionen am Anfang — `Favoriten`, `Dashboards`, `Reports` und `Skripte` erscheinen erst, wenn Inhalte existieren (Anlegen über kompaktes `+ Neu ▾`).
  - **Anpassbar:** Sektionen lassen sich über einen kleinen „Anpassen“-Modus direkt in der Sidebar per Drag umsortieren oder ausblenden (Reset in Settings).
  - **Views im Tabellen-Header statt als Baum in der Sidebar:** Views einer Tabelle liegen oben an der geöffneten Tabelle als Leiste/Dropdown (**mit automatischer Live-Suche** ab `>= 6` Views). Einzelne Lieblings-Views können flach in den Sidebar-Favoriten angepinnt werden.
  - **Aufmerksamkeits-Slot (über Footer, `0 px` wenn alles ok):** Zeigt ausschließlich akute Punkte (`Sync-Konflikte`, `Sync-Shield`, `KI-Freigabe`).
  - **Tabellen-Header:** Enthält schnellen 1-Klick-Wechsel **`Daten ↔ Struktur`**.
- **Arbeitsbereich (Mitte):** 1 Pane Standard; auf Standard-Desktop bis 2 Split-Panes, ab Ultrawide (`>= 1800 px`) bis 3 Split-Panes. Mindest-Fenstergröße **`600×480`** für sauberes Half-Screen-Tiling.
  - **Ultrawide-Schutz:** Tabellen/Kanban/ER-Graph nutzen volle Breite (ohne Spalten künstlich zu strecken); Dashboards bis `1920 px` zentriert (optional „Full-Bleed“); Settings/Formulare max. `760 px` zentriert (`MasterDetail` max. `1440 px`); Empty States max. `480 px`.
  - **Strikte Trennung `userIntent` vs. `effectiveLayout`:** Temporäres Kleinerziehen überschreibt nie die gespeicherte Sidebar-/Split-Einstellung; bei schmalen Fenstern (`< 1120 px`) schließen sich gedockte Sidebar und rechter Drawer gegenseitig aus (Drawer wird sauber zum Overlay-Sheet), damit Tabellen nie zerquetscht werden.
- **Rechter Drawer (1 einziger, kontextbezogen):** Eigenschaften, Filter-Builder, Formel-Profiler, Sync-/Audit-Log. Gedockt ab `>= 1200 px`, sonst Overlay-Sheet.
- **Statusleiste unten (Desktop, `24 px`):** Zeigt nur relevante Infos (optionaler DB-Farbpunkt, Zeilen-/Filterzahl, Abfragezeit, Sync-Punkt). **Jedes Element einzeln ein-/ausblendbar und umsortierbar** (sowie komplette Leiste ausblendbar).

### Android-Mapping (Phone → Tablet → Galaxy Tab DeX → Googlebook)
- **Smartphone (`< 600 dp`):** Untere Navigationsleiste (3–4 Punkte mit klaren Labels: `Daten`, `Dashboards` [nur wenn vorhanden], `Suche`, `Workspace`) + **Bottom-Sheets** für erweiterte Menüs/Drawer.
- **Floating Action Button (FAB):** Gezielt dort, wo „Neuer Eintrag“ die Hauptaktion ist (Tabelle, Kanban, Dashboard-Liste; klappt beim Scrollen weg) — **nicht** in Settings, Suche oder Detail-Ansichten.
- **Tablet / DeX / Googlebook (`>= 600 dp`):** Adaptives `NavigationSuiteScaffold` + Nav3 `SceneStrategies` (`ListDetail` / `SupportingPane`) + `movableContentOf` um den `NavDisplay`, sodass freies Fenster-Resize (`412 ↔ 1100 dp`) keinerlei Scroll- oder Drawer-State verliert. Respektiert `WindowInsets.safeDrawing` (inkl. `captionBar`) und `PRECISE_POINTER` (Hover, Tooltips, Rechtsklick, Shortcuts).

### Einheitliche Command Palette (`Ctrl/Cmd+K`) — Shared Rust Core
- **Eine** zentrale Suche für alles (Tabellen, Views, Dashboards, FTS5-Datensätze, Aktionen, Settings) auf **Desktop UND Android** (inkl. Hardware-Tastatur am Tablet/Googlebook).
- Such-, Fuzzy- und Frecency-Ranking-Logik lebt **einmal zentral in Rust** (`skra-query`/`skra-action`), die Clients rendern nur die fertige Liste.

---

## 5. Overlay-, Settings-, Lösch- & Animations-Grammatik

- **Keine verschachtelten Modals (harte Regel):** Komplexe Abläufe (Import-Assistent, DB-Erstellung) nutzen gestufte Schritte innerhalb *eines* Containers oder eine eigene View — niemals Dialog-über-Dialog.
- **Settings (`Ctrl/Cmd+,`):** **Eigener Vollbild-Tab** (Desktop) bzw. eigene Nav3-Route (Android), kein Popup-Modal. Links klar getrennt in **`Diese Datenbank` (gesynct)** und **`App & Gerät` (lokal, alle Fenster)**, mit Instant-Save, Suchfeld und Live-Broadcast an alle offenen Fenster.
- **3-stufiges Lösch-Muster (konsistent & reibungsarm):**
  1. **Schnelle Daten-Löschung** (Zeile, Datensatz, Link): **Sofortiges Soft-Delete + Undo-Toast** (null Unterbrechung im Flow).
  2. **Mittlere Struktur-Löschung** (gespeicherte View, Dashboard-Widget, Filter-Preset): **Inline-Morph am Button** (*„Löschen“ → „Wirklich löschen?“* direkt am Button) — kein Modal.
  3. **Kritische / endgültige Löschung** (ganze Tabelle purgen, ganze Datenbank löschen, Sync-Keys entfernen): **Modal mit „Gedrückt halten zum Löschen“ (~1,5 s mit Fortschritts-Animation)** statt nervigem Namen-Abtippen.
- **Overlay-Hintergrund:**
  - Standard: schlichtes Abdunkeln (Scrim: leicht bei Drawer/Command-Palette, mittel bei Modals).
  - Bei kritischen Lösch-Modals auf **Android** optional zusätzlich dezenter Hintergrund-Blur (`haze`) für vollen Fokus; auf **Desktop (GPUI)** technisch bedingt flacher dunkler Scrim + fokussierte Squircle-Card.
- **Animations-Sprache (respektiert `Reduced Motion` immer):**
  - **Standard-Übergänge (Tabs, Views, Settings):** Knackige **Cubic-Bezier-Kurven** (~180–260 ms) aus leichtem Offset/Scale + Fade; **gemeinsame Layout-Rahmen bleiben ruhig stehen**, nur der Inhalt wechselt.
  - **Springs gezielt:** Dort, wo echte Physik/Unterbrechbarkeit zählt (Drawer, Drag & Drop, Collapsible, Hold-to-Delete).
  - **Stagger (30–40 ms):** Nur dezent bei kleinen Gruppen (z. B. 4–8 aufgeklappte Einträge oder Dashboard-Karten), niemals bei langen Datenlisten.
