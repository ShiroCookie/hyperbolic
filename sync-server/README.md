# Hyperbolic Sync

Kleiner Server fürs Homelab: gleicht Abos, gesehene Videos, Stellen, „Später ansehen“ und die Statistik
zwischen deinen Geräten ab. Ein einzelnes Programm in Rust (Image unter 5 MB, wenige MB Arbeitsspeicher),
die Daten liegen in einer SQLite-Datei. Dazu gibt es eine Webseite mit Statistik und Gerätestatus.

## Starten

`compose.yaml` aus diesem Ordner in ein eigenes Verzeichnis legen, dann:

```bash
docker compose up -d
```

Der Server hat zwei Ports mit getrennten Zugängen:

| Port | Wofür | Zugang |
|---|---|---|
| `8080` | Abgleich der Geräte | Zugangsschlüssel |
| `8081` | Webseite: Statistik, Koppeln, Datenexport | Passwort |

Der Schlüssel öffnet die Webseite nicht, und auf dem Sync-Port gibt es keine Verwaltung.

1. Das **Passwort** erzeugt der Server beim ersten Start und zeigt es einmal an:

   ```bash
   docker compose logs hyperbolic-sync
   ```

2. Die **Webseite** öffnen (z. B. `http://192.168.1.10:8081`) und anmelden. Unter *App koppeln* steht ein Link mit Adresse und Zugangsschlüssel, auch als QR-Code.
3. In **Hyperbolic** den Link unter *Einstellungen → Sync* als Server einfügen und *Verbinden*.
4. **Weitere Geräte:** *Einstellungen → Sync → Gerät koppeln* zeigt denselben Link als QR-Code.

Passwort vergessen? Dieser Befehl erzeugt ein neues, es gilt sofort:

```bash
docker compose exec hyperbolic-sync /hyperbolic-sync --new-password
```

**Eigener Schlüssel je Gerät:** Unter *App koppeln* lassen sich weitere Schlüssel erzeugen. Alle öffnen denselben Datenbestand, jeder ist
einzeln sperrbar. *Eingeschränkte* Schlüssel sind für den [Webplayer](../player) gedacht: Sie gelten nur für ein Gerät, sehen keine Downloads
und können die Statistik anderer Geräte nicht ändern. Gerät verloren? Dann nur dessen Schlüssel sperren.
Soll ein Gerät, das bisher vollen Zugriff hatte, einen eingeschränkten Schlüssel bekommen, es vorher unter *Geräte* entfernen.

Unter *Geräte* stehen Version, Build und Statistik jedes Geräts. *Entfernen* nimmt eines aus der Liste, seine Zahlen bleiben unter
„Gelöschte Geräte“ erhalten.

Hat das Gerät den Hauptschlüssel benutzt, dort einen neuen erzeugen und alle Geräte mit dem Hauptschlüssel neu koppeln.

Aktualisieren:

```bash
docker compose pull && docker compose up -d
```

## Gut zu wissen

- **Ohne HTTPS nur im Heimnetz oder per VPN betreiben**, siehe unten. Die Webseite (`8081`) gehört nie ins Internet.
- Er muss nicht ständig laufen. Geräte merken sich Änderungen samt Uhrzeit und reichen sie nach. Übertragen wird nur, was sich geändert hat.
- Zusammengeführt wird je Eintrag: Bei demselben Video gilt die neueste Änderung, alles andere bleibt erhalten. Beim ersten Verbinden kommt der Stand von Gerät und Server zusammen; bei Unterschieden gilt der Server.
- Bei einem Ordner statt eines Volumes (`./data:/data`) muss er dem Benutzer 1000 gehören, oder in der `compose.yaml` steht ein passendes `user:`.
- Sicherung und Wiederherstellung: siehe unten.

## Sichern und wiederherstellen

Sichern geht im laufenden Betrieb:

```bash
docker compose exec -T hyperbolic-sync /hyperbolic-sync --backup > sync-sicherung.db
```

Die Datei enthält auch den Zugangsschlüssel und das erzeugte Passwort, also gut aufheben. **Nicht einfach `sync.db` aus dem Volume
kopieren:** Neues steht erst in der Datei `sync.db-wal` daneben. Wer das Volume sichert, hält den Server vorher an oder nimmt den
ganzen Ordner auf einmal (Snapshot).

Wiederherstellen:

```bash
docker compose stop hyperbolic-sync
docker compose run --rm -T hyperbolic-sync --restore < sync-sicherung.db
docker compose up -d
```

Der bisherige Stand bleibt im Volume als `vor-wiederherstellung-<Zeit>.db`. Die Geräte müssen nicht neu gekoppelt werden: Sie merken beim nächsten
Abgleich, dass die Datenbank ersetzt wurde, und bringen mit, was seit der Sicherung dazukam.

