# 07 — Client Design System, Preferences & Platform Stacks (Desktop & Android)

Verbindliche Cross-Platform-Design-, Accessibility- und Client-Architektur-Spezifikation für **M5 (Desktop GPUI)** und **M6 (Android Kotlin/Compose)**.

---

## 1. Zwei-Schichten-Design-System

Skra teilt die **semantische Farb-, Daten- und Motion-Identität** über alle Plattformen, trennt aber **Chrome und Informationsdichte** strikt pro Plattform:

1. **Shared Semantic Core (`schemas/tokens/design-tokens.json` → `tokens.rs`, `SkraTokens.kt`, `tokens.css`):**
   - **Standard-Theme „Neutral Inverted“:** Ruhiges, achromatisches Graphite-/Monochrome-Chrome, das Daten, Tabellen und Charts den visuellen Fokus überlässt:
     - **Light Mode:** Tiefes Anthrazit (`primary` nahe Schwarz) auf klaren hellen Neutralflächen (`surface` / `surfaceContainer*`).
     - **Dark Mode:** Warmes Off-White (`primary` ≈ `oklch(0.945 0.004 85)`) auf tiefen neutralen Graphite-Flächen (kein blauer oder bunter Standard-Akzent im App-Chrome).
   - **Farbe gehört den Daten:** Status-Badges (`success`, `warning`, `error`), die perzeptuell gleichmäßige 8-Farben-Chart-Palette (`chartSeriesLight` / `chartSeriesDark`), Validierungen und nutzerdefinierte Select-/Tag-Farben bleiben auf Desktop und Android identisch.
   - **Kontrast-Stufen:** Neben `light` und `dark` generiert `xtask codegen-tokens` explizite `lightHighContrast`- und `darkHighContrast`-Paletten (stärkere Border-Trennung, klarere Container-Abstufung, Textkontrast WCAG AAA ≥ 7:1).

2. **Plattform-eigenes Chrome & Density (`density.desktop` vs. `density.touch`):**
   - **Desktop (`apps/desktop`, GPUI + `gpui-kit`):** Kein Material-3-Look. Echte Desktop-Dichte im Stil von Zed/Linear — systematische `4 px`/`2 px`-Größenleiter (`Sm 28 px` / `Md 36 px` / `Lg 42 px` Controls, `36 px` Tabellenzeilen, proportionale `n = 4.0` Super-Ellipsen `8/10/12 px`, `20 px` Cards), Split-Panes/Dock, dichte Toolbars, Command Palette (`Ctrl/Cmd+K`), Keyboard-First-Navigation.
   - **Android (`apps/android`, Kotlin + Jetpack Compose):** Echtes **Material 3 Expressive** — große Touch-Targets (`48 dp`), expressive Shapes & Motion-Schemes (`Spatial`/`Effects`), Navigation Bar / Rail / Adaptive Multi-Pane für Smartphone, Tablet (S Pen / DeX) und Android Desktop (Googlebook).

---

## 2. Geräte-lokale App-Preferences vs. Datenbank-Settings

Klare Zuständigkeitsgrenze:

| Ebene | Speicherort | Sync | Inhalte |
| :--- | :--- | :--- | :--- |
| **App- & Geräte-Settings** | **Client-lokal:** Android `androidx.datastore:datastore-preferences`; Desktop atomare `~/.config/skra/preferences.json` (`directories` + `serde_json`) | **Nie gesynct** (Geräte haben unterschiedliche Displays, Kontrast- und Motion-Bedürfnisse) | Appearance, Theme, Contrast, Motion, Window Backdrop / Frosted Chrome, zuletzt geöffnete Bundles |
| **Datenbank-/Bundle-Settings** | **Rust Core** (`.skra`-Bundle SQLite/Manifest) | **Gesynct** (via CRDT/OpLog) | Default-Locale, Währung, Tabellen/Views/Dashboards, Sync-Konfiguration, Script-Limits |

**Warum Geräte-Settings im Client (nicht über FFI im Rust-Core) leben:**
Auf Android muss die `Activity` schon im allerersten Frame (Splash, Edge-to-Edge Statusbar, `MaterialTheme`) Light/Dark, High Contrast und Material You kennen — noch *bevor* die native `.so`-Library per UniFFI geladen oder ein Bundle geöffnet ist. Lokaler `DataStore` eliminiert Kaltstart-Theme-Flashes und unnötige FFI-Roundtrips.

