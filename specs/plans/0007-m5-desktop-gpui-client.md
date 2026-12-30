# Plan 0007: M5 — Native Desktop Client (GPUI + `gpui-kit` + `skra-ipc`)

- **Status:** Reviewed (2-Angle Red-Team Applied) — Ready for Execution
- **Date:** 2026-12-30
- **Specs & ADRs:**
  - [ADR-0006 — Desktop Client GPUI & Spike](../adrs/0006-desktop-client-gpui-and-spike.md)
  - [06 — Desktop GPUI & `gpui-kit` Patterns](../architecture/06-desktop-gpui-patterns.md)
  - [07 — Client Design System & Preferences](../architecture/07-client-design-system-and-preferences.md)
  - [08 — Automation, CLI, IPC & MCP](../architecture/08-automation-cli-ipc-and-mcp.md)
  - [09 — App Shell & Macro Layout](../architecture/09-shell-and-macro-layout.md)
  - [10 — Record Editing, Input Grammar, Validation & Subtables](../architecture/10-record-editing.md)

---

## 1. Ziel & Plattform-Priorität

Aufbau des vollständigen nativen Desktop-Clients (`apps/desktop/`) und der zugehörigen IPC-Schicht (`crates/skra-ipc`) in sauber getrennten, einzeln test- und validierbaren Ausbaustufen (**M5.0** bis **M5.7**).

### Plattform-Matrix
| Plattform | Rolle in M5 | Test- & Verifikationsweg |
| :--- | :--- | :--- |
| **Linux (Wayland / Hyprland & Floating DEs)** | **Primärfokus** | Direkter Live-Test auf Fedora/Hyprland, Headless-Lavapipe-PNG-Suite (`skra-desktop-preview`), `TestWindowExt` UI-Tests, `ubuntu-24.04` CI |
| **Windows 11 (`x86_64-pc-windows-msvc`)** | **Primärfokus** | Live-Test in lokaler Windows-VM (optional dedizierte Test-VM), `windows-latest` CI-Build + `TestWindowExt` UI-Tests (inkl. D3D11-Shader-Compile via Windows SDK `fxc.exe`), Named-Pipe-IPC & Win11-Chrome |
| **macOS** | **Saubere Parität (kein Extra-Aufwand)** | Plattform-neutrale GPUI-Abstraktionen (`Cmd`-Keymaps, native Traffic-Lights, `getpeereid`-UDS), kein macOS-Spezial-Overhead |

### Verbindliche Qualitäts- & Architektur-Invarianten
1. **Kein Blockieren des UI-Threads & keine `cx.background_executor()`-Starvation:** `LiveBundle` trennt einen dedizierten serialisierten OS-Write-Worker (Writes, Migrationen, Import/Export, Backup, Sync) von einem begrenzten Read-Pool (2–4 Threads) über ein persistentes `ActionDispatcher<'static>` / `QueryEngine<'static>` mit kooperativem `CancelToken`, gebrückt über Async-Channels zu GPUI.
2. **Panic- & `unsafe`-Disziplin:** `apps/desktop` bleibt strikt `#![forbid(unsafe_code)]`, `unwrap_used = "deny"`, `expect_used = "deny"`, `panic = "deny"`, `disallowed_methods = "deny"`, `-D warnings`. Windows High-Contrast & Reduced Motion nutzen ausschließlich **safe WinRT-APIs** (`windows::UI::ViewManagement`). Einzig `crates/skra-ipc/src/os_win32.rs` darf eng isolierte, auditierte Win32-Named-Pipe-DACL-Calls kapseln (`#![deny(unsafe_code)]` auf Unix-Modulen via `rustix`; `xtask`-Check garantiert, dass `skra-ipc` nie in `skra-ffi` gelangt).
3. **Einheitliche Guardrails für Core & Desktop:** `apps/desktop/clippy.toml` spiegelt die Root-`clippy.toml` (geprüft durch `xtask desktop-check`); `xtask desktop-check` erzwingt zusätzlich das **1.200-Zeilen-Cap** auf `apps/desktop/src/**/*.rs`, `lint_scan`, `deny.toml`-Lizenzprüfung und `cargo audit` auf `apps/desktop/Cargo.lock`.
4. **Symlink-/FIFO-sichere lokale I/O (Single Source of Truth):** `skra_storage::safe_io` (`O_NOFOLLOW | O_NONBLOCK`, `fstat`-Prüfung, atomares `create_new` + `fsync` + `rename`) wird öffentlich freigegeben und gemeinsam für `preferences.json`, `api_tokens.json`, `api_pepper.key`, Custom-Font-Imports und `skra-ipc` genutzt.
5. **Objektive Verifikations-Gates pro Stufe:** `gpui-kit/test-support` in `[dev-dependencies]` aktiviert `TestWindowExt`-Semantiktests unter `cargo test` auf **Linux UND Windows**; auf Linux rendert `skra-desktop-preview` deterministische Lavapipe-PNGs (`1440×900`, `800×600`, `1920×1080`, Light/Dark/High-Contrast) zur visuellen Prüfung.

---

## 2. Geplante Modulstruktur (`apps/desktop/src/`)

