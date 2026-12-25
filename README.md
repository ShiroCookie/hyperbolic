# Hyperbolic

Schlanker Video-Downloader für Linux im Stil von Parabolic. Er ist in Rust geschrieben,
die Oberfläche nutzt **GPUI** (das UI-Framework von Zed) über [gpui-kit](https://gpui-kit.com).
Die eigentliche Arbeit machen **yt-dlp** und **ffmpeg**.

## Funktionen

- **Oberfläche:** Seitenleiste mit Start, Downloads, Abos, Statistik und Einstellungen. Zähler zeigen aktive Downloads und neue Abo-Videos. Unten stehen freier Platz im Zielordner (RAM-Disk wird erkannt), yt-dlp-Status und Browser-Add-on. Downloads sind nach **Aktiv** und **Fertig** (einklappbar) getrennt, mit Vorschaubild und Badges für Qualität, Container und SponsorBlock-Ersparnis. Knöpfe erscheinen erst beim Überfahren. **Strg+V** irgendwo im Fenster lädt den Link aus der Zwischenablage. Hinweise erscheinen als kurze Einblendung unten rechts. Die **Akzentfarbe** ist wählbar: neun Vorgaben oder ein eigener Hex-Wert. Das **Design** gibt es in Hell, Grau, Dunkel oder passend zum System. Unter *Einstellungen → Aussehen* gibt es außerdem eine **schmale Seitenleiste** nur mit Symbolen und die Wahl, womit Hyperbolic aufgeht.
- **Startseite:** *Weiterschauen* zeigt angefangene Videos mit Fortschrittsbalken, *Neu aus deinen Abos* die neuesten ungesehenen Videos, daneben laufende Downloads mit Gesamttempo und fertige, noch nicht gesehene Dateien.
- **Später ansehen:** Das Lesezeichen an jedem Abo-Video und neben dem Link-Feld merkt Videos vor. Die Liste steht auf der Startseite, „Alle abspielen“ schickt sie nacheinander an mpv (Geladenes von der Platte, den Rest als Stream). Gesehenes verschwindet von selbst.
- **Tray:** Schließen legt Hyperbolic in den Systemabschnitt der Kontrollleiste, Downloads und Abos laufen weiter. Klick auf das Symbol (oder ein zweiter Programmstart) öffnet das Fenster, Rechtsklick → **Beenden** beendet. Abschaltbar unter *Einstellungen → Allgemein → Beim Schließen*. Ohne Tray beendet Schließen das Programm wie bisher. Wird das AppImage durch ein Update ersetzt, erscheint in der Seitenleiste **„Neue Version bereit“** mit einem Knopf zum Neustarten; laufende Downloads macht die neue Version weiter.
- Link einfügen und Enter drücken (oder 📋 = aus der Zwischenablage laden). Mehrere Links durch Leerzeichen getrennt gehen auch.
- **Immer beste Qualität** (`bv*+ba/b`). In den Einstellungen lässt sich der Standard auf 4K, 1440p, 1080p, 720p, 480p oder Nur-Audio ändern. Für einzelne Downloads kann man auf der Download-Seite neben dem Link-Feld eine andere Qualität wählen.
- **Ein Zielordner** für alles, einstellbar unter Einstellungen → Allgemein.
- **Kein Neu-Rendern**: Video und Audio werden nur zusammengeführt bzw. umgepackt (Standard MKV, wahlweise MP4).
- **SponsorBlock**: Für jede Kategorie (Sponsor, Eigenwerbung, Abo-Aufrufe, Intro, Outro, Vorschau, Hook, Füller, Nicht-Musik) wählst du einzeln:
  - *Ignorieren*: Es passiert nichts.
  - *Markieren*: Der Abschnitt wird zu einem Kapitel, es geht nichts verloren.
  - *Schneiden*: ffmpeg entfernt den Abschnitt per Stream-Copy. Das ist schnell, verlustfrei und ohne Neu-Rendern. Der Schnitt landet am nächsten Keyframe.
  - Standard: Sponsor, Eigenwerbung und Abo-Aufrufe werden geschnitten, Intro, Outro und Vorschau markiert, der Rest ignoriert.
  - Optional *exakte Schnitte*. Dafür wird das Video neu kodiert, das ist langsam.
- **Statistik** (Tab *Statistik*), dauerhaft lokal in `~/.local/share/hyperbolic/stats.json` gespeichert, bis du sie zurücksetzt:
  - *Downloads insgesamt*: Anzahl, Gesamtlänge, Datenmenge (Größe der fertigen Dateien), Durchschnitt pro Datei, letzte 30 Tage und, bei mehreren Seiten, eine Aufteilung nach Seite. Jeder Download zählt, auch wiederholte.
  - *SponsorBlock*: gesparte Zeit (geschnitten und markiert), Werbeanteil an der Laufzeit, Aufteilung nach Kategorien, letzte Videos. Ein erneut geladenes Video wird hier nicht doppelt gezählt.
  - *Gestreamt*: Videos, geschaute Zeit und ungefähre Datenmenge. Beim Streamen wirklich übersprungene Segmente zählen zur gesparten Zeit.
  - *Schreiben:* Downloads werden sofort gezählt. Beim Schauen werden Stelle und Statistik alle 5 Minuten gespeichert (Einstellungen → Allgemein → „Fortschritt speichern“: 1, 5, 15 Minuten oder nur beim Schließen), bei Pause und beim nächsten Video, außerdem immer, wenn mpv oder Hyperbolic beendet wird.
- Metadaten, Thumbnail, Kapitel und Untertitel einbetten, Cookies aus dem Browser übernehmen, parallele Downloads, Playlists.
- **Tempo:** *Parallele Downloads* lädt mehrere Videos gleichzeitig. *Gleichzeitige Fragmente* (yt-dlp `-N`, Standard 4) holt bei Streams aus vielen kleinen Teilen (HLS/DASH, z. B. Livestreams, Twitch, Vimeo) mehrere Teile parallel. Im Test mit 2 MB/s pro Verbindung waren das 1,8 MB/s bei 1 Fragment, 6,7 MB/s bei 4 und 11,8 MB/s bei 8. Normale YouTube-Videos laden ohnehin am Stück, dort ändert die Einstellung nichts.
- **Mehrere Verbindungen pro Datei (optional, aria2c):** Lädt einzelne Dateien in bis zu 16 Teilen gleichzeitig. Im Test mit 2 MB/s pro Verbindung: 1,9 MB/s normal, 11 bis 12 MB/s mit 8 Verbindungen. Der Fortschritt bleibt live sichtbar. **Bei YouTube wird aria2c automatisch nicht genutzt**, denn dort ist yt-dlp allein schneller (gemessen: 43 MB/s gegenüber höchstens ~27 MB/s mit aria2c). Benötigt `sudo pacman -S aria2`.
- Abbrechen, Wiederholen, Datei öffnen, Ordner zeigen.
- **Übersteht Neustarts:** Die Download-Liste bleibt erhalten (`~/.local/share/hyperbolic/queue.json`). Beendest du Hyperbolic mit laufenden Downloads, werden sie angehalten und beim nächsten Start fortgesetzt; yt-dlp lädt angefangene Dateien weiter. Fertige Einträge, deren Datei nicht mehr existiert (z. B. RAM-Disk nach einem Neustart), verschwinden automatisch. Schickst du ein Video, das noch da ist, erscheint „Schon heruntergeladen“ mit **Abspielen**, statt es neu zu laden.
- **Abos (Tab *Abos*):** YouTube-Kanäle (z. B. `https://www.youtube.com/@kanalname`), Playlists oder RSS-Feeds abonnieren. Alle neuen Videos erscheinen als große Kacheln (Abspielen, Laden und „gesehen“ direkt auf dem Bild) oder als Liste, die neuesten oben, mit Kanal-Filter, „Neu“-Markierung seit dem letzten Besuch und „Gesehene ausblenden“ (gesehen = in mpv zu mindestens 90 % gelaufen oder per Auge markiert, unabhängig vom Laden; beim Standard-Player zählt schon das Öffnen). „Alle als gesehen“ markiert den gewählten Kanal oder alles auf einmal, mit „Rückgängig“, mit Vorschaubild, Titel, Kanal, Datum und Dauer. Videos nur für Kanalmitglieder sind ausgeblendet, bis sie für alle frei sind (abschaltbar unter Einstellungen → Allgemein). Hyperbolic aktualisiert die Liste beim Start, alle 30 Minuten und per Knopf. **Geladen wird nur auf Klick** („Laden“, mit den normalen Einstellungen inkl. SponsorBlock). Schon geladene Videos sind markiert („Geladen ✓“), auch nach Neustart oder Neu-Abonnieren. Ist die Datei noch da, gibt es Abspielen, sonst „Erneut laden“. YouTube-Kanal-Links bekommen automatisch `/videos`, damit keine Shorts oder Livestreams dazwischenrutschen. Gespeichert in `~/.local/share/hyperbolic/subs.json`, Vorschaubilder in `~/.cache/hyperbolic/thumbs`.
- **Kanäle suchen:** Unter „Kanal abonnieren“ einen Namen eingeben, die Treffer zeigen `@name` und Abonnentenzahl. Abonniert wird mit einem Klick, Links und `@name` gehen dort weiterhin direkt.
- **Abos durchsuchen und ausmisten:** Suche nach Titel und Kanal. Videos mit bestimmten Stichwörtern im Titel lassen sich ausblenden, für alle Abos unter *Einstellungen → Allgemein* oder für einen einzelnen Kanal, wenn er in den Abos ausgewählt ist.
- **Abos importieren und exportieren:** Unter „Kanal abonnieren“ als CSV-Datei. Der Import liest auch die Abo-Liste aus **Google Takeout** (takeout.google.com → nur „YouTube und YouTube Music“ → nur „Abos“, ZIP entpacken, CSV wählen). Vorhandene Abos bleiben, doppelte werden erkannt.
- **Backup:** *Einstellungen → Backup* sichert Einstellungen, Abos, gesehene Videos, Stellen, Merkliste und Statistik in einer Datei und stellt sie wieder her. Vorher wird der jetzige Stand in `~/.local/share/hyperbolic/vor-wiederherstellung.json` gesichert. Videos und Cookies sind nicht enthalten.
- **Sync (optional):** *Einstellungen → Sync* gleicht Abos, gesehene Videos, Stellen, Merkliste und Statistik mit anderen Geräten ab, über einen [kleinen eigenen Server](sync-server/README.md) (Docker, mit Statistik im Browser). Jeder Teil ist einzeln abschaltbar. Übertragen werden nur Änderungen: beim Start, beim Öffnen des Fensters, nach Änderungen und alle 5 Minuten. Ist der Server nicht erreichbar, wird alles gemerkt und nachgeholt. Dieselben Daten lassen sich auch ohne Server als Datei austauschen und zusammenführen. Der Zugangsschlüssel liegt in `~/.local/share/hyperbolic/sync.json` und kommt in kein Backup.
- **Abspielen mit mpv (Warteschlange):** Das erste Video startet mpv, jedes weitere aus Hyperbolic (Knopf in der Liste, „Schon heruntergeladen“ oder Benachrichtigung) wird hinten an die Playlist angehängt, solange mpv läuft. Schließt du mpv, startet das nächste Video ein neues. Solange mpv läuft, zeigt eine **Leiste unten**, was gerade spielt und was danach kommt, mit 10 Sekunden zurück, Pause und Nächstes. Beim Streamen stehen dort auch Tempo und Pufferstand. Ohne mpv (`sudo pacman -S mpv`) oder abgeschaltet: Standard-Player.
- **Weiterschauen:** Hyperbolic liest über mpvs Steuer-Socket mit, wo du gerade bist. Angefangene Videos zeigen einen Balken und „bis 12:34 gesehen“ und starten beim nächsten Mal dort (3 Sekunden davor), auch nach einem Neustart. Gilt nur für aus Hyperbolic gestartete Videos.
- **Streamen ohne Download:** „Streamen“ (Start und Downloads) bzw. der Abspielen-Knopf neben „Laden“ (Abos) öffnet das Video direkt in mpv, mit gewählter Qualität, Warteschlange, „gesehen“ und Weiterschauen. SponsorBlock-Kategorien auf „Schneiden“ werden übersprungen, „Markieren“ wird ein Kapitel. Wer in ein übersprungenes Segment zurückspult, sieht es. Der Puffer richtet sich nach deiner `mpv.conf`. Das Überspringen braucht mpv 0.39 oder neuer.
- **Protokoll:** *Einstellungen → Protokoll* zeigt die Meldungen von yt-dlp und mpv seit dem Start, zum Kopieren und Leeren. Es liegt **nur im Arbeitsspeicher** und wird nie auf die Platte geschrieben. Häufige YouTube-Fehler (Bot-Prüfung, nur für Mitglieder, Altersbeschränkung …) erklärt Hyperbolic kurz auf Deutsch. Verlangt YouTube eine Anmeldung, schaltet **„Firefox-Anmeldung nutzen“** die Cookies aus Firefox ein und versucht es gleich noch einmal; YouTube sieht dann dein Konto.
- **Platz sparen (RAM-Disk):** „Gesehene löschen“ in der Download-Liste entfernt alle gesehenen Dateien, außer was gerade in mpv läuft oder eingereiht ist. Auf Wunsch automatisch, sobald du ein zu Ende gesehenes Video verlässt (Einstellungen → Allgemein → „Nach dem Ansehen“, standardmäßig aus). Passt ein Download voraussichtlich nicht mehr, **wartet er und läuft von selbst weiter**, sobald genug Platz frei ist („Trotzdem laden“ übergeht das; abschaltbar unter Einstellungen → Allgemein). Ist der Ordner dafür grundsätzlich zu klein, warnt Hyperbolic nur.
- **Benachrichtigungen:** „Download fertig“ mit **Abspielen** (auch per Klick auf die Meldung) und **Im Ordner zeigen**; Fehler werden ebenfalls gemeldet.
- **yt-dlp bleibt aktuell:** Beim Start aktualisiert Hyperbolic seine eigene yt-dlp-Kopie. Ist ein System-yt-dlp veraltet, erscheint ein Hinweis mit Lösung. Alle drei Funktionen lassen sich in den Einstellungen abschalten.

## Firefox-Add-on „Hyperbolic Sender“

Rechtsklick auf YouTube → **An Hyperbolic senden**. Hyperbolic startet den Download sofort,
mit Qualität, Zielordner und SponsorBlock aus seinen Einstellungen. Das Add-on funktioniert:

- auf **Video-Vorschaubildern** (Startseite, Suche, Empfehlungen, Kanäle),
- auf einer **Videoseite** (Rechtsklick irgendwo neben dem Player). Auf dem Player selbst zeigt YouTube sein eigenes Menü, dort hilft **Shift + Rechtsklick**,
- auf **Kanälen** (Rechtsklick auf den Kanalnamen oder auf die Kanalseite): Hyperbolic **abonniert** den Kanal, geladen wird dabei nichts,
- für Shorts, `youtu.be`-Links, Live-Videos und Playlists,
- über den **Knopf in der Symbolleiste**: Er schickt die aktuelle Seite (auf Kanalseiten: abonnieren), auch außerhalb von YouTube, an Hyperbolic.

Die Verbindung läuft nur lokal über `127.0.0.1:47811`. Webseiten können diese Schnittstelle nicht nutzen,
Hyperbolic lehnt solche Anfragen ab.

**Hyperbolic läuft nicht?** Dann startet das Add-on die App über einen `hyperbolic://`-Link, und der
Download beginnt automatisch. Beim ersten Mal fragt Firefox, womit der Link geöffnet werden soll:
*Hyperbolic* wählen und **„Immer erlauben“** anhaken. Dafür muss das AppImage einmal von Hand gestartet
worden sein. Dabei legt es einen Desktop-Eintrag an (`~/.local/share/applications/io.github.hyperbolic.desktop`, dient auch dem Taskleisten-Icon unter Wayland; hat ein AppImage-Tool wie Gear Lever schon einen Startmenü-Eintrag angelegt, bleibt dieser unsichtbar, damit nichts doppelt erscheint)
und registriert sich für `hyperbolic://`. Verschiebst oder aktualisierst du das AppImage, zieht der nächste
Start den Eintrag nach. Den Status zeigt *Einstellungen → Werkzeuge*.

### Installieren

Normale Firefox-Versionen installieren dauerhaft nur von Mozilla signierte Add-ons.

- **Zum Ausprobieren:** `about:debugging#/runtime/this-firefox` → *Temporäres Add-on laden…* → die `.xpi` (oder `browser-extension/manifest.json`) wählen. Das Add-on bleibt bis zum nächsten Firefox-Neustart.
- **Dauerhaft (einmalig signieren lassen, kostenlos):**
  1. Auf https://addons.mozilla.org/developers/ anmelden → *Submit a New Add-on* → **On your own** (selbst verteilen, wird nicht öffentlich gelistet).
  2. Die `Hyperbolic-Firefox-…-unsigniert.xpi` aus dem Release hochladen. Mozilla prüft automatisch und signiert innerhalb weniger Minuten.
  3. Die signierte `.xpi` herunterladen und in Firefox ziehen.
- **Automatisch bei jedem Release:** Unter https://addons.mozilla.org/developers/addon/api/key/ einen API-Schlüssel erzeugen und im GitHub-Repo unter *Settings → Secrets and variables → Actions* als `AMO_JWT_ISSUER` und `AMO_JWT_SECRET` speichern. Die Action hängt dann zusätzlich eine signierte `Hyperbolic-Firefox-vX.Y.Z.xpi` an jedes Release.

## Voraussetzungen (CachyOS / Arch)

```bash
sudo pacman -S --needed yt-dlp ffmpeg deno
```

Optional für *Mehrere Verbindungen pro Datei*: `sudo pacman -S aria2`.

`deno` braucht yt-dlp inzwischen für YouTube (JS-Challenges). `node` oder `bun` funktionieren
auch, die App erkennt das automatisch.

Statt des System-yt-dlp kann die App unter *Einstellungen → Werkzeuge → Eigene yt-dlp-Kopie herunterladen*
eine eigene Kopie verwalten (`~/.local/share/hyperbolic/bin/yt-dlp`) und per Knopfdruck aktualisieren.
Gesucht wird in dieser Reihenfolge: eigener Pfad → verwaltete Kopie → System → im AppImage gebündelt.

## AppImage

```bash
chmod +x Hyperbolic-x86_64.AppImage
```

```bash
./Hyperbolic-x86_64.AppImage
```

Lizenz: MIT (siehe `LICENSE`). Die eingebauten Icons stammen von [Lucide](https://lucide.dev) (ISC-Lizenz).

Selbst bauen (braucht `rust` und `squashfs-tools`):

```bash
sudo pacman -S --needed rust squashfs-tools
```

```bash
./build-appimage.sh
```

Mit `BUNDLE_YTDLP=1 ./build-appimage.sh` wird yt-dlp mit ins AppImage gepackt.

Die Einstellungen liegen in `~/.config/hyperbolic/config.toml`.

### Automatische Updates

Jedes Release-AppImage enthält die Update-Information nach AppImage-Standard
(`gh-releases-zsync|ShiroCookie|hyperbolic|latest|Hyperbolic-*-x86_64.AppImage.zsync`).
Zu jedem Release gehört außerdem eine `.zsync`-Datei, damit Updates nur die geänderten Teile laden.
Gear Lever, AppImageUpdate und AppImageLauncher finden Updates darüber selbst.

Fragt ein Manager nach einer Update-URL, passt diese:

```
https://github.com/ShiroCookie/hyperbolic/releases/download/*/Hyperbolic-*-x86_64.AppImage
```

Die Version steht in Hyperbolic unter *Einstellungen → Werkzeuge* ganz unten.

### Releases bauen

GitHub Actions (`.github/workflows/release.yml`) baut AppImage, `.zsync`, Firefox-Add-on und Prüfsummen und
veröffentlicht sie als GitHub Release:

- **Automatisch:** `version` in `Cargo.toml` erhöhen und nach `main` pushen. Gibt es für die Version noch
  kein Release, entstehen Tag `vX.Y.Z` und Release von selbst.
- **Per Tag:** `git tag v0.2.0 && git push origin v0.2.0`, oder im Browser unter *Releases → Draft a new release*.
- **Testbuild ohne Release:** *Actions → Release AppImage → Run workflow*. Das Ergebnis hängt als Artefakt am Lauf.

## Entwicklung

```bash
cargo run
```

```bash
cargo test
```
