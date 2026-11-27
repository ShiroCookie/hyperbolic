# Hyperbolic

Schlanker Video-Downloader für Linux im Stil von Parabolic. Er ist in Rust geschrieben,
die Oberfläche nutzt **GPUI** (das UI-Framework von Zed) über [gpui-kit](https://gpui-kit.com).
Die eigentliche Arbeit machen **yt-dlp** und **ffmpeg**.

## Funktionen

- Link einfügen und Enter drücken (oder 📋 = aus der Zwischenablage laden). Mehrere Links durch Leerzeichen getrennt gehen auch.
- **Immer beste Qualität** (`bv*+ba/b`). In den Einstellungen lässt sich der Standard auf 4K, 1440p, 1080p, 720p, 480p oder Nur-Audio ändern. Für einzelne Downloads kann man oben neben dem Link-Feld eine andere Qualität wählen.
- **Ein Zielordner** für alles, einstellbar unter Einstellungen → Zielordner.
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
- Metadaten, Thumbnail, Kapitel und Untertitel einbetten, Cookies aus dem Browser übernehmen, parallele Downloads, Playlists.
- Abbrechen, Wiederholen, Datei öffnen, Ordner zeigen.

## Voraussetzungen (CachyOS / Arch)

```bash
sudo pacman -S --needed yt-dlp ffmpeg deno
```

`deno` braucht yt-dlp inzwischen für YouTube (JS-Challenges). `node` oder `bun` funktionieren
auch, die App erkennt das automatisch.

Statt des System-yt-dlp kann die App unter *Einstellungen → Eigene yt-dlp-Kopie herunterladen*
eine eigene Kopie verwalten (`~/.local/share/hyperbolic/bin/yt-dlp`) und per Knopfdruck aktualisieren.
Gesucht wird in dieser Reihenfolge: eigener Pfad → verwaltete Kopie → System → im AppImage gebündelt.

## AppImage

```bash
chmod +x Hyperbolic-x86_64.AppImage
```

```bash
./Hyperbolic-x86_64.AppImage
```

Selbst bauen (braucht `rust`, `squashfs-tools`, `librsvg`):

```bash
sudo pacman -S --needed rust squashfs-tools librsvg
```

```bash
./build-appimage.sh
```

Mit `BUNDLE_YTDLP=1 ./build-appimage.sh` wird yt-dlp mit ins AppImage gepackt.

Die Einstellungen liegen in `~/.config/hyperbolic/config.toml`.

### Automatische Releases

GitHub Actions (`.github/workflows/release.yml`) baut das AppImage bei jedem Versions-Tag und
hängt es samt SHA256-Prüfsumme an ein GitHub Release:

```bash
git tag v0.1.0 && git push origin v0.1.0
```

Unter *Actions → Release AppImage → Run workflow* lässt sich auch ein Testbuild ohne Release
starten. Das AppImage hängt dann als Artefakt am Lauf.

## Entwicklung

```bash
cargo run
```

```bash
cargo test
```
