#!/usr/bin/env bash
# Baut Hyperbolic-x86_64.AppImage.
#   ./build-appimage.sh                 # ohne gebündeltes yt-dlp (nutzt System/verwaltete Kopie)
#   BUNDLE_YTDLP=1 ./build-appimage.sh  # yt-dlp_linux mit ins AppImage packen
# Benötigt: cargo, mksquashfs (squashfs-tools), curl, rsvg-convert oder magick
set -euo pipefail
cd "$(dirname "$0")"

RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-x86_64"
OUT="Hyperbolic-x86_64.AppImage"
APPDIR="build/AppDir"

cargo build --release

rm -rf "$APPDIR" && mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps" "$APPDIR/usr/share/icons/hicolor/scalable/apps"
install -m755 target/release/hyperbolic "$APPDIR/usr/bin/hyperbolic"
install -m755 packaging/AppRun "$APPDIR/AppRun"
install -m644 packaging/hyperbolic.desktop "$APPDIR/hyperbolic.desktop"
install -m644 packaging/hyperbolic.desktop "$APPDIR/usr/share/applications/hyperbolic.desktop"
install -m644 packaging/hyperbolic.svg "$APPDIR/usr/share/icons/hicolor/scalable/apps/hyperbolic.svg"
if command -v rsvg-convert >/dev/null; then
  rsvg-convert -w 256 -h 256 packaging/hyperbolic.svg -o "$APPDIR/hyperbolic.png"
else
  magick -background none packaging/hyperbolic.svg -resize 256x256 "$APPDIR/hyperbolic.png" 2>/dev/null \
    || convert -background none packaging/hyperbolic.svg -resize 256x256 "$APPDIR/hyperbolic.png"
fi
cp "$APPDIR/hyperbolic.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/hyperbolic.png"
ln -sf hyperbolic.png "$APPDIR/.DirIcon"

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