Schlüssel und Passwort gelten danach wie in der Sicherung, „Angemeldet bleiben“ endet. Seitdem gelöschte Geräteschlüssel bleiben gelöscht,
solange die bisherige Datenbank noch lesbar und nicht neu angelegt ist. Der Befehl zeigt, welche jetzt gelten:
bitte kurz prüfen.

*Daten herunterladen* auf der Webseite ist etwas anderes: eine lesbare Datei mit allen Einträgen, die sich in Hyperbolic unter
*Einstellungen → Sync* einlesen lässt.

## Von außen erreichbar (optional)

Am sichersten bleibt ein VPN wie WireGuard. Soll der Abgleich ohne VPN von unterwegs gehen, kommt ein
Reverse-Proxy mit HTTPS vor Port `8080`, und nur vor diesen. In der `compose.yaml` dazu:

```yaml
    environment:
      SYNC_URL: "https://sync.example.de"
      SILENT: "true"
```

Beispiel für Caddy. Alles außer dem Abgleich verwirft schon der Proxy, ohne zu antworten:

```caddyfile
sync.example.de {
    @sync {
        method POST
        path /api/sync
    }
    handle @sync {
        reverse_proxy 192.168.1.10:8080
    }
    handle {
        abort
    }
    # Falscher Schlüssel: kein 502, sondern ebenfalls keine Antwort
    handle_errors {
        abort
    }
}
```

**Stiller Betrieb (`SILENT`):** Der Sync-Port antwortet nur auf den richtigen Schlüssel. Bei allem anderen
legt er auf, ohne ein Byte zu senden. Ganz unsichtbar wie WireGuard wird er damit nicht: Dass der Port offen
ist, und beim Proxy das HTTPS-Zertifikat mit dem Namen, sieht man weiterhin. Ohne `handle_errors` macht der Proxy aus dem
Auflegen ein `502`. Passive Health-Checks (`fail_duration`) im Proxy nicht einschalten: Sonst gilt der Server
nach falschen Schlüsseln als ausgefallen. Die Hilfsseite
hinter dem QR-Code entfällt; den Link zeigt aber auch die Kamera-App an.

Was sonst noch schützt: Verbindungen sind in Zahl, Dauer und Größe begrenzt, ohne gültigen Schlüssel wird
kein Inhalt gelesen. Aus dem Internet darf eine Adresse höchstens 16 Verbindungen gleichzeitig offen haben. Nach 10 falschen Passwörtern ist die Anmeldung
für diese Adresse 15 Minuten gesperrt. Der Container läuft als normaler Benutzer ohne
Sonderrechte, enthält nur das eine Programm (keine Shell) und kann nur in seinen Datenordner schreiben.

Wer den Zugangsschlüssel hat, kann alle Einträge lesen, ändern und löschen. Deshalb ab und zu eine Sicherung ziehen.

Docker öffnet veröffentlichte Ports an `ufw` vorbei. Auf einem Rechner, der direkt im Internet steht, den
Web-Port deshalb an eine interne Adresse binden: `"192.168.1.10:8081:8081"`.

## Einstellungen

| Variable | Standard | |
|---|---|---|
| `SYNC_KEY` | wird erzeugt (256 Bit) | Zugangsschlüssel, mindestens 12 Zeichen ohne Umlaute und Leerzeichen, mit `SILENT` oder `SYNC_URL` mindestens 20 |
| `ADMIN_PASSWORD` | wird erzeugt | Passwort der Webseite, mindestens 10 Zeichen |
| `SILENT` | `false` | nur auf den richtigen Schlüssel antworten |
| `SYNC_URL` | Rechner der Webseite, `PORT` | Adresse im Kopplungs-Link |
| `WEB_URL` | Rechner des Servers, `WEB_PORT` | Adresse für „Statistik im Browser“ in Hyperbolic |
| `PORT` | `8080` | Abgleich |
| `WEB_PORT` | `8081` | Webseite |
| `DATA_DIR` | `/data` | Ordner für `sync.db` |

`SYNC_KEY_FILE` und `ADMIN_PASSWORD_FILE` lesen den Wert aus einer Datei (Docker Secrets).

**Umstieg von 0.1:** Die Webseite liegt jetzt auf `8081` und braucht das Passwort statt des Schlüssels. Die
`compose.yaml` neu holen und eigene Werte übernehmen. Daten, Schlüssel und verbundene Geräte bleiben, wie sie sind.

Schnittstelle für andere Programme: [PROTOKOLL.md](PROTOKOLL.md)

Ohne Docker: `cargo build --release`, das Programm liegt in `target/release/hyperbolic-sync`.
