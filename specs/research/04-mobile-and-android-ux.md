# Studie 04: Mobile- & Android-UX bei Datenbank- und Tabellen-Apps (2024–2026)

- **Fokus:** Memento Database Android, Airtable Android, Notion Android, Ninox Android, Obsidian Android, AppSheet/Glide, SailForms, MobiDB, HanDBase, Baserow/NocoDB Mobile sowie native Android-FOSS-Referenzen.
- **Relevanz für Skra:** Primärfokus auf natives Android (Kotlin + Jetpack Compose + Material 3 Expressive) über Budget- bis High-End-Smartphones, Tablets und Android-Laptops.

---

## 1. Warum sich fast alle Datenbank-Apps auf Android schlecht anfühlen

Die Auswertung von Nutzerberichten aus 2024–2026 (`r/Notion`, `r/Airtable`, `r/ObsidianMD`, `r/Anytype`, `r/GalaxyTab`, `r/androidapps`, `r/excel`, `r/googlesheets`, offiziellen Herstellerforen von Airtable, Ninox, Baserow und GitHub-Issues von NocoDB/AppFlowy) zeigt ein klares Muster: Fast alle populären Datenbank-Apps sind **Desktop- oder Cloud-First-Werkzeuge mit einem sekundären Android-Client** — häufig auf Basis von WebViews, Capacitor oder React-Native-Hybriden. Die resultierenden Kernprobleme wiederholen sich plattformübergreifend:

### 1.1 WebView-/Hybrid-Lag, hoher RAM-Bedarf und Kaltstart-Steuer
- **Notion (Android):** Wird auf `r/Notion` durchgängig als träger Web-Wrapper wahrgenommen. Häufige Beschwerden: verzögerte Texteingabe, Ruckeln selbst auf 120-Hz-Displays, hängender System-Zurück-Button und UI-Freezes bei größeren Dashboards oder Inline-Datenbanken. Viele Android-Nutzer weichen für schnelle Erfassung auf Google Keep aus und übertragen Daten später am Desktop.
- **Obsidian (Android):** Trotz Local-First-Architektur kritisierten Nutzer lange die „Startup Tax“: Initialisierung der WebView-/JS-Umgebung, Scannen großer Vaults und Metadaten-Plugins (Dataview, Tasks, Datacore) führten zu mehrsekündigen Kaltstarts — zu langsam für spontane Erfassung. Erst mit neueren mobilen Überarbeitungen (Obsidian Mobile 2.0 / v1.16) wurden Bridge-Overhead reduziert und vermehrt native Android-Komponenten/Sheets eingesetzt.
- **Airtable (Android):** Auf `r/Airtable` und im Airtable-Forum häufen sich Berichte über sehr langsames Laden der Base-Liste, endlose Ladeschleifen beim Ansichts-Wechsel, Abstürze beim Hochladen von Foto-Anhängen sowie Start-Crashes nach Android-OS-Updates.
- **Anytype & AppFlowy (Android):** Auch neuere Local-First-Ansätze kämpfen mobil: Bei Anytype berichten Nutzer über Lag-Spitzen, hohe CPU-/Akku-Last bei großen Seiten und zu viele Taps pro Aktion; bei AppFlowy dokumentieren Issues langsame Ladezeiten bei größeren Datenbanken und Skalierungsprobleme auf kleinen Displays.
- **Günstige Android-Geräte (4–6 GB RAM) & Akku-Drain:** Web-Wrapper (Capacitor 80–150+ MB Baseline-RAM) belasten schwache CPUs durch JS-JIT und DOM-Layouts. Auf Budget-Smartphones führt dies zu Erwärmung, hohem Akkuverbrauch und aggressivem OOM-Kill im Hintergrund — beim App-Wechsel (besonders im Split-Screen) verlieren Wrapper-Apps häufig Scroll-Positionen oder ungespeicherte Eingaben.

