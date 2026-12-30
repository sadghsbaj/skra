# ADR-0006: Native Desktop Client mit GPUI + `gpui-kit` (Go/No-Go-Spike)

- **Status:** Accepted (Go/No-Go-Spike am 2026-12-30 bestanden)
- **Datum:** 2026-12-30
- **Entscheider:** Colin (Founder), Orchestrator (Architekt)
- **Ersetzt:** Abschnitt 3 („Desktop UI: Tauri v2“) in [ADR-0001](0001-stack-monorepo-and-rendering.md)

---

## Kontext

In [ADR-0001](0001-stack-monorepo-and-rendering.md) war ursprünglich **Tauri v2** (WebView + React) als Desktop-Client vorgesehen. Lokale Benchmarks des Founders auf Linux und Windows zeigten jedoch:
- **Tauri v2** spart gegenüber Electron bei RAM und Startzeit nur begrenzt, leidet aber unter **WebKitGTK auf Linux** (u. a. 60-FPS-Cap statt 120–240 FPS, Plattform-Rendering-Divergenzen zwischen WebView2, WebKitGTK und WKWebView).
- **Tauri v2 ist damit ausgeschieden.** Die verbleibenden realistischen Optionen für M5 sind:
  1. **GPUI + `gpui-kit` (`gpui = "=0.3.0"`, `gpui-kit = "1.2"`, Apache-2.0)** — 100 % nativer GPU-beschleunigter Rust-Desktop-Client direkt gegen die Skra-Core-Crates.
  2. **Electron + Rust-Core (`NAPI-RS`)** — konsistente Chromium-Engine (120+ FPS), großes Web-Ökosystem, aber hoher RAM-Bedarf, Prozess-/IPC-Grenze und keine native App.

Seit 2026 ist `zed-industries/gpui` als eigenständiges Open-Source-Crate (`Apache-2.0`) mit DirectX 11 / DirectWrite (Windows), Vulkan über Wayland & X11 (Linux), Metal (macOS), AccessKit-Accessibility und eingebautem Headless-Offscreen-Renderer verfügbar. `longbridge/gpui-component` (`gpui-kit`, `Apache-2.0`) liefert darauf aufbauend virtualisierte Data-Tables, `VirtualList`, Dock/Split-Panes, Form-Controls, Tree-Sitter-Code-Editoren, Inspector, `driver`-Automatisierung und `HeadlessAppContext::capture_screenshot`.

---

## Entscheidung

Wir evaluieren **GPUI + `gpui-kit`** als primären Desktop-Client für Skra (Windows, Linux, macOS) in einem **isolierten Go/No-Go-Spike** unter `apps/desktop/`, bevor der vollständige M5-Ausbau startet.

### 1. Monorepo- & Build-Isolation
- `apps/desktop/` ist ein **eigenständiger Cargo-Workspace** (`exclude = ["fuzz", "references", "apps/desktop"]` im Root-[Cargo.toml](../../Cargo.toml)), der die Skra-Core-Crates per lokalem Pfad (`../../crates/skra-*`) einbindet.
- **Vorteile:**
  - `cargo tier1` / `tier2` im Core bleiben bei ~3 s und werden niemals durch GPU-/Windowing-Dependencies ausgebremst.
  - Der Android-NDK-Build (`skra-ffi`) hat keinerlei transitive Berührung mit `gpui`.
  - `apps/desktop/.cargo/config.toml` nutzt auf Linux den `mold`-Linker sowie `[profile.dev.package."*"] opt-level = 2`, damit 100k-Zeilen-Scrolling schon im Dev-Build mit 120+ FPS läuft und inkrementelle UI-Edits in ~1–3 s linken.

### 2. Design-Token-Parität (OKLCH SSOT)
- `xtask codegen-tokens` generiert aus [schemas/tokens/design-tokens.json](../../schemas/tokens/design-tokens.json) deterministisch ein drittes Artefakt: **`schemas/generated/tokens.rs`** (neben `tokens.css` und `SkraTokens.kt`).
- Alle GPUI-Farb-, Spacing-, Radius-, Typografie- und Spring-Konstanten stammen aus exakt derselben OKLCH-Quelle wie Android Jetpack Compose.