### Einheitliches `AppPreferences`-Modell (Desktop & Android)

| Feld | Werte | Standard | Plattform-Mapping |
| :--- | :--- | :--- | :--- |
| `appearance` | `System`, `Light`, `Dark` | `System` | Desktop: GPUI `WindowAppearance`; Android: `isSystemInDarkTheme()` |
| `theme` | `Neutral`, `MaterialYou` *(nur Android)* | `Neutral` | Android: Opt-in `dynamicLightColorScheme` / `dynamicDarkColorScheme` für App-Chrome; Chart-/Datenfarben bleiben konsistent |
| `contrast` | `System`, `Standard`, `Medium`, `High` | `System` | Android: API 34+ `UiModeManager.contrast` (`0.0`/`0.5`/`1.0`), `< 34` Fallback `Standard`; Desktop: Linux `xdg-desktop-portal` (`org.freedesktop.appearance.contrast` via `ashpd`), macOS `accessibilityDisplayShouldIncreaseContrast`, Windows High-Contrast API |
| `motion` | `System`, `Full`, `Reduced` | `System` | Desktop: GPUI `cx.set_reduce_motion(bool)` (wirkt automatisch auf alle `SpringAnimation`s) + OS-Abfrage; Android: `Settings.Global.ANIMATOR_DURATION_SCALE == 0f` |
| `windowBackdrop` *(Desktop)* | `Solid`, `Sidebar`, `FullWindow` | `Solid` | GPUI `WindowBackgroundAppearance::Blurred` (bzw. Windows 11 `MicaBackdrop`); bei `Contrast = High` automatisch auf `Solid` erzwungen |
| `frostedChrome` *(Android)* | `Auto`, `Off` | `Auto` | `dev.chrisbanes.haze:haze` (`RenderEffect` API 31+) nur auf schwebendem Chrome (Floating Toolbar, Sheets, Menüs); automatisch `Off` bei `Contrast = High`, Low-RAM-Geräten oder API < 31 |
| `uiFont` | Desktop: `Inter` (Default), `System`, `Installed(<name>)`, `ImportedFile`; Android: `System` (Default), `Inter`, `ImportedFile` | Desktop: `Inter`; Android: `System` | Desktop liest installierte System-Fonts via GPUI `all_font_names()` **und** erlaubt direkten `.ttf`/`.otf`-Import; Android respektiert OEM-Systemschrift und erlaubt `.ttf`/`.otf`-Import via `OpenDocument` |
| `monoFont` | `JetBrainsMono` (Default), `System`, `Installed(<name>)` *(Desktop)*, `ImportedFile` | `JetBrainsMono` | Gebündeltes `JetBrains Mono` (Regular/Medium, ~220 KB) auf beiden Plattformen für Formeln, JS-Scripts, IDs und tabellarische Zahlen (`tnum`) |

---

## 2b. Typografie, Icons & Fenster-Modell (festgelegt)

- **Typografie & Custom Fonts (beide Plattformen):**
  - **Desktop:** Eingebettetes **Inter** (UI **und** normale Zahlen/Beträge/Tabellen mit OpenType `tnum` Tabular Figures, sodass Ziffern bündig stehen ohne nach Code-Editor auszusehen) + **JetBrains Mono** gezielt für Formeln, JS-Scripts, IDs und Code-Blöcke (optional in den Font-Settings umschaltbar). Umschaltbar auf System-Font, jeden installierten System-Font (`all_font_names()`) **oder** direkten `.ttf`/`.otf`-Datei-Import in den App-Config-Ordner (`fonts/`), ohne die Schrift systemweit installieren zu müssen.
  - **Android:** **System-Sans-Font** als Standard (übernimmt nativ Pixel/Samsung/Xiaomi-Systemschrift, Zahlen ebenfalls mit `tnum`); **JetBrains Mono** wird gezielt für Formeln/Scripts/Code mitgeliefert, weil Android-System-Monospace herstellerabhängig meist veraltetes `Droid Sans Mono` ist. Optionales Umschalten auf `Inter`, System-Mono oder direkten `.ttf`/`.otf`-Import (`OpenDocument`, 0 extra Permissions, Kopie in `filesDir/fonts/`).
  - **Progressive Disclosure für Schriftschnitte (Weights):** Standard-Import nimmt **eine** Datei (ideal für Variable Fonts oder Einzelschnitt). Über ein optional aufklappbares Power-User-Menü („Schriftschnitte / Weights“) lassen sich bei Bedarf getrennte `.ttf`/`.otf`-Dateien pro Schnitt (`Regular`, `Medium`, `SemiBold`, `Bold`, optional `Italic`) hinterlegen. Jede geladene Datei wird mit Größenlimit validiert und fällt bei Fehlern automatisch auf den Default zurück.