### 1.2 Unbenutzbares horizontales Scrollen in Tabellen & Gesten-Konflikte
- **Kontextverlust:** Tabellen wachsen horizontal, Smartphone-Bedienung ist vertikal. Sobald Nutzer nach rechts scrollen, verschwindet die primäre Bezugsspalte (Name/Titel) aus dem Sichtbereich.
- **Konflikt mit Android Predictive Back:** Seit Android 14–16 greift die systemweite Zurück-Wischgeste am linken und rechten Bildschirmrand. Bei vollflächigen Tabellen ohne Randabstand (`0 dp` Padding) führt horizontales Scrollen ständig zu versehentlichem Auslösen der System-Zurück-Geste.
- **Tabellen im mobilen Browser / Live-Preview:** Bei Baserow (kein nativer Mobile-Client), NocoDB, Google Sheets/Excel und Obsidian Bases ist das Bearbeiten breiter Grids auf 360–412 dp breiten Displays faktisch auf Notfall-Ansichten reduziert.

### 1.3 Winzige Touch-Targets & Verfehlen von Fitts's Law
- Herunterskalierte Desktop-Zellen, Checkboxen, Dropdown-Pfeile, Formel-Buttons und Tag-Pills unterschreiten auf Smartphones regelmäßig die Android-Mindestgröße von **48 × 48 dp**.
- Folge: Fehltippen, versehentliches Verschieben von Spaltengrenzen, unbenutzbare Auto-Fill-Anfasser und erzwungenes Pinch-to-Zoom.

### 1.4 Zerstörte Tastatur-, IME- und Formular-UX
- **Verdeckter Kontext:** Die virtuelle Tastatur (Gboard, Samsung Keyboard) belegt 40–60 % des Displays und verdeckt regelmäßig die bearbeitete Zelle, Referenzzeilen oder Validierungsmeldungen.
- **Gboard-/WebView-IME-Bugs:** In WebView-/Capacitor-Apps entstehen systematische Synchronisationsfehler zwischen OS, Native-Container und Web-Viewport (Springen durch Vorschlagsleiste, abrupte Höhenänderung +60–120 dp beim Emoji-Panel, doppeltes Padding unter Android-15+ Edge-to-Edge).
- **Externe Tastaturen & Cursor-Sprünge:** Formatierungs-Toolbars verschwinden bei Bluetooth-Tastaturen oder Checkbox-Klicks lassen die Seite sprunghaft zum versteckten Textcursor zurückspringen.

### 1.5 Fehlende Tablet-, Querformat- und Split-Screen-Anpassung
- Auf Android-Tablets (z. B. Galaxy Tab) behandeln viele Apps das Gerät wie ein vergrößertes Smartphone oder brechen im Querformat und im Samsung-Multi-Window-Split-Screen (`r/GalaxyTab`):
  - Fixe Seitenleisten fressen im Split-Screen den Großteil der halbierten Breite.
  - Airtable-Interfaces melden auf Android-Tablets häufig fehlende Mobile-Kompatibilität („Bitte Desktop-Ansicht nutzen“) oder Detail-Buttons reagieren nicht.
  - Systematische Android-vs.-iOS-Benachteiligung: Mobile Fixes und Tablet-Anpassungen landen bei Airtable und Notion deutlich später und instabiler auf Android als auf iPadOS.

### 1.6 Kaputter, fehlender oder künstlich limitierter Offline-Modus
- **Airtable & NocoDB:** Kein echter Offline-Modus. Ohne Netz (Keller, Lager, Baustelle, Zug) drohen endlose Spinner und Datenverlust.
- **Glide:** Als PWA primär online-abhängig.
- **Notion (Offline-Modus 2025/2026):** Stark negativ aufgenommen auf `r/Notion`: Jede Seite muss manuell als „Offline verfügbar“ markiert werden; Unterseiten werden nicht automatisch mitgeladen; große Datenbanken funktionieren offline nur stark eingeschränkt; künstliche Plan-Limits (Free ~200 Seiten).
- **Ninox:** Grundsätzlich offline-fähig, Nutzer melden aber Sync-Verzögerungen, leere Ansichten nach Reconnect bis zum manuellen Refresh, Lag bei `select()`-Formeln in großen Tabellen sowie Frust über das strikte Blockieren gerooteter Android-Geräte.
- **Anytype:** Große Anhänge werden je nach Setup erst on-demand vom Hauptknoten gestreamt.

### 1.7 „View-Only“-Degradierung auf Mobile
- Bei Airtable fehlen auf Android grundlegende Struktur-Funktionen (kein Bearbeiten von Rollups, Lookups, Formeln oder komplexem Schema). Die Android-App degradiert zum Companion-Viewer statt zu einem eigenständigen Werkzeug.

