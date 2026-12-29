# ADR-0003: Multi-Device-Sync, Konfliktauflösung & Post-Quantum-Verschlüsselung

- **Status:** Accepted
- **Datum:** 2026-12-28
- **Entscheider:** Colin (Founder), Orchestrator (Architekt)
- **Bezug:** [ADR-0001](0001-stack-monorepo-and-rendering.md), [ADR-0002](0002-sqlite-data-model-and-migrations.md)

---

## Kontext

Skra erfordert keinen Account und keinen zentralen Skra-Server, muss aber für Single-User-Multi-Device-Szenarien (mehrere Android-Geräte, Tablet, Desktop) absolut zuverlässig, schnell, verständlich und kryptografisch sicher synchronisieren — sowohl direkt im lokalen WLAN als auch asynchron über nutzereigenen Cloud-/Dateispeicher (BYO-Storage).

Gleichzeitig sollen moderne kryptografische Standards inklusive **Post-Quantum-Schutz** („Harvest Now, Decrypt Later“) und **Crypto-Agility** von Tag 1 sauber eingeplant werden.

---

## Entscheidungen

### 1. Grundregel: Niemals live `data.sqlite` syncen
- `data.sqlite` (inkl. `-wal`/`-shm`) wird **niemals** als Datei über Cloud, LAN oder Syncthing kopiert oder überschrieben.
- Stattdessen synchronisieren Geräte ausschließlich:
  1. **Unveränderliche, append-only OpLog-Batches** pro Gerät: `ops/<node_id>/<seq>.enc`
  2. **Unveränderliche, inhaltsadressierte Blobs:** `blobs/<blake3>.enc` (optional **lazy / on-demand** auf Smartphones mit begrenztem Speicher)
- **Eigenschaften:**
  - Zwei Geräte schreiben niemals dieselbe Datei → null Dateikonflikte auf WebDAV, S3, Drive, Dropbox oder Syncthing-Ordnern.
  - Vollständig idempotent und reihenfolgeunabhängig.

### 2. Einheitliches Operation-Log (`SyncOp`)
Alle Daten-, Schema- und Artefakt-Änderungen laufen über typisierte, atomare Operationen mit `op_id` (UUIDv7) und `HlcTimestamp` `(physical_ms, counter, node_id)`:
- `CellSet { table_id, record_id, column_id, value }`
- `RecordTombstone { table_id, record_id, deleted_at }`
- `RelationLink` / `RelationUnlink` (für N:M-Join-Tabellen)
- `SchemaOp` (Tabellen-/Spalten-Anlage, Display-Umbenennung, Typwechsel, Constraints — dank stabiler physischer IDs `t_<id>`/`c_<id>` aus ADR-0002 kollisionsfrei)
- `ArtifactSet` (Views, Dashboards, Formulare, Skripte)

**Compaction / Checkpoints:** Periodisch können verschlüsselte, kompaktierte Checkpoints erzeugt werden, damit neue Geräte nach jahrelanger Nutzung nicht Millionen historischer Einzel-Ops nachspielen müssen.

### 3. Deterministische Konfliktauflösung ohne stillen Datenverlust
- **Verschiedene Zellen desselben Datensatzes:** Nahtloser automatischer Merge ohne Konflikt.
- **Dieselbe Zelle offline auf mehreren Geräten geändert:** Deterministischer Gewinner über totale `HlcTimestamp`-Ordnung (`LWW` auf Zellenebene). Der unterlegene Wert wird **immer** mit Gerät, Zeitstempel und Kontext in `_skra_conflicts` konserviert (1-Klick-Wiederherstellung im Konflikt-Center).
- **Update vs. Delete:** HLC entscheidet den aktuellen Zustand, **zusätzlich** wird der Fall als Konflikt in `_skra_conflicts` vermerkt, sodass offline bearbeitete Datensätze niemals still im Papierkorb verschwinden.
- **Schema-vs.-Daten-Konflikt** (z. B. Typwechsel `Text → Decimal` auf Gerät A, gleichzeitig Text-Eingabe auf Gerät B): Sync bricht nicht ab; nicht-parsbare Werte landen verlustfrei in `_skra_cell_issues` (Quarantäne aus ADR-0002).
- **Clock-Skew-Schutz:** HLC-Max-Drift-Guard erkennt extrem verstellte Systemuhren und warnt den Nutzer.