- **Icons (plattformübergreifend einheitlich):** **Lucide** (`ISC`-Lizenz, echte eingebettete SVG-Assets via `icon_assets!` auf Desktop und Compose Vector-Assets auf Android — niemals handapproximierte Strichzeichnungen).
  - **Verbindliche Icon-Stroke-zu-Font-Weight-Paarung (Desktop compile-time über `IconStroke` erzwungen):** Stehen ein Icon und ein Label zusammen, koppelt sich die Lucide-`stroke-width` (im `24×24`-Koordinatensystem) strikt an das Schriftgewicht des Labels:
    - `FontWeight 400` (`Normal`) → **`stroke-width = 2.0`** (`IconStroke::Regular`)
    - `FontWeight 500` (`Medium`) → **`stroke-width = 2.25`** (`IconStroke::Medium`)
    - `FontWeight 600` (`SemiBold`, z. B. Primary/Destructive Buttons) → **`stroke-width = 2.5`** (`IconStroke::Semibold`)
    - Ausnahme ohne benachbartes Label: kompakte `CloseButtonSize::Sm` (`24×24 px`, `13 px` Glyph) nutzen **`2.75`** (`IconStroke::CompactClose`), `CloseButtonSize::Md` nutzt **`2.5`** (`IconStroke::Semibold`).
- **Fenster- & Datenbank-Modell (Desktop):** **1 Datenbank pro Fenster**, beliebig viele Fenster parallel (Multi-Monitor / Ultrawide) + schneller Workspace-Switcher. Kein unübersichtliches Mischen mehrerer Datenbanken in derselben Tab-Leiste.

---

## 2c. Desktop-Designkultur & verbindliche Haptik-Regeln