```text
apps/desktop/
├── assets/
│   └── fonts/                 # Inter (Variable) + JetBrains Mono (Regular/Medium) + OFL-LICENSE.txt (include_bytes!)
├── clippy.toml                # Gespiegelte disallowed_methods (via xtask desktop-check geprüft)
├── src/
│   ├── main.rs                # Startup, add_fonts(), OpenBundleRegistry, IPC-Bootstrap, Multi-Window
│   ├── lib.rs                 # Public wiring für Preview-Binary & TestWindowExt-Suite
│   ├── assets.rs              # SkraAssets (Icons + Fallback auf gpui_kit::assets::Assets)
│   ├── prefs/                 # AppPreferences, atomare safe_io-Persistenz, OS-Contrast/Motion/WM-Adapter, Custom-Font-Loader
│   ├── theme/                 # SkraPalette, High-Contrast, uiScale (via Theme.font_size), Squircle-PathBuilder, Motion-Helpers
│   ├── runtime/               # BundleKey, OpenBundleRegistry, LiveBundle (Read-Pool + Write-Worker + data_version-Watcher)
│   ├── shell/                 # RootShell, Titlebar (Integrated/Native/Borderless), TabBar, Sidebar, StatusBar, AttentionSlot, 3-Tier Delete
│   ├── palette/               # Ctrl/Cmd+K Command Palette (direkt an ActionDispatcher::palette.search)
│   ├── settings/              # Vollbild-Settings-Tab (Diese Datenbank vs. App & Gerät, Live-Broadcast, Opt-in AI/API)
│   ├── grid/                  # Eigenes virtualisiertes SkraGrid auf uniform_list, Keyset-Cache, Hybrid-Input, Row Pinning, Bulk-Bar, TSV
│   ├── editor/                # Inline-Editoren, stationäre Affix-Slots, shift-freie Rechen-Pill, Pickers, Pulse-Validierung, OCC-Popover
│   ├── drawer/                # Live-synchronisierter rechter Detail-Drawer, Vollbild-Formular-Tab, Quick-Add, Untertabellen & Master-Detail
│   ├── schema_ui/             # Daten <-> Struktur Modus, Spalten-/Relations-Editor, Dry-Run-Impact, Formel-Studio & Profiler, Import/Export
│   ├── views/                 # View-Switcher, Kanban, Kalender, Galerie (async Blobs), Gruppierte/Summary-Views
│   ├── dashboard/             # 12-Spalten-Reflow, DnD-Widgets, KPI-Cards, GPU canvas() Charts, Widget-Linking (select_by)
│   ├── automation_ui/         # Tier-2 Approval Queue/Banner/Sheet (plan_hash), Activity/Audit-Timeline + 1-Klick-Revert, API-Tokens
│   └── bin/preview.rs         # Headless Lavapipe PNG-Generator & semantische TestWindowExt-Suite
```

---

## 3. Ausbaustufen (streng geordnet, einzeln test- & validierbar)

### M5.0 — Core-Vorbereitung, Guardrails, Desktop-Fundament & CI-Matrix
**Ziel:** Alle Core-Voraussetzungen und plattformübergreifenden Build-/Lint-/Test-Gates stehen, bevor die erste produktive UI-Zeile geschrieben wird.

**Lieferumfang:**
1. **Core-Refactors & Bugfixes (Root-Workspace):**
   - `ActionDispatcher::from_arc(Arc<Database>) -> ActionDispatcher<'static>` mit **persistentem gepooltem `QueryEngine<'static>`** (beseitigt erneutes Connection-/Catalog-Laden bei jedem Tastendruck in `Ctrl+K` und beim Scrollen) + `dispatch_with_options(..., DispatchOptions { query_cancel, script_cancel })`.
   - `skra_storage::safe_io` öffentlich machen (`O_NOFOLLOW | O_NONBLOCK`, atomare Writes).
   - `Database::open_data_version_watcher()` (eigene gepinnte SQLite-Read-Connection für exaktes `PRAGMA data_version` beim Window-Focus, statt zufälliger Pool-Verbindungen).
   - Vorbestehenden Bug in `Database::open_readonly` beheben (`read_manifest(&paths.manifest)` → `read_manifest(&paths.root)`) sowie `script.run` `dry_run`-Inkonsistenz (`registry_meta` vs. `mutations.rs`) beheben.
2. **Shared Inline-Rechenausdruck-Evaluator (`skra-model` + `skra-render` + `skra-ffi`):**
   - Exaktes `Decimal::checked_mul`, `checked_div` und Half-Even-Rundung in `crates/skra-model/src/decimal.rs` bereitstellen (und in `skra-script/src/bridge.rs` wiederverwenden).
   - `crates/skra-render/src/calc.rs` (~130 Zeilen, `+`, `-`, `*`, `/`, `()`, aktives `Locale` für Tausender-/Dezimaltrennzeichen, `-50` vs. `-50+10` / `=-50`, Fail-Closed bei `/0` & Überlauf, Unit-Tests + `proptest`).
   - Stateless `#[uniffi::export] pub fn evaluate_inline_calc(...)` in `crates/skra-ffi` + Kotlin-Bindings-Check (100 % Parität mit Android M6).
