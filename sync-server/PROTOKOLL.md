# Sync-Protokoll (Version 1)

Für Programme, die mit dem Hyperbolic-Sync-Server abgleichen. Eine Anfrage erledigt alles:
eigene Änderungen hinschicken, fremde abholen. Der Server kennt nur Einträge mit Art, Schlüssel,
Zeit und JSON-Inhalt. Je Eintrag gewinnt die neueste Änderung.

## Anfrage

`POST /api/sync` mit `Authorization: Bearer <Zugangsschlüssel>` und JSON:

```json
{
  "device": "3f6c…",
  "name": "Pixel",
  "app": "FerroDL 0.6.0 (4e09d8a)",
  "since": 41,
  "changes": [
    { "kind": "video", "key": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
      "updated": 1797973956123, "data": { "url": "…", "watched": false, "pos": 312.5, "dur": 900, "at": 1797973956, "title": "…" } },
    { "kind": "sub", "key": "UC…", "updated": 1797973957000, "data": null }
  ]
}
```

| Feld | Bedeutung |
|---|---|
| `device` | zufällige Kennung, einmal erzeugt und danach immer gleich (höchstens 64 Zeichen) |
| `name`, `app` | nur zur Anzeige |
| `since` | `seq` der letzten Antwort; `0` = alles schicken |
| `updated` | wann die Änderung **passiert** ist, Unix-Zeit in **Millisekunden** (nicht, wann sie gesendet wird) |
| `data` | der ganze Eintrag; `null` = gelöscht |

## Antwort

```json
{ "seq": 57, "more": false, "changes": [ { "kind": "…", "key": "…", "updated": 0, "device": "…", "data": {} } ] }
```

- `seq` speichern und beim nächsten Mal als `since` schicken.
- `more: true`: gleich noch einmal anfragen (höchstens 5000 Einträge oder rund 4 MB je Antwort).
- `reset: true`: Die Datenbank des Servers wurde gelöscht oder durch eine Sicherung ersetzt. `since` auf 0 setzen, alles holen und danach **alle** eigenen Einträge schicken, die der Server nicht oder nur älter hat, mit ihrem bisherigen `updated`. Statistik (`download`, `sponsor`, `stream`, `totals`) nur, wenn sie von diesem Gerät stammt, sonst würde sie ihm zugerechnet. So kommt zurück, was seit der Sicherung dazukam. Der Server verlangt das, sobald `since` größer ist als alles, was er diesem `device` je gegeben hat (seit 0.5, vorher nur bei leerer Datenbank).
- Eigene Änderungen kommen nicht zurück, außer bei `since: 0`. Hat eine eigene Änderung verloren, steht der gültige Eintrag in `changes`.
- `web` (seit 0.2, optional): wo die Webseite liegt. Entweder ein ganzer Link oder `":8081"`, dann gilt derselbe Rechner.
- Grenzen: 8 MB je Anfrage, 64 KB je Eintrag. Große Bestände in Teilen schicken, Hyperbolic nimmt 2000 Einträge je Anfrage.
- `403` Ein eingeschränkter Schlüssel darf das nicht (seit 0.3). Er gilt nur für ein `device` und nur für `video`, `later`, `sub` und eigene `stream`-Einträge. Seit 0.5.3 kann er sich auch nicht mehr als ein Gerät ausgeben, das schon mit vollem Zugriff da war. Den Text in `error` dem Nutzer zeigen.
- Gehört ein `stream`-Eintrag inzwischen einem anderen Gerät, etwa weil dort die Statistik zurückgesetzt wurde, übernimmt der Server ihn von einem eingeschränkten Schlüssel nicht. Seit 0.5.5 gilt der Rest der Anfrage trotzdem (vorher `403` für alles), und der Eintrag steht mit `data: null` in `changes`: vergessen und beim Weiterschauen einen neuen anfangen.
- `401` Schlüssel falsch, `400`/`413`/`500` mit `{"error": "…"}`.

## Regeln für Clients

1. **Beitreten:** Beim ersten Mal ohne `changes` und mit `since: 0` alles holen und mit dem eigenen Stand zusammenführen. Erst danach die eigenen Einträge schicken, die der Server nicht hat, mit `updated: 1`. So überschreibt ein neues Gerät nichts.
2. **Einarbeiten:** Einen empfangenen Eintrag übernehmen, außer es gibt dazu eine noch nicht gesendete eigene Änderung mit größerem `updated`.
3. **Ändern:** `updated = max(jetzt, bisheriges updated + 1)`. So gewinnt die Änderung auch bei nachgehender Uhr.
4. **Offline:** Änderungen mit ihrer Zeit merken und später schicken. Schlägt eine Anfrage fehl, dieselben noch einmal schicken; doppelt schadet nicht.
5. **Kein Echo:** Übernommenes nicht als eigene Änderung zurückschicken.
6. Unbekannte Arten und Felder überspringen, nicht löschen.

## Testfälle

`testfaelle.json` beschreibt die Regeln oben als Abläufe, die Server und Clients bestehen müssen. Hyperbolic, Webplayer und Server prüfen
sie in ihren Tests, andere Clients können dieselbe Datei nehmen (Beispiel: `testfaelle.rs`).

- `client`: Schritte sind `anfrage` (muss der Client jetzt schicken), `antwort` (bekommt er), `nutzer` (was der Nutzer tut) und `stand`
  (was der Client danach zeigen muss). Kommt nach `anfrage` keine `antwort`, ist die Anfrage gescheitert.