Verbindliche Stil- und Interaktionsregeln für alle Desktop-Ansichten (`apps/desktop`, inkl. Design Lab):
- **Sprache & Text-Disziplin:** Alle UI-Labels, Demo-Daten und Komponenten-Ansichten sind konsequent auf **Englisch** (nur der Entwickler-Chat ist Deutsch). Keine unnötigen Erklär-Absätze, kein ASCII-/Middot-Rauschen (`·`), keine internen Milestone-/Debug-Labels (`M5.1`) in der Oberfläche.
- **Kein `cursor_pointer` auf App-Controls (deterministisch durch `xtask desktop-check` blockiert):** Buttons, Toggles, Sidebar-Einträge, Tabs, Chips, Menüs und Tabellenzeilen nutzen konsequent den nativen **Standard-Pfeilcursor (`Arrow`)**. Spezielle Cursor gibt es gezielt nur bei Drag/Resize (`grab`/`ew-resize`), Textfeldern (`IBeam`) und explizit markierten externen Web-Links (`// skra-allow-external-link-cursor`).
- **Komfortable Desktop-Grundgröße bei `100 %`:** Body **`16 px`** (wie klassischer Desktop-Web-Standard), Section-Headings **`18 px`**, Page-Titles **`26 px`**, Controls/Labels **`15 px`**, ruhige Captions **`13 px`**. UI-Scale unterstützt Presets + feine Stufen in Settings.
- **Super-Ellipsen-Geometrie (`|u|^n + |v|^n = 1`, `n = 4.0`) & konzentrische Radien:** Weil Super-Ellipsen optisch kantiger wirken als einfache Kreisbögen und ab `r > 0.35 × H` in eine Pill kippen, folgen alle Control-Radien der Formel `r ≈ 0.29 × H` auf dem `2 px`-Raster: **Controls `8 / 10 / 12 px`** (`Sm / Md / Lg`), **Segmented Control `9/7 px` (`Sm`) & `12/9 px` (`Md`)** (`r_außen = r_innen + pad`), **Cards `20 px`**, **Islands `24 px`**.
- **Linear/Arc Unified Shell + Inset Workspace Frame:** Fenster-Grundfläche und linke Sidebar teilen sich exakt denselben ruhigen Shell-Grundton (weder schwebende Sidebar-Box noch harter Farb-Balken oder Trennlinie). Der eigentliche Arbeitsbereich rechts sitzt als leicht abgesetztes, sanft abgerundetes Super-Ellipsen-Workspace-Panel darin (`10 px` Außenabstand); darin liegen die Arbeits-Karten/Segmente.
- **Saubere Light- vs. Dark-Flächen-Tiefe (echte GPU-Shader, kein Rahmen-Müll!):**
  - **Light Mode:** Ruhige leicht getönte Shell-Grundfläche (`surfaceContainerHigh`) + eingebettetes helles Workspace-Panel (`surface`, mit feinem GPU Gaussian `shadow-sm`). **Weiße Floating-Karten (`#FFFFFF`)** tragen ebenfalls einen echten **analytischen GPU-Gaussian-`BoxShadow`** (`window.paint_drop_shadows`, seidiger Tailwind `shadow-sm`-Charakter) und **keinen Rahmen** (im Standard-Kontrast). Eingebettete Elemente *auf* weißen Karten tragen **weder Rahmen noch Schatten**, sondern trennen sich rein über einen flachen neutralen/transluzenten Ton (`rgba(0,0,0,0.042)`). **Secondary-Buttons** im Light Mode sind flache, einen Tick dunklere Neutral-Flächen (`rgba(0,0,0,0.075)`) — keine weißen Kästen auf Level 2; **Ghost-Buttons** bleiben im Ruhezustand transparent.
  - **Dark Mode:** Tiefer Graphite-Shell-Grundton (`surface`) + leicht abgesetztes Workspace-Panel (`surfaceContainerLow`). **Nur Ebene 1** (Workspace-Frame & primäre Karten) erhält einen **stufenlosen, vollumlaufenden 1-px-GPU-`linear_gradient`-Rim** (`rgba(255,255,255,0.105)` oben, weich auslaufend auf eine hauchzarte durchgehende `rgba(255,255,255,0.045)`-Basislinie rundherum — stirbt an den Seiten nie auf 0 % weg!). **Ebene 2+** (eingebettete Container, Segmented Controls, Badges) erhält **keinen Rim und keinen Rahmen**, sondern trennt sich über flache, leicht hellere transluzente Dark-Töne (`rgba(255,255,255,0.048–0.12)`).
  - **High Contrast:** Explizite WCAG-AAA-Rahmen (`outline`), 100 % opake Flächen.