### 3.1 Vier verbindliche Sync-Schutzschilde (Lehren aus Local-First-Postmortems)
1. **Unabhängige lokale Auto-Snapshots („Sync ist kein Backup“):** Vor größeren Sync-Merges und Schema-Migrationen erstellt Skra automatische Point-in-Time-Snapshots über die SQLite Online-Backup-API — physisch getrennt vom Sync-State (nicht durch fehlerhafte Sync-Deltas überschreibbar).
2. **Massenlöschungs-Fail-Safe (Joplin-Lehre):** Würde ein eingehender Sync-Batch mehr als einen konfigurierbaren Schwellwert löschen (z. B. > 20 % einer Tabelle oder > 50 Datensätze auf einmal), pausiert der Sync automatisch und verlangt explizite Nutzerfreigabe.
3. **Defensive Delta-Validierung & „Start-Fresh“-Schutz:** Jedes eingehende Remote-Op wird vor dem Anwenden streng gegen Schema und Invarianten geprüft (Schutz gegen „Viral CRDT Bugs“). Beim Erst-Pairing eines neuen, leeren Geräts darf ein leerer lokaler Stand niemals bestehende Peer-Daten überschreiben (Anytype-Lehre).
4. **Aktive Cloud-Ordner-Warnung:** Erkennt Skra, dass ein Live-DB-Ordner (`data.sqlite`) in einem fremden Datei-Sync-Ordner (iCloud, Dropbox, OneDrive, aktiver Syncthing-Ordner) liegt, warnt die App aktiv vor SQLite-Korruption und verweist auf den sicheren Local-Folder-Sync-Adapter.

### 4. End-to-End-Verschlüsselung, Post-Quantum-Schutz & Crypto-Agility

#### 4.1 Schlüsselmodell & Pairing (Zero-Knowledge, ohne Account/Server)
- Pro Datenbank existiert ein zufälliger **256-bit `SyncKey`** (gespeichert im OS-Keychain / Android Keystore).
- **Geräte-Pairing:** QR-Code (oder Copy-Code für Desktop↔Desktop) überträgt `db_id` + `SyncKey` (+ Device-Identität) direkt ohne Server.
- **Optionaler Recovery-Key / Passphrase:** Ableitung über **Argon2id** zur Wiederherstellung aus einem BYO-Cloud-Bucket bei Verlust aller Geräte.

#### 4.2 Post-Quantum-Bewertung & konkrete Algorithmen
- **Data-at-Rest & BYO-Cloud-Sync (bereits quantensicher):**
  - Chunks und Blobs werden rein symmetrisch mit **XChaCha20-Poly1305 (AEAD)** und Subkeys aus **BLAKE3-KDF** (abgeleitet vom 256-bit `SyncKey`, inkl. `db_id` & Pfad als Associated Data) verschlüsselt.
  - 256-bit symmetrische Verschlüsselung und 256-bit Hashes bieten auch gegen Grover-Angriffe 128-bit Post-Quantum-Sicherheit (NIST-konform). Es findet beim Cloud-Sync kein klassischer asymmetrischer Schlüsselaustausch statt.
  - Authentifizierungstag (Poly1305) schützt gleichzeitig vor halb geschriebenen Dateien (z. B. abgebrochener Upload auf WebDAV/Syncthing): ungültige Chunks werden sauber verworfen und nie auf SQLite angewandt.