---

## 2. Was die wenigen guten mobilen / nativen Android-Apps richtig machen

### 2.1 Memento Database (Android) — die Referenz für mobile Datenbank-Funktionalität
- **Formular-zentrierte Dateneingabe statt Grid-Zwang:** Vertikal scrollbare Formulare mit über 20 typisierten Feldtypen (Text, Zahl, Datum, Auswahl, GPS, Barcode, NFC, Bild, Datei, Berechnungen).
- **Kontextabhängige Ansichten:** Wechsel zwischen Liste, Karten, Tabelle, Kalender und Karte je nach Aufgabe und Bildschirmgröße.
- **Echtes Local-First & schnelle Offline-Suche:** Lokale Volltext- und Feldsuche ohne Netz.
- **Tiefe Android-Integration:** Home-Screen-Widgets, Android Share-Sheet, eingebauter Barcode-/QR- und NFC-Scanner, Tasker-Plugin.
- **Schwächen von Memento (Chance für Skra):** Oberfläche wirkt oft klinisch/altbacken und überladen; steile Lernkurve bei komplexen Relationen; proprietär mit Abo-Paywalls für Sync-/Bibliotheksfunktionen.

### 2.2 SailForms, MobiDB & HanDBase — Lektionen der Veteranen
- **SailForms:** Extrem geringer Ressourcenverbrauch, sofortiger Kaltstart selbst auf schwacher Hardware, klare Formular-Eingabe und lokaler CSV/XML-Export (aber veraltete UI und inzwischen eingestellt).
- **MobiDB:** Zeigt, dass echte Eltern-Kind-Relationen (Nested Child Tables, Lookups) lokal auf Android machbar sind, leidet aber unter zu hoher UI-Dichte auf Smartphones.
- **HanDBase:** Wichtige Android-Warnung — durch Scoped Storage landen `.pdb`-Dateien in einer unzugänglichen App-Sandbox, was lokale Backups und Dateiaustausch massiv erschwert.

### 2.3 AppSheet (Offline-Feldeinsatz) vs. Glide (UI-Ästhetik)
- **AppSheet** überzeugt im Außendienst durch robuste Offline-Queue, Barcode, GPS und Signaturfelder, verliert aber durch altbackene UI und trägen Sync bei virtuellen Spalten.
- **Glide** liefert moderne mobile Ästhetik, scheitert aber als PWA an echtem Offline-Betrieb und Usage-Credits.
- **Marktlücke:** Keine etablierte Plattform vereint derzeit **moderne native Android-UX + echtes Offline-First + volle relationale Stärke + Open Source**.

### 2.4 Obsidian Mobile 2.0 (v1.16) & Native FOSS-Referenzen
- **Obsidian Mobile 2.0:** Deutliche UX-Sprünge durch Ersatz von Web-Elementen durch native Android-Sheets, Quick-Capture-Widgets, App-Shortcuts, Quick-Settings-Tiles und kontextsensitive Tabellen-Toolbars über der Tastatur.
- **Markor / Openreads:** Instant-Kaltstart, Einhand-Bedienung, Share-Sheet-Intake, 100 % offline ohne Account/Telemetrie.
- **Binary Eye, MakeACopy, FairScan, OSS Document Scanner:** Zeigen, dass Barcode-Erkennung (ZXing) und Dokumentenscanning mit Perspektivkorrektur und On-Device-OCR (OpenCV + Tesseract) **ohne Google Play Services / ML Kit** und F-Droid-kompatibel realisierbar sind.

---

## 3. Welche mobilen Features Nutzer lieben oder schmerzlich vermissen