- **Aktive Zustände, Akzent-Disziplin & UI-Invarianten:**
  - **Segmented Controls, Tabs & Sidebar-Auswahl:** Ruhiger **neutraler Soft-Ton** (kein harter Inverted-Kontrastblock) — Text behält beim Gleiten der Spring-Pill dieselbe Polarität (eliminiert Text-Flashing beim Übergang).
  - **Neutral Inverted (`primary`):** Gezielt reserviert für **Primary Action Buttons (CTAs)**, aktive **Checkboxes** und aktive **Switch-Tracks** mit einheitlicher Aufhellungs-Rampe bei Hover & Press (`inverted_surface_fill`: Dark `#E0E2E6` → `#F1F3F6` → `#FFFFFF`; Light `primary` → `#282B33` → `#393E49`; Destructive hellt ebenfalls bei Hover/Press auf; Secondary/Ghost im Light Mode dunkeln als Kontrast-Ausnahme minimal ab).
  - **Every State Change Transitions (kein 0-ms-Farbsprung):** Jeder visuelle Zustandswechsel — Hover-Hintergrund, Press-Hintergrund, Focus-Border/Halo, Text- und Icon-Farbwechsel — wird über eine schnelle, kritisch gedämpfte Effects-Feder (`motion::effects_transition()`, `k = 720, ζ = 1.0`, ~`115 ms`, zero Overshoot via `lerp_rgba`) interpoliert. Keine harten 1-Frame-Farbblitze; unter `Reduced Motion` automatisch instant (`SpringPlayback::Completed`).
  - **Button-Press-Physik (Zero-Reflow Squash & Stretch):** Beschriftete Buttons nutzen bei Mausklick standardmäßig einen dezenten Zero-Reflow-Squash-&-Stretch-Spring (`+2.1 px` X / `-1.35 px` Y bei `Md`, skaliert `0.8×`/`1.0×`/`1.1×` für `Sm`/`Md`/`Lg`, `k = 540`, `ζ = 0.64`, `55 ms` Tap-Impulse). Icon-Only-Buttons, `CloseButton`, Tastatur-Aktivierungen (`Enter`/`Space` mit Fokusring) sowie `High Contrast` / `Reduced Motion` bleiben strikt auf ruhigem uniformem Press-Inset.
  - **Borderless Controls:** Ungecheckte Checkboxes und OFF-Switches arbeiten im Standard-Mode rahmenlos über identische eingelassene Neutral-Flächen (`13–14%` Alpha); High-Contrast schaltet explizite `1.5 px`-Borders zu.
  - **Keyboard `focus_visible` (W3C-konform):** `KeyDown` aktiviert Fokusringe, `MouseMove` löscht sie **nicht** — erst ein echter `MouseDown`-Klick deaktiviert sie (`is_focus_visible` + `focus_modality_tracker` statt rohem `window.last_input_was_keyboard()`).
  - **Truncation:** Einzeilige Titel/Menü-Items nutzen `.truncate()`, mehrzeilige Descriptions (z. B. Toasts) nutzen `.line_clamp(2)`.
  - **Symmetrische Collapsibles:** Aufklappbare Bereiche nutzen eine fixe vertikal zentrierte Header-Höhe (`collapsed_h == header_h`) ohne einfließendes `v_flex().gap(...)` im zugeklappten Zustand.
  - **Lineare Alpha-Skalierung:** Niemals `color.opacity(color.a * factor)` in GPUI aufrufen (`Hsla::opacity` multipliziert bereits mit `self.a`); immer `squircle::scale_alpha(color, factor)` nutzen.
- **Neutrale Badges & kultivierte OKLCH-Farben:** Status-Badges nutzen neutrale Flächen + farbigen Indikator-Punkt (`9 px`), keine matschigen farbigen Soft-Hintergründe. Die 8-Farben-Datenpalette enthält sowohl ein klares modernes **Blue** als auch ein echtes violettstichiges **Indigo** (plus Emerald, Amber, Rose, Violet, Cyan, Slate). Im **Light Mode** bleiben Farben kultiviert und modern (gedämpftere Chroma statt greller Bootstrap-Sättigung).
- **Window-Backdrop-Trennung:** `Solid` = komplett opak; `Sidebar` = **nur** der Sidebar-Slot ist translucent (Arbeitsbereich bleibt 100 % opak); `Window` = **Dual-Tone-Glass** über das gesamte Fenster (Sidebar leicht heller/transparenter als der ruhigere, dunklere Arbeitsbereich).

---

## 2d. Desktop-Größen-, Proportions- & OS-Skalierungssystem

Verbindliches Maßsystem für `apps/desktop`, damit alle Komponenten über Windows, Linux (Wayland/Hyprland/X11) und macOS hinweg konsistent zueinander sitzen und nie pro Komponente neu geschätzt wird:

1. **Zweistufige Skalierungs-Pipeline (strikt getrennt, multiplikativ):**
   - **OS/Hardware-DPI (`window.scale_factor()`):** Ausschließlich durch OS + GPUI verwaltet (macOS `backingScaleFactor`, Windows `GetDpiForWindow / 96` inkl. `WM_DPICHANGED`, Linux Wayland `wp_fractional_scale_v1`, X11 `Xft.dpi`). Skra multipliziert DPI **niemals** ein zweites Mal.
   - **App-Dichte (`UiScale`):** `SkraTheme` setzt `window.set_rem_size(px(16.0 * ui_scale))` und `theme.scaled(x) = px(x * ui_scale)` synchron (`85–125 %`, Standard `100 %` = `16 px` Body / `15 px` Controls — optimal für 1440p/4K-Desktop-Monitore unter FreeType/DirectWrite; kompaktere Linear-/macOS-Dichte über `90 %`).
