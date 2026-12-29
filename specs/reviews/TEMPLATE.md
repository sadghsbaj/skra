# Audit <NNN>: <Kurzer Titel>

- **Audit-ID:** `AUD-YYYY-MM-DD-<NNN>`
- **Datum:** `YYYY-MM-DD`
- **Status:** `open` | `in_progress` | `closed`
- **Scope:** `<Crates / Module / Milestone>`
- **Basis-Commit:** `<git sha>`
- **Abschluss-Commit:** `<git sha oder pending>`
- **Audit-Teams:** `<Anzahl Subagenten & Fokus-Winkel>`
- **Re-Verifikation:** `<Anzahl Durchläufe & Verifier-Subagenten>`

## Zusammenfassung

| Severity | Gemeldet (verifiziert) | `open` | `fixed` | `closed` | `wontfix` |
| --- | ---: | ---: | ---: | ---: | ---: |
| CRITICAL | 0 | 0 | 0 | 0 | 0 |
| HIGH | 0 | 0 | 0 | 0 | 0 |
| MEDIUM | 0 | 0 | 0 | 0 | 0 |
| LOW | 0 | 0 | 0 | 0 | 0 |
| **Gesamt** | **0** | **0** | **0** | **0** | **0** |

## Befund-Übersicht

| ID | Severity | Kategorie | Status | Titel | Fundstelle |
| --- | --- | --- | --- | --- | --- |
| `F-001` | `HIGH` | `security` | `open` | Kurzbeschreibung | `crates/.../file.rs:123` |

---

## Befunde im Detail

### `F-001` — <Prägnanter Titel>
- **Severity:** `CRITICAL` | `HIGH` | `MEDIUM` | `LOW`
- **Kategorie:** `security` | `data-integrity` | `crdt-sync` | `performance` | `rust-idioms` | `architecture` | `testing` | `spec-parity`
- **Status:** `open` | `in_progress` | `fixed` | `closed` | `wontfix`
- **Gemeldet von:** `<Team / Subagent-Rolle>`
- **Fundstelle(n):** `crates/.../file.rs:100-140`
- **Problem & Nachweis:** Konkreter Fehlerpfad, Angriffsvektor oder Mess-/Code-Nachweis.
- **Auswirkung:** Was konkret schiefgeht (Datenverlust, Divergenz, Panic, DoS, O(N²), etc.).
- **Maßnahme / Fix:** Konkrete Änderung + betroffene Dateien + Regressionstest.
- **Re-Verifikation:** `<Datum, Durchlauf, Verifier-Ergebnis: bestätigt / nachgebessert>`

---

## Widerlegte Meldungen (`false_positive`)

> Dokumentiert, damit geprüfte und widerlegte Verdachtsmomente in späteren Audits nicht erneut analysiert werden müssen.

- `<Kurzbeschreibung + Fundstelle>`: Widerlegt, weil `<konkrete Code-Begründung>`.

---

## Verifikations-Protokoll

- **Durchlauf 1 (`YYYY-MM-DD`):** `<Ergebnis der unabhängigen Verifier + Tier-2-Checks>`