- `server`: `anfrage` zur Serverzeit `zeit` und die erwartete `antwort`.
- Geprüft wird nur, was dasteht, zusätzliche Felder stören nicht. `changes` muss genau diese Einträge enthalten, in beliebiger
  Reihenfolge. `{"ab": n}` heißt mindestens `n`.
- `vorhanden`: Daten von vor dem Beitreten. Gilt nicht für Clients, die immer leer starten.

## Arten

Zeiten in Sekunden, sofern nicht anders angegeben. `timestamp`, `created` und `at` sind Unix-Zeit in Sekunden.

**Video-Schlüssel:** bei YouTube immer `https://www.youtube.com/watch?v=<ID>` (auch für `youtu.be`, Shorts und Live), sonst der Link.

### `video` – gesehen und Stelle

Schlüssel: Video-Schlüssel. Weder gesehen noch angefangen: `null`.

```json
{ "url": "…", "title": "…", "watched": false, "pos": 312.5, "dur": 900.0, "at": 1797973956 }
{ "url": "…", "title": "…", "watched": true }
```

**`pos` und `dur` gelten immer im Originalvideo.** Wer geschnittene Dateien oder Streams abspielt, bei
denen die Werbung fehlt, muss umrechnen. `schnitte` sind die entfernten Bereiche in Originalzeit,
sortiert und ohne Überlappung:

```text
ins Original:  für jeden Schnitt (s, e): wenn pos >= s, dann pos += e - s
zum Abspielen: pos -= Summe über alle Schnitte von max(0, min(pos, e) - s)
```

Stellen unter 10 Sekunden merkt sich Hyperbolic nicht.

### `sub` – Abo

Schlüssel: Kanal-ID (`UC…`), sonst der Link.

```json
{ "url": "https://www.youtube.com/@name/videos", "name": "Name", "channel_id": "UC…", "hide_words": "Podcast, Livestream" }
```

`url` zeigt bei YouTube-Kanälen auf `/videos`. `hide_words`: Videos mit diesen Wörtern im Titel ausblenden, leer = keine.

### `later` – Später ansehen

Schlüssel: Video-Schlüssel.

```json
{ "url": "…", "title": "…", "channel": "…", "duration": 754.0 }
```

### Statistik

Jedes Gerät schickt nur, was auf ihm passiert ist, und ändert fremde Einträge nicht. Angezeigt wird die
Summe über alle Einträge. Setzt jemand die Statistik zurück, werden alle Einträge gelöscht.

`download`, Schlüssel `<timestamp>/<id>`: ein fertiger Download

```json
{ "timestamp": 1797973956, "id": "dQw4w9WgXcQ", "title": "…", "site": "Youtube", "duration": 840.0, "bytes": 123456789 }
```

`sponsor`, Schlüssel `<timestamp>/<id>`: SponsorBlock-Segmente eines Downloads (`duration` = Originallänge)

```json
{ "timestamp": 1797973956, "id": "…", "title": "…", "url": "…", "duration": 900.0,
  "segments": [ { "category": "sponsor", "start": 60.0, "end": 120.0, "action": "Remove" } ] }
```

`action`: `Remove` = geschnitten oder übersprungen, `Mark` = als Kapitel markiert.

`stream`, Schlüssel `<created>/<id>`: ein gestreamtes Video, bei jedem Weiterschauen aktualisiert.
`created` = zum ersten Mal gestreamt, `timestamp` = zuletzt, `watched` = geschaute Sekunden.
Als `Remove` zählt nur, was beim Schauen wirklich übersprungen wurde.

```json
{ "created": 1797973000, "timestamp": 1797973956, "id": "…", "title": "…", "url": "…", "duration": 900.0,
  "segments": [], "sponsorblock": true, "watched": 512.0, "bytes": 80000000 }
```

`totals`, Schlüssel = `device`: Summen für alte Daten ohne einzelne Videos. Was darin steckt, darf nicht
zusätzlich als `download` oder `sponsor` kommen.

```json
{ "videos": 42, "bytes": 9000000000, "saved": 1234.5, "by_category": { "sponsor": 1000.0 } }
```

## Kopplungs-Link

`<Adresse>/#key=<Zugangsschlüssel, URL-kodiert>`, zum Beispiel `http://192.168.1.10:8080/#key=abc%2B1`.
Clients trennen am `#key=`; ein Pfad davor (Reverse-Proxy) gehört zur Adresse. Hyperbolic und die Webseite des Servers zeigen den Link
als QR-Code. Im Browser geöffnet zeigt der Sync-Port eine Hilfsseite, von der sich der Link kopieren lässt
(nicht im stillen Betrieb).

## Austausch als Datei

`GET /api/export` (Web-Port, nur angemeldet) und „Als Datei exportieren“ in Hyperbolic liefern dasselbe Format, mit Einträgen wie in `changes`:

```json
{ "app": "hyperbolic-sync", "format": 1, "records": [ ] }
```

Beim Import kommt nur dazu, was fehlt; gelöscht wird nichts. Bei `video` schlägt „gesehen“ „angefangen“,
sonst gilt das größere `at`.

## Sonstiges

**Stiller Betrieb:** Mit `SILENT=true` bricht der Server bei falschem Schlüssel die Verbindung ohne Antwort ab, hinter
einem Reverse-Proxy wird daraus meist `502`. Clients sollten dann auch auf den Schlüssel hinweisen. `ping` und die Hilfsseite
gibt es auf dem Sync-Port dann nicht; zum Prüfen der Verbindung dient `POST /api/sync`.

`GET /api/ping` antwortet ohne Schlüssel mit `{"app":"hyperbolic-sync","version":"…"}`.
