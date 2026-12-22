# Hyperbolic Sync

Kleiner Server fürs Homelab: gleicht Abos, gesehene Videos, Stellen, „Später ansehen“ und die Statistik
zwischen deinen Geräten ab. Ein einzelnes Programm in Rust (Image unter 5 MB, wenige MB Arbeitsspeicher),
die Daten liegen in einer SQLite-Datei. Dazu gibt es eine Webseite mit Statistik und Gerätestatus.

## Starten

`compose.yaml` aus diesem Ordner in ein eigenes Verzeichnis legen, dann:

```bash
docker compose up -d
```

Den Zugangsschlüssel erzeugt der Server beim ersten Start:

```bash
docker compose logs hyperbolic-sync
```

Du kannst auch selbst einen vorgeben (`SYNC_KEY`, mindestens 12 Zeichen, ohne Umlaute und Leerzeichen).

- **Hyperbolic:** *Einstellungen → Sync* → Adresse (z. B. `http://192.168.1.10:8080`) und Schlüssel eintragen → *Verbinden*.
- **Weitere Geräte:** *Einstellungen → Sync → Gerät koppeln* zeigt einen QR-Code und einen Link mit Adresse und Schlüssel. Die Webseite hat denselben Link unter *App koppeln*.
- **Webseite:** dieselbe Adresse im Browser öffnen und mit dem Schlüssel anmelden.

Aktualisieren:

```bash
docker compose pull && docker compose up -d
```

## Gut zu wissen

- **Nur im Heimnetz oder per VPN betreiben.** Der Server spricht HTTP ohne Verschlüsselung. Soll er von außen erreichbar sein, gehört ein Reverse-Proxy mit HTTPS davor.
- Er muss nicht ständig laufen. Geräte merken sich Änderungen samt Uhrzeit und reichen sie nach. Übertragen wird nur, was sich geändert hat.
- Zusammengeführt wird je Eintrag: Bei demselben Video gilt die neueste Änderung, alles andere bleibt erhalten. Beim ersten Verbinden kommt der Stand von Gerät und Server zusammen; bei Unterschieden gilt der Server.
- Bei einem Ordner statt eines Volumes (`./data:/data`) muss er dem Benutzer 1000 gehören, oder in der `compose.yaml` steht ein passendes `user:`.
- Sicherung: auf der Webseite *Daten herunterladen*, oder das Volume sichern.

| Variable | Standard | |
|---|---|---|
| `SYNC_KEY` | wird erzeugt | Zugangsschlüssel |
| `PORT` | `8080` | |
| `DATA_DIR` | `/data` | Ordner für `sync.db` |

Schnittstelle für andere Programme: [PROTOKOLL.md](PROTOKOLL.md)

Ohne Docker: `cargo build --release`, das Programm liegt in `target/release/hyperbolic-sync`.