1. **Instant Quick Capture (Glance-Widgets, App-Shortcuts, Quick-Settings-Tiles):** Eintrag (Ausgabe, Buch, Messwert, Inventar) in < 2 Sekunden erfassen, ohne erst durch Hierarchien zu navigieren.
2. **Android Share-Sheet-Intake (`ACTION_SEND` / `ACTION_SEND_MULTIPLE`):** URLs, Text, Fotos, PDFs oder Kassenbons aus beliebigen Apps direkt mit Feld-Mapping in eine Ziel-Tabelle teilen (viele Nutzer missbrauchen mangels sauberer DB-Integration Telegram „Saved Messages“ als Ersatz).
3. **Offline Barcode-, QR- und optional NFC-Scanner als nativer Feldtyp:** Extrem beliebt für Inventar, Lager, Bücher, Medien und Haushalt — inkl. Batch-Scan-Modus und komplett offline (CameraX + ZXing).
4. **Beleg- & Dokumentenscan mit Perspektivkorrektur (optional lokales OCR):** Häufig als „Missing Link“ genannt; idealerweise ohne Google-Play-Services-Zwang (FOSS-Engine oder saubere Intent-Übergabe).
5. **Echte Einhand-Bedienung (Daumenzone / Bottom-First UX):** Navigation, Suche, Filter-Sheets und „Speichern“-Aktionen am unteren Bildschirmrand statt in der oberen rechten Ecke.
6. **Sofortige Offline-Suche & Filterung (< 50 ms):** Lokale SQLite-FTS5-Volltextsuche mit Filter-Chips (Datum, Tags, Relationen) ohne Netz und ohne Lag.
7. **Master-Detail & Multi-Window auf Tablets:** Links durchsuchbare Liste/Tabelle, rechts vollständiger Datensatz inkl. verknüpfter Untertabellen.
8. **Minimale Berechtigungen & transparente Dateien:** Android **Photo Picker (`PickVisualMedia`)** (0 Speicherberechtigungen), **Storage Access Framework (SAF)** für Dokumente/Backups/Export (keine `READ_MEDIA_*` nötig), keine erzwungene `INTERNET`-Berechtigung im Offline-Kern.

---

## 4. Zielbild pro Android-Geräteklasse (Material 3 Expressive & Adaptive)

Layout-Entscheidungen richten sich strikt nach **Window Size Class & Eingabemodus (Touch vs. Tastatur/Maus)**, niemals starr nach `isTablet` oder Orientierung.

### 4.1 Smartphone (Compact, < 600 dp — Budget bis High-End)
- **Standard-Ansicht:** Strukturierte, scannbare **Listen- oder Kartenansicht** (Primärfeld + 2–3 Metadaten-Chips), **nicht** die 10-Spalten-Tabelle. Die Tabellenansicht (Grid) bleibt per 1-Tap erreichbar — mit fixierter linker Spalte, Schatten-Indikator und Randabstand gegen Predictive-Back-Konflikte.
- **Navigation & Aktionen:** Unten verankerte `NavigationBar` bzw. M3 Expressive `HorizontalFloatingToolbar` (klappt beim Scrollen ein) + FAB / `SplitButton` („+ Neu“ / „Scannen“ / „Vorlage“).
- **Bearbeitung:** Tippen öffnet dediziertes **Formular oder Modal Bottom Sheet** statt fummeliger Inline-Zellen; strikt typisierte Tastaturen + kompakte **IME-Aktionsleiste** („Vorheriges / Nächstes Feld / Fertig“) direkt über Gboard.
- **Performance:** Kaltstart < 500 ms selbst auf günstiger Hardware (Baseline Profiles + R8 Full Mode), 60/120 fps, null Spinner für lokale Daten.

### 4.2 Tablet & Foldable (Medium / Expanded, 600–1200 dp + Split-Screen)
- **`NavigationSuiteScaffold`** schaltet automatisch auf M3 Expressive Navigation Rail (Collapsed im Hochformat, Expanded auf großen Tablets).
- **`ListDetailPaneScaffold` (Master-Detail):** Links Liste/Tabelle/Kanban, rechts vollständiges Datensatz-Formular inkl. eingebetteter Untertabellen (1:n / n:m); optionaler dritter Supporting-Pane für Filter oder PDF-/Beleg-Vorschau.
- **Split-Screen-Resilienz:** Im halben Multi-Window-Split-Screen kollabiert das Layout sauber auf Compact ohne abgeschnittene Sidebars oder State-Verlust.