- **Data-in-Transit (LAN-P2P & Cloud-HTTPS — Hybrid Post-Quantum Forward Secrecy):**
  - Cloud-HTTPS nutzt **TLS 1.3 mit Hybrid Post-Quantum Key Exchange (`X25519MLKEM768`, NIST FIPS 203 / RFC 10024)** über **`rustls` (`prefer-post-quantum`)**.
  - Für **LAN-P2P** setzt `skra-sync` (`SKLP v2`) auf ein 100 % pure-Rust (`#![forbid(unsafe_code)]`, keine C/CMake/NASM-Abhängigkeit für Android-NDK) authentifiziertes Hybrid-PQ-Protokoll (`x25519-dalek` + NIST FIPS 203 `fips203::ml_kem_768` + Pre-KEM `SyncKey`-Authenticator + direktionales `XChaCha20-Poly1305` mit streng monotonem Frame-Counter). Weder `db_id` noch `node_id` werden im Klartext übertragen; `ClientHello` trägt ausschließlich einen stündlich rotierenden blinden Tag + MAC (kein `db_id`-Oracle, kein Pre-Auth-KEM-DoS), und `node_id` wird erst im verschlüsselten Kanal ausgetauscht.
  - `mdns-sd` kündigt im WLAN ausschließlich einen blinden, stündlich rotierenden Hash an (keine DB-Namen im Klartext).
- **Crypto-Agility (Envelope-Versionierung von Tag 1):**
  - Jeder verschlüsselte Chunk und Blob beginnt mit einem festen, versionierten Header (`magic | format_version | crypto_suite_id | nonce | ciphertext+tag`), sodass künftige Algorithmen nahtlos rotiert werden können.

### 5. Transport-Adapter & UX-Modell
Alle asynchronen Speicher-Konnektoren implementieren ein minimales 4-Methoden-Trait (`SyncBackend`: `list`, `get`, `put_atomic`, `delete`):
- **LAN / WLAN P2P:** `mdns-sd` Auto-Discovery (stündlich rotierender blinder Tag) + pure-Rust `SKLP v2` (`X25519` + NIST FIPS 203 `fips203::ml_kem_768` + Pre-KEM `SyncKey`-Authenticator + direktionales `XChaCha20-Poly1305`) + direkter Delta-Austausch über isolierte LAN-Peer-Watermarks (`last_lan_op_seq`; erfordert gleichzeitig geöffnete Apps im selben WLAN).
- **BYO-Storage (asynchron):**
  1. **Lokaler Sync-Ordner** (100 % Syncthing-/rsync-sicher, da nur unveränderliche `.enc`-Chunks)
  2. **WebDAV / Nextcloud**
  3. **S3-kompatibel** (MinIO, Hetzner, R2, B2, AWS)
  4. **Consumer-Cloud-Adapter** (Google Drive, Dropbox, OneDrive — schrittweise nach Kern-Sync)
- **Kombinierbar pro Datenbank:** Ein Nutzer kann z. B. LAN-Sync und WebDAV parallel aktivieren.
- **UX & Android-Hygiene:** Klarer Status (`Local only`, `Syncing`, `Synced`, `Offline (N pending)`, `N conflicts`), transparentes Sync- & Konflikt-Protokoll; auf Android läuft LAN-Sync nur im Vordergrund, BYO-Background-Sync optional über `WorkManager` (kein dauerhafter Akku-Service).

---

## Konsequenzen

- **Positiv:** Zero-Knowledge-E2E-Verschlüsselung mit Post-Quantum-Schutz für Data-at-Rest und Data-in-Transit, keine eigene Server-Infrastruktur nötig, kein Datei-Korruptionsrisiko bei Cloud/Syncthing, deterministischer Sync mit vollständigem Konflikterhalt.
- **Trade-offs:** Die konkrete Crypto-Provider-Auswahl für `rustls` + `X25519MLKEM768` muss früh gegen alle Android-NDK-Targets (`arm64-v8a`, `x86_64`) verifiziert werden (z. B. `aws-lc-rs` vs. pure-Rust `ml-kem`-Integration). Umfassende Property-Tests (Kommutativität, Assoziativität, Idempotenz bei beliebiger Paket-Reihenfolge/Duplikaten/Verlusten) sind Pflicht in `skra-sync`.
