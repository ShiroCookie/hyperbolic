# Hyperbolic Player (Prototyp)

YouTube im Browser ansehen, auf Rechnern ohne Hyperbolic. Der Browser spricht nur mit diesem Container:
yt-dlp löst das Video auf, die Streams werden unverändert durchgereicht (H.264 und AV1), abgespielt wird
mit [Shaka Player](https://github.com/shaka-project/shaka-player). SponsorBlock überspringt, und die Stelle geht über den
[Sync-Server](../sync-server) an Hyperbolic und FerroDL.

## Einrichten

1. [`compose.yaml`](compose.yaml) in einen eigenen Ordner legen, `PLAYER_PASSWORD`, `SYNC_URL` und `SYNC_KEY` eintragen.
2. `docker compose up -d`, dann `http://<Server>:8082` öffnen.

`SYNC_URL` muss aus dem Container erreichbar sein, `localhost` geht also nicht.

Über unsichere Netze nur verschlüsselt benutzen, mit Reverse-Proxy und HTTPS oder per SSH-Tunnel, danach `http://localhost:8082` öffnen:

```bash
ssh -N -L 8082:localhost:8082 benutzer@server
```

## Gut zu wissen

- Tasten: Leertaste/K Pause, Pfeile 5 s, J/L 10 s, N nächstes, T Kinomodus, F Vollbild, M stumm.
- SponsorBlock: im Player ganz oder je Kategorie schaltbar, jeder Browser merkt es sich. `SPONSORBLOCK` ist nur die Voreinstellung. Auf der Leiste unter dem Video ist Grün, was übersprungen wird, und Gelb, was nur markiert ist.
- Öffnen geht schneller, wenn du kurz auf ein Video zeigst: Der Player fragt es dann schon ab. Vor dem automatischen Weiter geschieht das von selbst.
- Die Anmeldung endet nach 12 Stunden ohne Bedienung, spätestens nach einer Woche. „Überall abmelden“ beendet alle.
  Mit *angemeldet bleiben* gilt sie auf diesem Gerät 90 Tage, auch über Neustarts, solange `/data` ein Volume ist. Ein neues Passwort beendet auch diese.
- „Vorausladen“ bestimmt, wie viel der Browser im RAM vorhält. Firefox hört bei etwa 100 MB auf; mehr erlaubt `media.mediasource.eviction_threshold.video` in `about:config` (in Byte).
- Alles läuft durch den Server: 1080p braucht grob 2 bis 5 Mbit/s, 4K auch 10 bis 20.
- Geht ein Video plötzlich nicht mehr, hat meist YouTube etwas geändert. Das Image wird jede Woche mit dem neuesten
  yt-dlp gebaut: `docker compose pull && docker compose up -d`.
- Geht es seit einer Aktualisierung nicht mehr, in der `compose.yaml` einen früheren Stand eintragen: Jedes Image gibt es auch mit Version und Datum,
  zum Beispiel `ghcr.io/shirocookie/hyperbolic-player:0.5.2-2026-12-24`. Alle stehen auf GitHub unter
  [Packages](https://github.com/ShiroCookie/hyperbolic/pkgs/container/hyperbolic-player). Danach `docker compose up -d`, und später wieder `latest`.
- Abos kommen aus dem Sync-Server, je Kanal die 15 neuesten Videos ohne Shorts. Fallen YouTubes Feeds aus, fragt der Player yt-dlp. Das dauert länger, und das Datum stimmt nur ungefähr. „Ausblenden“-Wörter je Abo gelten, die allgemeinen aus Hyperbolic nicht.
- „+ Abo“ sucht Kanäle nach Namen, Links und `@name` gehen dort auch.
- Abos hinzufügen und beenden gilt für alle abgeglichenen Geräte.
- Untertitel: alle vom Kanal, automatische im Original, auf Deutsch und Englisch.
- Geschaute Zeit, Datenmenge und Übersprungenes zählen als Stream in der Statistik des Sync-Servers mit, Livestreams nicht.
- Geht nicht: Videos mit Anmeldung (Altersbeschränkung, Mitglieder).
- `PLAYER_PASSWORD` und `SYNC_KEY` gehen auch als Datei: `PLAYER_PASSWORD_FILE`, `SYNC_KEY_FILE`. Die Datei könnte ein manipuliertes yt-dlp aber lesen, die Variablen nicht.
- Kein `healthcheck` und kein `init: true` in der `compose.yaml` ergänzen: Solche Prozesse bekommen Passwort und Schlüssel mit, und yt-dlp könnte sie dort lesen.
- Hinter einem Reverse-Proxy zählen falsche Passwörter sonst für alle gemeinsam. Mit `TRUSTED_PROXY` (IP-Adresse des Proxys, wie der Container sie sieht, mehrere mit Komma)
  gilt die Sperre je Besucher. Der Proxy muss `X-Forwarded-For` setzen, und der Port darf dann nur über ihn erreichbar sein.
- Browser schicken Cookies an alle Dienste unter demselben Namen, egal auf welchem Port. Laufen dort noch andere Webseiten, dem Player einen eigenen Namen geben.
- `SYNC_KEY`: am besten ein eigener, *eingeschränkter* Schlüssel (Webseite des Sync-Servers ab 0.3, *App koppeln*). Er lässt sich einzeln sperren
  und kann die Statistik anderer Geräte weder sehen noch ändern. yt-dlp hat auf Schlüssel und Passwort keinen Zugriff, wenn sie als Variablen gesetzt sind.
- Nur über SSH-Tunnel? Dann in der `compose.yaml` den Port auf `127.0.0.1:8082:8082` binden und dem Rechner einen SSH-Schlüssel geben, der nur
  den Tunnel darf (`~/.ssh/authorized_keys`): `restrict,port-forwarding,permitopen="localhost:8082" ssh-ed25519 …`