2. **Gerade-Integer-Regel (Fractional-DPI-Sauberkeit):**
   - Basisraster **`1u = 4 px`**, Mikro-Raster **`0.5u = 2 px`** (für Icons, Gaps, Switch/Thumb-Geometrie). Gerade Integer-Werte bei `100 %` landen unter `125 %` (`1.25×`) und `150 %` (`1.5×`) ohne Subpixel-Jitter auf sauberen Gerätepixeln.
   - Haarlinien/Rims bleiben mindestens `1.0 px` logisch (`>= 1` Gerätepixel).
3. **Ableitungsformeln & optischer Flächenausgleich:**
   - **Control-Höhe:** `H = line_height + 2 × pad_y` (`Sm 28 = 20 + 2×4`, `Md 36 = 20 + 2×8`, `Lg 42 = 24 + 2×9`). `Md = 36 px` ist exakt deckungsgleich mit der Standard-Tabellenzeilenhöhe (`36 px`).
   - **Quadratische Lucide-Icons (83 % Live-Area):** `~1.07 × font_size` → `14 / 16 / 18 px` (mit gekoppelter `IconStroke`-Regel).
   - **Offene Kreis-Spinner (`Comet`, `Orbit`):** Ein offener 266°-Ring trägt deutlich weniger optische Masse als eine quadratische Icon-Box → **`+20–30 %` optischer Ausgleich** und bündiger Außenradius `radius = (min(w, h) - stroke_w) / 2` → **`16 / 20 / 32 px`** (`stroke 2.0 / 2.25 / 2.75 px`).
   - **Binäre & kontinuierliche Controls an `control.md` (`line_height = 20 px`) verankert:** Checkbox `20×20 px`, Switch `40×22 px` (`checkbox + 2 px`, Desktop-Verhältnis `1.82:1`, `22×18 px` Thumb), Slider `28 px` Hit-Zeile mit `22×16 px` Thumb (identische Breite wie Switch-Thumb).

### Verbindliche Desktop-Größenmatrix (`100 %` Scale, `1 rem = 16 px`)

| Kategorie | `Sm` | `Md` (Standard) | `Lg` | Verankerung |
| :--- | :--- | :--- | :--- | :--- |
| **Typografie** (`size / lh`) | `14 / 20 px` | `15 / 20 px` | `16 / 24 px` | Integer; `caption 13/18`, `micro 12/16`, `mono 13/18`, `h2 18/24`, `h1 26/32` |
| **Control-Höhe** (Button, Input, Select) | `28 px` | `36 px` | `42 px` | `lh + 2 × pad_y`; `Md` = Tabellenzeile |
| **Control Pad X / Gap** | `10 / 6 px` | `14 / 8 px` | `18 / 8 px` | Gerade `2 px`-Stufen |
| **Control-Radius (`n = 4.0`)** | `8 px` | `10 px` | `12 px` | `≈ 0.29 × H` (`< 0.35 × H`); Cards `20 px`, Islands `24 px` |
| **Segmented Control** (Track / Pad / Pill) | `28 / 2 / 24 px` (`r 9/7`) | `36 / 3 / 30 px` (`r 12/9`) | — | Bündige Höhe zu `Sm`/`Md` Buttons & Inputs |
| **Lucide Icon** | `14 px` | `16 px` | `18 px` | `IconStroke` an Font-Weight gekoppelt (`2.0 / 2.25 / 2.5`) |
| **Spinner** (`box / stroke`) | `16 / 2.0 px` | `20 / 2.25 px` | `32 / 2.75 px` | Optischer Kreis-Ausgleich; `Lg = 2×` Body |
| **CloseButton** (`box / r / x.svg`) | `24 / 8 / 16 px` | `28 / 8 / 18 px` | — | `Sm` passt in `36 px` Input (`6 px` Inset); `Md` = `ControlSize::Sm` |
| **Checkbox** (`box / r / row min_h`) | — | `20×20 / 6 / 28 px` | — | `1.0×` Control-Zeilenhöhe, `10 px` Label-Gap |
| **Switch** (`track / thumb / row min_h`) | — | `40×22 / 22×18 / 28 px` | — | `checkbox + 2 px` Höhe, `1.82:1`, `10 px` Label-Gap |
| **Slider** (`row / track / thumb idle`) | — | `28 / 6 / 22×16 px` | — | Identische `28 px` Hit-Zeile & `22 px` Thumb-Breite wie Switch |

