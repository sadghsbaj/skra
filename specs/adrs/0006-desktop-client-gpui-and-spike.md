# ADR-0006: Native Desktop Client mit GPUI + `gpui-kit` (Go/No-Go-Spike)

- **Status:** Proposed (validiert durch M5 Go/No-Go-Spike)
- **Datum:** 2026-12-30
- **Entscheider:** Colin (Founder), Orchestrator (Architekt)
- **Ersetzt teilweise:** Abschnitt 3 („Desktop UI: Tauri v2“) in [ADR-0001](0001-stack-monorepo-and-rendering.md)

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

### 4. Verbindliche Go/No-Go-Kriterien für den Spike
GPUI wird als finaler M5-Stack angenommen (`Status: Accepted`), wenn der Spike alle 6 Kriterien erfüllt:
1. **100k-Zeilen-Tabelle:** Echte 100.000 Datensätze aus `skra-storage`/`skra-query` in `gpui-kit` `DataTable` flüssig scrollbar, filterbar und sortierbar ohne UI-Thread-Blockade.
2. **Vektor-Chart aus `skra-render`:** Eine reale `skra_render::ChartScene` rendert direkt über GPUI `canvas()` + `PathBuilder` / `paint_path` inkl. Achsen, Balken/Linien und Theme-Farben.
3. **Interaktion & Eingabe:** Drag-and-Drop (Karten-/Widget-Umordnung), deutsche Umlaute/Texteingabe im `Input`, Spring-Animation und nativer Dateidialog (`prompt_for_paths`) funktionieren sauber auf Linux.
4. **Headless PNG-Preview:** Deterministische Light- & Dark-Mode-PNGs werden ohne Monitor/Display-Server erzeugt und visuell verifiziert.
5. **Supply-Chain & Build-Hygiene:** `apps/desktop` kompiliert warning-free unter `-D warnings` (keine `unwrap`/`expect`/`panic!` im App-Code), Lizenzen sind kompatibel mit Apache-2.0 (`deny.toml`), und inkrementelle Rebuilds bleiben schnell (< 5 s).
6. **Subjektives Native-Feel:** Der Founder testet die native Binary lokal auf Linux und bestätigt das Bediengefühl.

**Fallback bei No-Go:** Scheitert ein Kriterium fundamental (z. B. IME/Umlaute, GPU-Treiber-Stabilität, DnD-Feel oder unlösbare Lizenz-/Plattform-Probleme), wird ohne Verlust an Core-Code auf **Electron + NAPI-RS** umgeschwenkt.

---

## Konsequenzen

- **Positiv:** Echter nativer Desktop-Client (0 Electron, 0 WebView, 0 IPC-Serialisierung), volle 120–240 FPS auf Linux/Windows/macOS, direkte Nutzung von `skra-render`, deterministisches Headless-PNG-Testing für Agents & CI.
- **Trade-offs:** Pre-1.0-API-Entwicklung bei `gpui` (`0.3.x`) erfordert gepinnte Versionen; komplexe Layout-Morphs (`FLIP`/`NumberFlow`) erfordern gezielten Eigenbau statt fertiger Web-Libraries; Linux-Systembibliotheken (`vulkan`, `wayland`/`x11`, `fontconfig`) müssen in CI installiert werden.