3. **Desktop-Workspace, Guardrails & Embedded Fonts (`apps/desktop/`):**
   - `skra-action` (sowie `skra-script`/`skra-sync` nur falls direkt benötigt — bevorzugt dünn über `skra-action`) als Path-Dependency in `apps/desktop/Cargo.toml`; `gpui-kit` mit `features = ["test-support"]` in `[dev-dependencies]`, sodass `cargo test` alle `TestWindowExt`-Tests auf Linux **und** Windows ausführt.
   - `Inter` (Variable) + `JetBrains Mono` (Regular/Medium) + `OFL-LICENSE.txt` via `include_bytes!` in `apps/desktop/assets/fonts/`; explizite Registrierung über `cx.text_system().add_fonts(...)` in `main.rs` und `bin/preview.rs`.
   - `disallowed_methods = "deny"` in `apps/desktop/Cargo.toml` + `apps/desktop/clippy.toml` (identisch zu Root); permissive Lizenzen `0BSD`, `CC0-1.0`, `BSL-1.0` in `deny.toml` dokumentiert für transitive `gpui-kit`-Crates ergänzen.
   - Hardcodiertes `clang`/`mold` aus `apps/desktop/.cargo/config.toml` entfernen (optional per lokalem `~/.cargo/config.toml` nutzbar), damit CI-Runner und `RUSTFLAGS` sauber funktionieren.
   - `cargo xtask desktop-check`: prüft `clippy.toml`-Sync, 1.200-Zeilen-Cap & `lint_scan` auf `apps/desktop/src/**`, `deny.toml` & `cargo audit` auf `apps/desktop/Cargo.lock`, `rustfmt`, `clippy --all-targets -D warnings` und `cargo test` (inkl. Dual-Lockfile-Check).
4. **CI-Matrix (`.github/workflows/ci.yml`):**
   - `desktop-linux` (`ubuntu-24.04`): installiert explizit `pkg-config libxkbcommon-dev libfontconfig1-dev libfreetype-dev libvulkan1 mesa-vulkan-drivers libwayland-client0 fonts-dejavu-core`; führt `xtask desktop-check` + Lavapipe-Headless-Smoke-Test (`skra-desktop-preview`) aus.
   - `desktop-windows` (`windows-latest`): baut & testet `apps/desktop` nativ mit MSVC + Windows SDK (`fxc.exe` für D3D11-Shader) inkl. `TestWindowExt`-UI-Tests.

**Verifikations-Gate M5.0:**
- `cargo tier2` (Root-Workspace + neue `Decimal`/`calc`/`ActionDispatcher`/`open_readonly`-Tests + Kotlin-Bindings) grün.
- `cargo xtask desktop-check` + CI `desktop-linux` & `desktop-windows` grün.

---

### M5.1 — Preferences, Theme-Engine, Squircles, Motion & Custom Fonts
**Ziel:** Visuelles Fundament steht 100 % token-getreu (Light/Dark × Standard/High-Contrast) inklusive sicherer OS-Integration auf Linux & Windows.

**Lieferumfang:**
1. **`AppPreferences` & `safe_io`-Persistenz (`src/prefs/`):**
   - Modell gemäß Spec `07` & `09`: `appearance`, `contrast`, `motion`, `ui_scale`, `window_backdrop`, `window_chrome`, `ui_font`, `mono_font`, `sidebar_state`, `status_bar_items`, `recent_bundles`, `ai_enabled` (Default `false`), `external_api_enabled` (Default `false`).
   - Atomare Speicherung über `skra_storage::safe_io` im OS-Config-Verzeichnis (`directories`); korrupte Datei wird gesichert und sauber auf Defaults zurückgesetzt.
2. **100 % `unsafe`-freie OS-Signal-Adapter:**
   - **Linux:** `ashpd` (gepinnt auf die bereits gelockte Version im Desktop-Lockfile, keine 3. Kopie!) für `org.freedesktop.appearance.contrast` & `reduced-motion`; Tiling-WM-Pre-Detect via `HYPRLAND_INSTANCE_SIGNATURE`, `SWAYSOCK`, `NIRI_SOCKET`, `I3SOCK`.
   - **Windows:** Ausschließlich **safe WinRT-APIs** (`windows::UI::ViewManagement::AccessibilitySettings::new()?.HighContrast()` und `UISettings::new()?.AnimationsEnabled()`).
   - **Backdrop-Mapping pro OS:** `Blurred` auf Linux Wayland (`ext-background-effect`/`kde-blur`), `MicaBackdrop`/`Blurred` auf Windows, `Blurred` auf macOS; bei `Contrast = High` automatisch `Opaque`.
