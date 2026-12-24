# Hyperbolic

yt-dlp-Oberfläche für Linux mit Abos, Streaming und SponsorBlock, dazu ein Sync-Server und ein Webplayer.
Benutzt von einer Person: CachyOS mit KDE/Wayland und mpv, Firefox, Android mit FerroDL, Homelab mit Docker.
Oberfläche, Doku, Kommentare und Commits sind auf Deutsch, kurz und ohne Fachjargon.

## Aufbau

| Ordner | Was | Wo es läuft |
|---|---|---|
| `src/` | Desktop-App (Rust, GPUI), als AppImage | Rechner |
| `browser-extension/` | Firefox-Add-on, schickt nur den Link an `127.0.0.1` | Firefox |
| `sync-server/` | Rust, SQLite. Port 8080 Abgleich, 8081 Webseite | Docker, 8080 darf ins Internet |
| `player/` | Webplayer (Rust, Shaka) mit yt-dlp und Deno im Image | Docker, nur per SSH-Tunnel |

Die Android-App FerroDL liegt in einem eigenen Repo und wird dort von einer anderen Session gepflegt. Hier nie mitändern.
Betrifft eine Änderung am Abgleich auch sie, dort Bescheid geben.

**Desktop-App:** `main.rs` hält den Zustand (`HyperApp`), Start, Fenster und Takt. Die Seiten und ihre Aktionen sind je ein `impl HyperApp` in
`home.rs`, `jobs.rs` (Downloads), `playback.rs`, `subs_page.rs`, `stats_page.rs`, `sync_page.rs` und `settings.rs`. Ohne Oberfläche und mit Tests:
`subs.rs`, `stats.rs`, `sync.rs`, `queue.rs`, `config.rs`, `ytdlp.rs`, `player.rs` (mpv), `store.rs` (Dateien).

**Abgleich:** Maßgeblich ist `sync-server/PROTOKOLL.md`. Die Regeln stehen als gemeinsame Testfälle in `sync-server/testfaelle.json`, neue Regeln dort zuerst eintragen. Clients sind `src/sync.rs`, `player/src/sync.rs` und FerroDL.

## Testen

```bash
cargo test
cargo test --manifest-path sync-server/Cargo.toml
cargo test --manifest-path player/Cargo.toml
```

- `tests.yml` führt das alles bei jedem Push aus.
- Browser-Tests teilen sich einen Sync-Server: Ändert ein Test den Stand eines Videos, bekommt er ein eigenes.
- **Im Browser** (Python mit `playwright`, dazu ffmpeg), nach `cargo build` in `sync-server/` und `player/`:
  `python browsertests/test_web.py`, mit `BROWSER=firefox` in Firefox. YouTube ist in `browsertests/youtube.py` nachgestellt, die Video-ID bestimmt den Fehlerfall: 403, Wartezeit, Bot-Sperre, abgelaufene Adressen. Neue YouTube-Probleme dort zuerst nachstellen, dann beheben.
- Der Test mit echtem mpv braucht zwei kurze Videos: `HYP_VIDEO1=a.mp4 HYP_VIDEO2=b.mp4 xvfb-run -a cargo test mpv_queue -- --ignored`
- `target/` wird schnell sehr groß. Bei wenig Platz `CARGO_INCREMENTAL=0` setzen.
- In Rechenzentren sperrt YouTube Abrufe oft als Bot. Echte Wiedergabe testet deshalb nur der Nutzer, das im Ergebnis so sagen.

## Veröffentlichen

- **Desktop:** `version` in `Cargo.toml` erhöhen und nach `main` pushen. `release.yml` testet, baut das AppImage und legt das Release an. Installierte Versionen aktualisieren sich darüber selbst.
- **Sync-Server und Player:** Jede Änderung im jeweiligen Ordner baut und veröffentlicht das Image, also auch dort `version` erhöhen. Den Player baut montags außerdem ein Zeitplan neu, damit yt-dlp aktuell bleibt.
- **Keine Änderung an `.github/workflows/` pushen, solange ein Release gebaut wird.** GitHub verweigert sonst das Anlegen des Releases (403).
- Danach prüfen, ob die Workflows durchgelaufen und Release bzw. Image da sind.
- Direkt auf `main`, ohne Pull Request, außer der Nutzer will einen.

## Vorgaben

- **Abos laden nie automatisch herunter**, nur auf Klick.
- Das Add-on stellt nichts zur Wahl, es gelten die Einstellungen in Hyperbolic.
- Herunterladen in bester Qualität, SponsorBlock schneidet ohne neu zu kodieren.
- Server in Rust und schlank, kein Node.js im Image.
- Protokolle von Hyperbolic bleiben im Speicher und landen nicht auf der Platte. Selten schreiben schont die SSD.
- Das Protokoll und alle gespeicherten Daten bleiben kompatibel: neue Felder immer mit Vorgabe, unbekannte überspringen.
- Unlesbare Dateien nie überschreiben, sondern beiseitelegen (`src/store.rs`). Fehlende Daten sind keine Löschungen.
- Der Sync-Port steht im Internet: Ohne gültigen Schlüssel wird kein Inhalt gelesen, alles ist in Zahl, Größe und Dauer begrenzt.
- **Das Repo ist öffentlich.** Keine Namen, E-Mail-Adressen, Rechnernamen oder echten Schlüssel, auch nicht in Commits.
- Keine Abhängigkeit ohne guten Grund.