### 3. Headless PNG-Visual-Feedback & Agent-Workflow
- `apps/desktop` enthält eine dedizierte Preview-/Verification-Binary (`skra-desktop-preview`, hinter dem `headless-preview`-Feature), die über `gpui_kit::HeadlessAppContext` + `current_headless_renderer` (Mesa `lavapipe` auf Linux, Metal auf macOS) pixel-deterministische PNG-Screenshots von Light-/Dark-Szenen erzeugt.
- KI-Agenten prüfen ihre UI-Änderungen direkt multimodal per PNG-Inspektion und über semantische `TestQueryExt`-Assertions (`window.find(...)`), ohne Display-Server oder Browser.
- Lokale Upstream-Referenzen (`zed-industries/gpui`, `longbridge/gpui-component`) liegen gitignoriert unter `references/` (nicht im Git-Verlauf, von Cargo ausgeschlossen).

### 4. Verifizierte Go/No-Go-Ergebnisse (Spike bestanden)
Alle 6 Go/No-Go-Kriterien wurden in `apps/desktop/` empirisch verifiziert:
1. **100k-Zeilen-Tabelle:** 100.000 echte `skra-storage`-v5-Datensätze (Seed 157–199 ms, Initial-Query + `GROUP BY` 80–105 ms) flüssig virtualisiert in `gpui-kit` `DataTable`, Filter/Sort in 1,9–3,5 ms (ungefiltert) bzw. 27,5 ms (Volltext `München` im Dev-Build).
2. **Vektor-Chart aus `skra-render`:** Reale `skra_render::ChartScene` (Bar- & Area-Chart) rendert direkt über GPUI `canvas()` + `PathBuilder` / `paint_path` inkl. Achsen, Labels und OKLCH-Farben.
3. **Interaktion & Eingabe:** Drag-and-Drop KPI-Karten, deutsche Umlaute (`München`, `Zürich`, `Überfällig`), `SpringAnimation` (mit nativem `cx.set_reduce_motion(bool)`) und nativer Dateidialog (`prompt_for_paths`) laufen sauber unter Wayland.
4. **Headless PNG-Preview:** Deterministische 2880×1800-HiDPI-PNGs (Light, Dark, gefiltert) in 199–365 ms über Mesa Lavapipe ohne Display-Server, inkl. semantischer `window.find(...)`-Prüfung und multimodaler Inspektion.
5. **Supply-Chain & Build-Hygiene:** `apps/desktop` kompiliert warning-free unter `-D warnings` (`#![forbid(unsafe_code)]`, `unwrap`/`expect`/`panic` denied), inkrementeller Rebuild + `mold`-Link dauert 3,5 s, Offline-Lizenz-Audit über alle 896 Crates (`--all-features`) ergab 0 GPL-only/AGPL/unlizenzierte Crates. Wayland ist Standard, `x11` ist optionales Feature.
6. **Subjektives Native-Feel:** Vom Founder lokal unter Fedora/Wayland getestet und für M5 freigegeben.

### 5. Fenster-Backdrop & Frosted-Glass-Grenzen in GPUI
- **Unterstützt (nativ):** `WindowBackgroundAppearance::Blurred` (macOS `NSVisualEffectView`, Windows Acrylic, Linux Wayland `ext-background-effect-v1`) sowie `MicaBackdrop` / `MicaAltBackdrop` (Windows 11). Damit unterstützen wir das optionale User-Setting `WindowBackdrop: Solid (Default) | Sidebar | FullWindow` (automatischer Fallback auf `Solid` bei `Contrast = High`).
- **Nicht unterstützt (bewusste Architektur-Grenze):** Per-Element CSS-`backdrop-filter` auf internen In-Window-Overlays (`deferred`). Interne Menüs, Popovers und die Command Palette werden daher konsistent als **solid elevated surfaces** mit scharfer `1 px`-Border und weichem Schatten gezeichnet (siehe [07-client-design-system-and-preferences.md](../architecture/07-client-design-system-and-preferences.md)).

---

## Konsequenzen

- **Positiv:** Echter nativer Desktop-Client (0 Electron, 0 WebView, 0 IPC-Serialisierung), volle 120–240 FPS auf Linux/Windows/macOS, direkte Nutzung von `skra-render`, deterministisches Headless-PNG-Testing für Agents & CI.
- **Trade-offs:** Pre-1.0-API-Entwicklung bei `gpui` (`0.3.x`) erfordert gepinnte Versionen; komplexe Layout-Morphs (`FLIP`/`NumberFlow`) erfordern gezielten Eigenbau statt fertiger Web-Libraries; Linux-Systembibliotheken (`vulkan`, `wayland`/`x11`, `fontconfig`) müssen in CI installiert werden.
