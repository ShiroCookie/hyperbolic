#!/usr/bin/env bash
# Baut Hyperbolic-x86_64.AppImage.
#   ./build-appimage.sh                 # ohne gebündeltes yt-dlp (nutzt System/verwaltete Kopie)
#   BUNDLE_YTDLP=1 ./build-appimage.sh  # yt-dlp_linux mit ins AppImage packen
# Benötigt: cargo, mksquashfs (squashfs-tools), curl
set -euo pipefail
cd "$(dirname "$0")"

# Fehlende Werkzeuge sofort melden, nicht erst nach dem Rust-Build
missing=()
for tool in cargo:rust mksquashfs:squashfs-tools curl:curl; do
  command -v "${tool%%:*}" >/dev/null || missing+=("${tool#*:}")
done
if (( ${#missing[@]} )); then
  echo "Es fehlen Werkzeuge. Installieren mit:" >&2
  echo "  sudo pacman -S --needed ${missing[*]}" >&2
  exit 1
fi

RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-x86_64"
OUT="Hyperbolic-x86_64.AppImage"
APPDIR="build/AppDir"

cargo build --release

rm -rf "$APPDIR" && mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps" "$APPDIR/usr/share/icons/hicolor/scalable/apps"
install -m755 target/release/hyperbolic "$APPDIR/usr/bin/hyperbolic"
install -m755 packaging/AppRun "$APPDIR/AppRun"
# Dateinamen = App-ID (io.github.hyperbolic): darüber ordnet die Taskleiste unter
# Wayland das Fenster der .desktop-Datei und damit dem Icon zu.
ID=io.github.hyperbolic
install -m644 "packaging/$ID.desktop" "$APPDIR/$ID.desktop"
install -m644 "packaging/$ID.desktop" "$APPDIR/usr/share/applications/$ID.desktop"
install -m644 packaging/hyperbolic.svg "$APPDIR/usr/share/icons/hicolor/scalable/apps/$ID.svg"
install -m644 "packaging/$ID.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/$ID.png"
install -m644 "packaging/$ID.png" "$APPDIR/$ID.png"
ln -sf "$ID.png" "$APPDIR/.DirIcon"

if [[ "${BUNDLE_YTDLP:-0}" == "1" ]]; then
  curl -L --fail -o "$APPDIR/usr/bin/yt-dlp" \
    https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux
  chmod 755 "$APPDIR/usr/bin/yt-dlp"
fi

mkdir -p build
[[ -f build/runtime-x86_64 ]] || curl -L --fail -o build/runtime-x86_64 "$RUNTIME_URL"
rm -f build/app.squashfs
mksquashfs "$APPDIR" build/app.squashfs -root-owned -noappend -comp zstd -quiet
cat build/runtime-x86_64 build/app.squashfs > "$OUT"
chmod +x "$OUT"
echo "Fertig: $OUT ($(du -h "$OUT" | cut -f1))"
