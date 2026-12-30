# Reviews & Red-Team Audits

Dieser Ordner dokumentiert strukturierte Codebase-Reviews, Red-Team-Audits und Sicherheits-/Performance-Prüfungen über den gesamten Lebenszyklus von Skra. Ziel ist vollständige Nachvollziehbarkeit: Wenn später ein Fehler oder eine Regression auftaucht, lässt sich sofort prüfen, ob und wie das Thema bereits auditiert und behoben wurde.

## Dateikonvention

- `README.md` — Prozess, Status-Lebenszyklus und Regeln (diese Datei).
- `TEMPLATE.md` — Wiederverwendbare Vorlage für jedes neue Review / Audit.
- `<NNN>-<scope-slug>.md` — Fortlaufend nummerierte Audit-Berichte (z. B. `001-rust-core-m0-m3-full-audit.md`).

## Befund-IDs & Kategorien

Jeder Befund innerhalb eines Audits erhält eine stabile ID (`F-001`, `F-002`, ...) sowie eine feste Kategorie und Severity:

- **Severities:** `CRITICAL`, `HIGH`, `MEDIUM`, `LOW`, `INFO`
- **Kategorien:** `security`, `data-integrity`, `crdt-sync`, `performance`, `rust-idioms`, `architecture`, `testing`, `spec-parity`

## Status-Lebenszyklus

| Status | Bedeutung |
| --- | --- |
| `open` | Verifizierter Befund, noch nicht behoben. |
| `in_progress` | Fix wird aktuell umgesetzt. |
| `fixed` | Fix + Regressionstest implementiert; wartet auf unabhängige Re-Verifikation. |
| `closed` | Durch unabhängige Re-Verifikation bestätigt (inkl. Prüfer-Nachweis & Datum/Commit). |
| `wontfix` | Bewusst nicht geändert (mit verbindlicher Begründung / Trade-off). |
| `false_positive` | Vom Auditor gemeldet, bei Code-Prüfung widerlegt (dokumentiert, damit es nicht erneut gemeldet wird). |

## Standard-Ablauf (Audit → Fix → Re-Verify Loop)

1. **Audit (Red-Team / Review):** Mehrere unabhängige Subagenten prüfen klar abgegrenzte Themenwinkel (`security`, `data-integrity`, `performance`, `rust-idioms`, `testing`/`spec-parity`) ausschließlich code-basiert mit exakten Dateipfaden und Zeilennummern.
2. **Triage & Deduplizierung:** Der Orchestrator verifiziert jeden gemeldeten Befund gegen den echten Code, fasst Duplikate zusammen, markiert widerlegte Meldungen als `false_positive` und schreibt den konsolidierten Bericht aus `TEMPLATE.md`.
3. **Behebung & Regressionstests:** Alle bestätigten `CRITICAL`/`HIGH`/`MEDIUM`-Befunde (und sinnvolle `LOW`-Befunde) werden behoben; jeder substanzielle Fix erhält einen gezielten Regressionstest. Status wechselt auf `fixed`.
4. **Unabhängige Re-Verifikation (Loop):** 2–3 frische Subagenten prüfen den Audit-Bericht und die geänderten Dateien unabhängig auf:
   - vollständige Behebung jedes `fixed`-Befunds,
   - neue Folgefehler / Regressionen durch die Fixes.
   - Werden Mängel oder neue Befunde entdeckt, bleiben/werden Einträge `open` (oder neue `F-xxx` ergänzt) und der Loop wiederholt sich, bis **0 `open`-Befunde** verbleiben.
5. **Abschluss:** Alle bestätigten Fixes werden auf `closed` gesetzt, Tier-2-Checks laufen grün, Commit wird SSH-signiert und gepusht.

## Index aller Audits

| Nr. | Datei | Scope | Datum | Status |
| --- | --- | --- | --- | --- |
| 001 | [001-rust-core-m0-m3-full-audit.md](001-rust-core-m0-m3-full-audit.md) | Gesamter Rust-Core (M0–M3) | 2026-12-29 | `closed` |
| 002 | [002-pre-m5-contracts-exchange-render-ffi-audit.md](002-pre-m5-contracts-exchange-render-ffi-audit.md) | Pre-M5 Core Completion: Schema v5, Exchange, Contracts, Render-IR & UniFFI (M3b + M4) | 2026-12-30 | `closed` |