### 4.3 Android-Laptop / Desktop-Modus (Expanded > 1200 dp, Android Desktop Windowing, Samsung DeX, Chromebooks)
- **Desktop-Grid-UX:** Höhere Informationsdichte im Pointer-Modus; volle **Tastaturnavigation** (Pfeiltasten, `Enter`/`F2`, `Tab`/`Shift+Tab`, `Escape`, `Ctrl+C/V/Z/F/N/S`, exponiert im Android Keyboard Shortcuts Helper).
- **Maus & Pointer:** Hover-Zustände (`Modifier.hoverable`), Rechtsklick-Kontextmenüs (`isSecondaryPressed`) auf Zeilen/Spaltenköpfen/Zellen, Spaltenbreiten per Maus ziehen.
- **Windowing:** `WindowInsets.captionBar`, **Multi-Instance-Support** (zwei Tabellen/DBs nebeneinander) und natives **Drag & Drop** von Dateien/Bildern aus anderen Fenstern.

---

## 5. Konkrete Do/Don't-Regeln für Skra

### Architektur & Performance
- **[DO]** 100 % nativ in Kotlin + Jetpack Compose + Rust/SQLite-Core (ohne WebView im Kernpfad).
- **[DO]** `androidx.baselineprofile` + Macrobenchmark auf realer Low-End-Hardware + R8 Full Mode in jeden Release-Build.
- **[DO]** Stabile `key`-IDs, `@Immutable`-Modelle und Phase-Deferral (`offset {}`, `graphicsLayer {}`) in allen Lazy-Listen/Grids; schwere Queries/Formeln asynchron + materialisiert.
- **[DON'T]** Niemals ungepaginierte Tabellen, tief verschachtelte `weight`-Modifiers oder Schatten pro Zelle in großen Grids.

### Tabellen, Touch & Tastatur
- **[DO]** Listen-/Kartenansicht als Smartphone-Default; Grid als 1-Tap-Zweitansicht mit Sticky-Spalte und Edge-Handling gegen Predictive Back.
- **[DO]** Mindestens **48 × 48 dp** Touch-Targets für alle interaktiven Elemente; Formular-/Sheet-Bearbeitung am Smartphone.
- **[DO]** Edge-to-Edge + `imePadding()` + `BringIntoViewRequester` explizit gegen Gboard (Vorschlagsleiste, Emoji-Panel) und Samsung Keyboard unter Android 15/16 testen; Drafts automatisch in SQLite / `SavedStateHandle` sichern.
- **[DON'T]** Niemals `systemGestureExclusionRects` großflächig missbrauchen; niemals Pinch-to-Zoom als Tabellen-Lösung; niemals „Speichern“ nur oben rechts verstecken.

### Offline, Privacy & Adaptive
- **[DO]** 100 % volle Offline-Funktionalität inkl. Schema-Bearbeitung, Formeln, Suche, Relationen und Scanning (kein manuelles „Offline verfügbar machen“).
- **[DO]** Zero-Permission-Dateizugriff über Photo Picker & SAF; FOSS-Scanning ohne Google-Play-Services-Zwang; transparente Exporte.
- **[DON'T]** Niemals gerootete Geräte oder Custom-ROMs aussperren (Lektion aus Ninox); niemals Schema-Bearbeitung auf Mobile sperren (Lektion aus Airtable); niemals Layouts an `isTablet` statt Window Size Classes koppeln.

---

## 6. Quellen & Referenzen
- Android Developers: Material 3 Expressive (`m3.material.io/blog/building-with-m3-expressive`, Toolbars, Split Button, Navigation Rail), Adaptive Layouts (`ListDetailPaneScaffold`, `NavigationSuiteScaffold`), Desktop Windowing, Predictive Back, Photo Picker, Glance Widgets, Baseline Profiles (`developer.android.com`).
- Hersteller-Dokus & Foren (2024–2026): Notion Help (*Working offline*), Airtable Support & Community, Obsidian Help & Forum (Mobile 2.0 / v1.16), NocoDB GitHub (`nocodb/nocodb`), Baserow Community (`community.baserow.io`), Ninox Forum.
- Communities & FOSS-Referenzen: `r/androidapps`, `r/fossdroid`, `r/Airtable`, `r/Notion`, `r/ObsidianMD`, `r/Anytype`, `r/GalaxyTab`, `r/AppSheet`, `r/excel`, `r/googlesheets`; F-Droid-Apps *Markor*, *Binary Eye*, *MakeACopy*, *OSS Document Scanner*, *FairScan*, *Openreads*.