3. **Theme-, Scaling-, Squircle- & Motion-Primitives (`src/theme/`):**
   - `SkraTheme`: synchronisiert `SkraPalette` (`tokens.rs`) + `gpui_kit::component::Theme`.
   - **`ui_scale` richtig verdrahtet:** Über `Theme::global_mut(cx).font_size = px(16.0 * scale)` + Mono-Font-Size (nicht direkt `window.set_rem_size`, da `gpui-component`'s `RootPlugin::prepare` das pro Frame überschreibt!).
   - **`Squircle`-Helper (`PathBuilder::cubic_bezier_to`):** Zeichnet Super-Ellipsen-Hintergründe, Borders und Fokus-Ringe; für abgeschnittene Kinder (Scroll-Container, Galerie-Thumbnails) klares Muster aus Inset-Padding + `rounded(...)` bzw. CPU-Corner-Masking (GPUI `ContentMask` ist rechteckig).
   - **Motion:** Cubic-Bezier (180–260 ms), gezielte `SpringConfig`s + `cx.set_reduce_motion(...)`.
   - **Custom-Font-Import:** `.ttf`/`.otf` via `safe_io` (Größenlimit, Magic-Header-Check, 1-Datei-Standard + Progressive-Disclosure-Weights, Kopie nach `<config>/fonts/`, Registrierung per `add_fonts`, sicherer Fallback).
4. **Komponenten-Workbench (`src/bin/gallery.rs` / `skra-desktop-gallery`):**
   - Leichtes zweites Binary direkt in `apps/desktop/` (0 extra Dependencies) als interaktive Design-Werkbank für wiederverwendbare UI-Bausteine & Mikro-Interaktionen (Theme/HC/Scale/Motion/Backdrop-Umschalter oben; Squircles/Inseln, Buttons, 3-stufiges Löschen, Validation-Pulse, Affix-Zahlenfeld + Rechen-Pill, Picker, Toasts, Chips, Mini-Charts — keine gemockten Voll-Screens/DB-Flows).
   - Wird gleichzeitig von `skra-desktop-preview` als PNG gerendert, sodass Agenten Zustände visuell prüfen können, bevor sie in die echte App wandern.

**Verifikations-Gate M5.1:**
- Unit- & `TestWindowExt`-Tests: `AppPreferences` Roundtrip/Korruption, `ui_scale`-Persistenz über mehrere `render_frame`-Zyklen, Font-Validator (Größenlimit/kaputte Bytes/Symlink).
- Interaktiver Check in `skra-desktop-gallery` + Headless PNGs: Light, Dark, Light-HC, Dark-HC, `uiScale = 125%`, Squircle-Showcase.

---

### M5.2 — Multi-Window App Shell, Titlebar, Sidebar, Settings, Command Palette & Delete-Muster
**Ziel:** Echte, benutzbare Desktop-App-Shell auf realen `.skra`-Bundles — live prüfbar auf Hyprland & Windows-VM.

**Lieferumfang:**
1. **`OpenBundleRegistry` & `LiveBundle` (`src/runtime/`):**
   - Gekeyt ab Tag 1 über ein plattformabstraktes `BundleKey` (`db_id` + kanonische Datei-Identität), sodass M5.6 `BundleIdentity` nahtlos einhängt.
   - 1 DB pro Fenster, beliebig viele Fenster parallel; gemeinsame `Arc<LiveBundle>` (dedizierter Write-Worker + 2–4 Read-Worker + gepinnter `data_version`-Watcher bei Window-Focus + Live-Broadcast an alle Fenster auf derselben DB).
2. **Konfigurierbare Titlebar & Shell (`src/shell/`):**
   - **Wayland-Fix:** `Integrated` und `Borderless` öffnen explizit mit `window_decorations: Some(WindowDecorations::Client)` (nur `Native` nutzt `Server`), sodass GPUI `Decorations::Client { tiling }` und `window.window_controls()` auf Hyprland/Sway korrekt liefert.
   - Keine Tabs in der Titlebar (Tabs als schlanke Zeile darunter). Windows native Buttons/Snap-Layouts rechts, macOS Ampel links, Hyprland `Borderless` (0 px, kein Rand/Schatten an getilten Kanten, `<flex-1>`-Drag für Floating-Fenster).
   - **Seitenleiste:** Komplett einfahrbar (kein Icon-Rail), Drag-Resizable (`184–360 px`), Progressive Disclosure (keine leeren Sektionen, `+ Neu ▾`), Inline-„Anpassen“-Modus (Drag-Reorder & Ausblenden), Aufmerksamkeits-Slot (`0 px` wenn ok), DB-Switcher-Chip bei `Borderless` + zugeklappter Sidebar.
   - **Responsive Schutz:** `userIntent` vs. `effectiveLayout`, Mindestgröße `600×480`, unter `1120 px` schließen sich Sidebar und rechter Drawer gegenseitig aus.
   - **Statusleiste (`24 px`):** Jedes Modul einzeln ein-/ausblendbar & sortierbar oder komplette Leiste ausblendbar.
3. **Welcome / Bundle-Management:** Zuletzt geöffnete Bundles, neue DB erstellen, vorhandenes `.skra`-Bundle öffnen (nativer File-Dialog + OS-Drag-&-Drop).
4. **Vollbild-Settings-Tab (`Ctrl/Cmd+,`, `src/settings/`):** `Diese Datenbank` (gesynct) vs. `App & Gerät` (lokal, Live-Broadcast), Suchfeld, Instant-Save, striktes Opt-in für KI (0 KI-UI wenn aus) & externe Schnittstellen.
5. **Command Palette (`Ctrl/Cmd+K`, `src/palette/`):** Direkt an das gepoolte `ActionDispatcher::palette.search` gekoppelt, Keyboard-First.
6. **3-stufiges Lösch-Muster:** (1) Soft-Delete + Undo-Toast, (2) Inline-Morph-Button, (3) Hold-to-Delete-Modal (~1,5 s Progress-Animation, keine verschachtelten Modals).

**Verifikations-Gate M5.2:**
- `TestWindowExt`-Semantiktests + automatisierter Latenz-Check für `palette.search` (`< 16 ms` warm auf 100k-Bundle).
- Headless PNGs: `1440×900` (Integrated), `1920×1080` (Borderless), `800×600` (Narrow Responsive), Settings-Tab, Command Palette.
- **Manueller Live-Check:** Fedora/Hyprland (Tiling + Floating `Super+V`) + Windows-VM (`Integrated` + Snap-Layouts + Backdrop).

---

### M5.3a — Virtualisiertes `SkraGrid`, Hybrid-Editing, Rechen-Pill, Pulse & Undo (**GPUI Feel-Checkpoint**)
**Ziel:** Kern-Tabellengefühl und direktes Editieren gemäß [10-record-editing.md](../architecture/10-record-editing.md) — fokussiert auf Reaktionsgeschwindigkeit, Cursor-Stabilität und Tippfluss.

**Bewusste Architekturentscheidung (aus Review):** Kein Kampf gegen `gpui-kit::DataTable` (dessen `on_cell_click`, fehlende Edit-Key-Hooks, `overflow_hidden`-Clipping und `frozen_rows` gegen unsere Editing-Grammatik arbeiten). Wir bauen ein fokussiertes, schlankes **`SkraGrid`** direkt auf GPUI `uniform_list` + horizontalem Scroll + `gpui_kit::component::input::InputState` (nur für die aktiv editierte Zelle). `DataTable` bleibt optional für einfache Read-Only-Listen.

**Lieferumfang:**
1. **Virtualisiertes Keyset-`SkraGrid` (`src/grid/`):**
   - Keyset-Pagination gegen `skra-query` (100k+ Zeilen, Sliding-Page-Cache, `CancelToken` beim schnellen Scrollen), Spaltenbreite per Drag, Pinned Columns, `Daten ↔ Struktur`-Header-Umschalter.
2. **Hybrid-Klick- & Tastatur-Grammatik + Row Pinning:**
   - Maus: 1-Klick-Checkbox-Toggle; 1-Klick markiert Text/Zahl (bewahrt `Ctrl+C`, `Entf`, `Space`, rechteckige Range-Selektion); **einfaches Lostippen** startet sofort den Edit; Doppelklick/`Enter`/`F2` setzt Cursor im bestehenden Wert.
   - Tastatur: `Tab`/`Shift+Tab`, `Enter`, `Shift+Enter`, `Esc` (2-stufig), `Ctrl/Cmd+D`, `Ctrl/Cmd+;`, Pfeiltasten.
   - **Row Pinning:** Bearbeitete Zeile bleibt an ihrer visuellen Position verankert, bis der Fokus die Zeile verlässt.
3. **Basis-Editoren, Cursor-Stabilität, Rechen-Pill & berechnete Spalten (`src/editor/`):**
   - Identische Geometrie (`tabular-nums`, Rechtsausrichtung, Padding) zwischen Anzeige und Edit; stationäre Affix-Slots (`€`, `%`).
   - Inline-Rechenausdrücke (`skra-render::calc`) mit schwebender/angedockter, **shift-freier Live-Vorschau-Pill (`= 142,80`)** im Overlay-Layer (kein Clipping!).
   - Berechnete Spalten (`fx`/`Σ`): read-only, markier-/kopierbar, gezieltes In-Place-Update + subtiler Highlight-Pulse nach DAG-Neuberechnung.
4. **Speicher-Lebenszyklus, Validate-on-Commit + Pulse & 2-Stufen-Undo:**
   - Auto-Save (Langtext `600–800 ms` Debounce + Blur-Flush); bedingter lokaler Draft bei offenen `Enforcement::Hard`-Pflichtfeldern; Ghost-Row `+` am Tabellenende.
   - Ruhiges `*` im Normalzustand; ~400 ms animierter Ring-/Glow-Pulse (Rot Hard / Amber Soft; `150 ms` Fade unter `Reduced Motion`) erst beim fehlerhaften Commit; sofortige Beruhigung beim Weitertippen.
   - Zweistufiges Undo (Editor-Undo vs. atomares `_skra_undo_log`).

**Verifikations-Gate M5.3a (GPUI Feel-Checkpoint):**
- Integrationstests + `TestWindowExt` auf 100k-Zeilen-Bundle: Hybrid-Edit, Inline-Math-Commit, Row-Pinning, Draft + Hard-Pulse, 2-Layer-Undo, sowie automatisierter Frame-Layout/Render-Budget-Check (`< 8 ms`/Frame im `opt-level=2`-Profil).
- Headless PNGs: Grid mit Range-Selection, aktiver Inline-Editor mit stationärem `€`-Affix + Rechen-Vorschau-Pill, Validation-Pulse-State.
- **Live-Feeling-Test (Colin auf Linux & Windows-VM):** Erst nach grünem Licht für Tipp-/Scroll-Gefühl weiter zu M5.3b (oder optional parallelem Start von M6a).

---

### M5.3b — Schnelle Picker, Filter/Sort/Views, OCC-3-Way-Rebase & Bulk/TSV
**Ziel:** Vollständige Fertigstellung aller Tabellen-Editing-Workflows.

**Lieferumfang:**
1. **Schnelle Feld-Picker (`src/editor/`):**
   - `SingleSelect` (Live-Filter + `Enter` schließt), `MultiSelect` (bleibt zum Mehrfach-Toggeln offen), `Date`/`DateTime` (DE/EN-Smart-Parser + Live-Vorschau + Kalender-Popup), `Relation` (Primärwert + 1–2 Kontextspalten + direktes `+ Neu`).
   - 1-Klick auf Pill/Chevron oder 2. Klick auf markierte Zelle / `Enter` öffnet den Picker.
2. **Filter-Bar, Mehrfach-Sortierung & View-Switcher:**
   - View-Dropdown oben an der Tabelle (**automatische Live-Suche** ab `>= 6` Views), Quick-Filter-Bar (DE/EN-Parser + Filter-Chips) & verschachtelter Filter-Builder, Mehrfach-Sortierung.
3. **Explizites OCC-3-Way-Rebase-Protokoll:**
   - Bei Edit-Start Snapshot `(base_updated_at, base_cell_value)`.
   - Commit sendet `expected_updated_at = Some(base_updated_at)`.
   - Bei `SKRA_OPTIMISTIC_LOCK_CONFLICT`: aktuelles Record laden (`record.get`); falls `current[col_id] == base_cell_value` → andere Spalten in UI aktualisieren und Commit mit `current.updated_at` automatisch wiederholen (max. 3 Versuche); bei echtem Same-Cell-Konflikt → nicht-modales Inline-Konflikt-Popover (*„Meins behalten“* / *„Neuen Stand übernehmen“*).
   - Bei `SKRA_RECORD_NOT_FOUND` (concurrent Soft-Delete): getippten Wert im Speicher sichern und *Wiederherstellen & Speichern* vs. *Verwerfen* anbieten.
4. **Aktionen, Bulk-Edit & TSV-Clipboard:**
   - Hover-Quick-Actions, Rechtsklick-Kontextmenü, optionale einblend-/ziehbar konfigurierbare Action-Spalte, schwebende Bulk-Leiste ab `>= 2` markierten Zeilen, rechteckiges TSV-Copy/Paste (atomar via `batch.execute`).

**Verifikations-Gate M5.3b:**
- Integrationstests für alle Picker, OCC-Non-Overlapping-Rebase + Same-Cell-Conflict + Concurrent-Delete-Draft-Preservation, TSV-Paste & Bulk-Undo.
- Headless PNGs: geöffnete Picker, Filter-Bar, OCC-Inline-Popover, schwebende Bulk-Leiste.

---

### M5.4a — Live Detail-Drawer, Vollbild-Formular, Quick-Add & Untertabellen
**Ziel:** Volle Datensatz-Tiefe und `Composition1ToN`-Untertabellen ohne verschachtelte Modals.

**Lieferumfang:**
1. **Live-synchronisierter rechter Detail-Drawer (`Leertaste`, `420–560 px`, `src/drawer/`):**
   - `↑`/`↓` im Grid schaltet Drawer verzögerungsfrei um; immer **1 Klick = direkt bearbeiten**; 1–2 angepinnte Action-Buttons oben; `FormLayout` aus `skra-model`; gedockt ab `>= 1200 px`, darunter Overlay-Sheet.
2. **Vollbild-Formular-Tab (`Ctrl/Cmd+Shift+Enter`) & Global Quick-Add (`Ctrl/Cmd+Shift+N`):**
   - Max. `760 px` zentriert (`1440 px` bei Master-Detail), `Vorheriger`/`Nächster`-Navigation.
3. **Untertabellen (`Composition1ToN`):**
   - Kompakter Summary-Chip in Eltern-Tabelle (`4 Positionen · 1.420,00 €`).
   - Direkt inline editierbare Mini-Tabelle inkl. `+`-Ghost-Row im Detail-Drawer & Formular + 1-Klick-Umschaltung in **Master-Detail-Split** (`select_by`), max. 1 Breadcrumb-Ebene, null verschachtelte Modals.

**Verifikations-Gate M5.4a:**
- Integrationstests: Untertabellen-CRUD + Cascade-Undo, Live-Drawer-Sync bei `↑`/`↓`, Master-Detail-Split.
- Headless PNGs: Detail-Drawer neben Grid, Vollbild-Formular mit Untertabelle, Master-Detail-Split.

---

### M5.4b — Struktur-Studio, Formel-Profiler & Import/Export-Assistent
**Ziel:** Volle Offline-Schema-, Formel- und Daten-Exchange-Bearbeitung direkt in der Desktop-App.

**Lieferumfang:**
1. **Core-Ergänzungen (klein & gezielt):**
   - `formula.analyze`, `formula.eval_preview` (in `skra-action`) sowie leichtgewichtiger Timing-Hook `eval_formula_batch_profiled` in `skra-script` (liefert pro Formel Ausführungszeit & Zeilenanzahl).
2. **`Struktur`-Modus (`src/schema_ui/`):**
   - Tabellen, Spalten, Relationen und Constraints anlegen/ändern über die bestehenden `schema.*`-Actions; vor Typwechseln/destruktiven Ops immer automatischer `schema.preview`-Dry-Run (`SAVEPOINT`) mit Impact-Bericht (betroffene Zeilen / Quarantäne).
3. **Formel- & Skript-Studio (`JetBrains Mono`):**
   - Live-Diagnosen (`formula.analyze`), `.d.ts`-Referenzansicht, Formel-Profiler-Panel (Ausführungszeiten aus `eval_formula_batch_profiled`).
4. **Gestufter Import-/Export-Assistent (1 Container, keine verschachtelten Modals):**
   - Direkt über die Streaming-APIs von `skra-storage::exchange` (CSV, `.xlsx`, JSON, `.skra`, flache `.sqlite`, Import-Profile mit Upsert, Quarantäne-Anzeige, OS-File-Drop).

**Verifikations-Gate M5.4b:**
- Integrationstests: Schema-Typwechsel mit Dry-Run-Vorschau, Formel-Profiler-Output, CSV/XLSX-Import inkl. Quarantäne-Report.
- Headless PNGs: Struktur-Editor mit Dry-Run-Impact, Formel-Studio + Profiler, Import-Assistent.

---

### M5.5 — Multi-Views (Kanban, Kalender, Galerie, Summary) & Dashboards mit GPU-Charts
**Ziel:** Alle vorbereiteten Ansichten und tabellenübergreifenden Dashboards nativ auf der GPU.

**Lieferumfang:**
1. **Weitere Tabellen-Views (`src/views/`):**
   - **Kanban:** Spalten nach `SingleSelect`, natives GPUI Drag-&-Drop zwischen Lanes (`record.update` + Undo).
   - **Kalender:** Monats-/Wochen-Grid auf `Date`/`DateTime`, Drag-Reschedule, Quick-Add pro Tag.
   - **Galerie:** Responsive Squircle-Cards mit asynchron im Hintergrund dekodierten Blob-Thumbnails (gebundener In-Memory-LRU-Cache + CPU-Corner-Masking für saubere Rundung, nie UI-Blockade).
   - **Gruppierte & Summary-Views:** `GROUP BY` mit klappbaren Gruppen und Aggregat-Zeilen.
2. **Dashboards & GPU-Vektor-Charts (`src/dashboard/`):**
   - 12-Spalten-Reflow (`skra-render::layout`), DnD-Platzierung & Resize von Widgets, KPI-Cards, GPU-`canvas()`-Charts (`skra-render::ChartScene`: Bar, Line/Area, Donut/Pie, Scatter, Sparkline) mit Hover-Tooltips, **Widget-Linking (`select_by`)**, Ultrawide-Schutz (`1920 px` zentriert + optionales Full-Bleed).

**Verifikations-Gate M5.5:**
- Integrationstests: Kanban-DnD + Undo, Widget-Linking-Propagation, Blob-LRU-Budget.
- Headless PNGs: Kanban, Kalender, Galerie, Multi-Chart-Dashboard in Light/Dark/HC & `1920×1080`.

---

### M5.6 — `crates/skra-ipc`, CLI/MCP Live-Routing, Approval-Queue & Opt-in Local HTTP
**Ziel:** Vollständige, gehärtete Umsetzung von [08-automation-cli-ipc-and-mcp.md](../architecture/08-automation-cli-ipc-and-mcp.md) Stufe C.

**Lieferumfang:**
1. **Core-Security-Voraussetzungen (vor HTTP/MCP-Freischaltung):**
   - `EffectiveScope`-Durchsetzung tief in `TxScriptHost` (`crates/skra-storage/src/script_host.rs`) gegen Cross-Table-Skript-Eskalation.
   - Tier-3 **`history.revert_tx { tx_id }`** (ausschließlich `ManualUi`/TTY-Mensch, umgeht `caller_kind`-Bindung von `undo_own_tx` für 1-Klick-Revert auf AI-/CLI-/HTTP-Audit-Einträge).
   - Scoped Blob-Referenzprüfung (`blob.check_table_scope` / Streaming-Blob-API) für Table-Scoped HTTP/MCP-Caller.
   - Pruning abgelaufener Grants + Hard-Cap (64 Einträge) in `BlastRadiusTracker`.
2. **`crates/skra-ipc` (im Root-Workspace, sauber isoliert):**
   - **Unix (100 % `#![deny(unsafe_code)]`):** Verifiziertes Runtime-Dir (`lstat`, kein Symlink, `uid == geteuid()`, `mode & 0o077 == 0`), `File::try_lock()` auf `desktop.lock`, UDS `ipc-v1.sock` (`0600`) + `rustix::net::sockopt::socket_peercred` / `getpeereid`.
   - **Windows (eng isoliertes `os_win32.rs`):** Named Pipe `\\.\pipe\skra-ipc-<blake3_16hex(user_sid)>-v1` mit `FILE_FLAG_FIRST_PIPE_INSTANCE | PIPE_REJECT_REMOTE_CLIENTS` und Owner-SID-DACL (`[lints.rust] unsafe_code = "allow"` ausschließlich in `skra-ipc/Cargo.toml`; `xtask`-Check sperrt `skra-ipc` aus `skra-ffi`).
   - Zwei-Faktor-`BundleIdentity` (`sqlite_file_id` + `db_id`), Cross-Process-Bundle-Lock im lokalen Runtime-Dir (nie im Bundle-Ordner), Graceful-Close (`BUNDLE_CLOSING`).
3. **Vollständiges CLI- & MCP-Routing (`crates/skra-cli`):**
   - **Alle** bundle-berührenden Subcommands (`exec`, `watch`, `audit`, `history`, `sync`, `import`, `export`, `verify`, `backup`, `query`, `search`, `dump-schema`) prüfen Live-IPC (200 ms Connect) bzw. Cross-Process-Bundle-Lock (verhindert `cleanup_tmp()`-Races & `sync_lock`-Bypass).
   - `skra mcp <bundle>` über `stdio` (Read-Only-Default; `--allow-writes`, `--allow-schema` explizites Opt-in; Host-Pfad-Sperre & Blast-Radius-Circuit-Breaker).
4. **Desktop-Approval-Queue, Activity-Timeline & Opt-in Local HTTP (`src/automation_ui/`):**
   - **Bounded Approval Queue:** Bei `SKRA_APPROVAL_REQUIRED` reiht IPC/HTTP ein `PendingApproval` dedupliziert in eine begrenzte Queue (max. 8 Einträge, keyed by `(caller_kind, caller_id, plan_hash)`) ein und wartet auf Oneshot-Channel (max. 60 s, **0 DB-/Idempotency-Locks gehalten**). Klick auf *Freigeben* registriert & konsumiert sofort; Ablehnung/Timeout/Disconnect räumt UI-Banner & Grant spurlos auf.
   - **Activity-/Audit-Timeline:** `_skra_audit_log` + **1-Klick-Revert** via `history.revert_tx`.
   - **Opt-in Local HTTP (`127.0.0.1`, Standard AUS):** Minimaler, geprüfter Stack (`std::net::TcpListener` + begrenzter 32-Worker-Pool + `set_read_timeout(5s)` + `httparse` — keine zweite Async-Runtime, exakte Raw-Header-Prüfung gegen doppelte `Host`-Header, direktes Blob-Streaming). Strikte `Host`-Prüfung (`421`), `Origin`/`Sec-Fetch-Site`-Block (`403`), Bearer-Token (`skra_tok_v1_...`), Blob-Sandbox-CSP, Body-/Rate-Limits.
   - **`PepperStore`-Trait:** Standard OS-Keychain (Secret Service / Win32 Credential Manager / macOS Keychain); **kein** stilles Fallback auf `keyutils` oder statischen Pepper — fehlt auf minimalem Hyprland ein Secret-Service-Daemon, bietet Settings explizites Opt-in für `<config>/api_pepper.key` (`0600` via `safe_io`, `Zeroizing<[u8; 32]>`) mit klarem Sicherheitshinweis.

**Verifikations-Gate M5.6:**
- Cross-Process-Tests (Linux UDS + Windows Named Pipe in CI): Live-Desktop + parallele CLI-Writes/Syncs → Live-UI-Update ohne Lock-Fehler; Graceful-Close.
- Security-Testsuite: Symlink-Runtime-Dir, DNS-Rebinding & doppelter `Host`-Header, CSRF `Origin`, TOCTOU-`plan_hash`, Disconnect-Cleanup, `TxScriptHost`-Scope-Ausbruch, MCP-Read-Only-Default & Blast-Radius-Sperre.

---

### M5.7 — M5 Full Red-Team Audit (`Audit 003`), Performance & Cross-Platform Abnahme
**Ziel:** Dieselbe kompromisslose Qualitätssicherung wie beim Rust-Core vor Abschluss von M5.

**Lieferumfang:**
1. **Multi-Subagent Red-Team (`specs/reviews/003-m5-desktop-gpui-and-ipc-audit.md`):**
   - 4–5 spezialisierte Reviewer: (1) GPUI Threading/Memory/Panics/Layout, (2) IPC/HTTP/MCP Security & OS-Boundaries, (3) Editing/OCC/Undo/Data-Integrity, (4) Visual/Accessibility/Contrast/Reduced-Motion.
   - Fix- & Re-Verification-Loop bis **0 `open` Findings**.
2. **Performance- & Cross-Platform-Abnahme:**
   - 100k-Zeilen-Bundle: Kaltstart, `Ctrl+K`-Latenz (`< 16 ms`), Frame-Budget (`< 8 ms`), RAM-Fußabdruck dokumentiert.
   - Vollständige Abnahme auf **Linux (Fedora/Hyprland)** und **Windows-VM (Win11)** + grüne CI (`rust-core`, `android-ndk`, `desktop-linux`, `desktop-windows`).
   - Aktualisierung `specs/roadmap/roadmap.md` & `specs/README.md`, SSH-signierter Abschluss-Commit.