---

## 3. Frosted Glass & Oberflächen-Disziplin

- **Grundregel:** Datenflächen (Tabellen, Formulare, Code-Editor, Charts) sind auf beiden Plattformen **immer solid** — maximale Lesbarkeit und kein visuelles Rauschen.
- **Desktop (GPUI):**
  - **Fenster-/Sidebar-Backdrop:** Nativ über `WindowBackgroundAppearance::Blurred` / `MicaBackdrop` konfigurierbar (`Solid` | `Sidebar` | `FullWindow`). Im Modus `Sidebar` bleibt der Arbeitsbereich 100 % opak, nur die Sidebar nutzt leichte Transparenz.
  - **Interne Popovers, Kontextmenüs & Command Palette:** Solide, erhöhte Flächen (`surfaceContainerHigh`) mit klarer `1 px`-Highlight-Border und sauberem Schatten (GPUI ist ein Single-Pass-Forward-Renderer ohne In-Window-`backdrop-filter`).
- **Android (Compose + M3 Expressive):**
  - **Schwebendes Chrome** (Floating Toolbars, Bottom-Sheets, Popover-Menüs) nutzt gezielt **`haze`** (`hazeSource` auf dem scrollenden Inhalt, `hazeEffect` auf dem Floating-Chrome) mit dezentem Tinting und automatischem Solid-Fallback bei `Contrast = High` oder API < 31.

---

## 4. Android-Client-Stack & lokaler CLI-Workflow (M6)

### Verbindliche Bibliotheken (`apps/android`)
- **UI & Adaptive Layouts:** Jetpack Compose + Material 3 Expressive (`material3`) + `material3-adaptive` (`WindowSizeClass`, `NavigationSuiteScaffold`).
- **Navigation:** **Jetpack Navigation 3** (`androidx.navigation3`, stable seit Nov 2025) mit App-eigenem `SnapshotStateList`-Backstack und nativen Multi-Pane-Scenes (Smartphone 1-Pane, Tablet/DeX/Android-Desktop List-Detail 2-Pane).
- **Frosted Chrome:** `dev.chrisbanes.haze:haze` (Apache-2.0).
- **Lokale App-Settings:** `androidx.datastore:datastore-preferences`.
- **Bilder / Blob-Thumbnails:** `coil3` (direkt gegen lokale `blobs/`-Dateien aus dem Bundle).
- **Dependency Injection:** Expliziter `AppContainer` (klassisches Constructor-DI, **kein** Hilt/Dagger-KSP-Overhead).
- **Core-Anbindung:** `skra-ffi` (UniFFI Kotlin-Bindings + `libskra_ffi.so` via `cargo-ndk` für `arm64-v8a` und `x86_64`).

### Lokaler CLI-Workflow (ohne Android Studio)
- **Skill-Referenz (lokal auf Entwickler-Workstation):** `/home/colin/dotfiles/skills/android-dev/SKILL.md` (inkl. Referenzen zu M3 Expressive, Navigation 3, Large Screens, Insets, Compose Performance).
- **Headless Visual Loop (wie GPUI `skra-desktop-preview`):** `android preview render :app --daemon` rendert `@Preview`-Composables in ~1 s als PNGs für multimodale Inspektion.
- **Test-Matrix:** Physisches Pixel 9 (Phone), Samsung Galaxy Tab S9 FE (Tablet / S Pen / DeX) sowie die lokalen AVDs `pixel9_api37`, `tablet_api37` und `desktop_api37` (Android Desktop / Googlebook Free-Form-Windowing).
- **System-Voraussetzung für lokale Rust-FFI-Builds:** Android NDK r30 LTS (`30.0.16248370`, 16-KB-Page-Size-Alignment aktiv) unter `$ANDROID_HOME/ndk/` + `cargo-ndk 4.x` (`-P 28` Platform-Flag).
