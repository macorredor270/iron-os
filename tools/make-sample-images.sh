#!/usr/bin/env bash
# Regenerates the sample images copied to /usr/share/imagenes on the IRON OS
# disk (one per format the system decodes; all made from IRON's own logo and
# screenshots). Build tooling only: needs
# ImageMagick; the files are committed, so building IRON does not.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
out="$root/assets/imagenes"
mkdir -p "$out"
magick "$root/assets/logo/iron-logo.png" -strip -resize 720x -colors 64 \
    -define png:compression-level=9 "$out/iron-logo.png"
cp "$root/web/iron-logo.webp" "$out/iron-logo.webp"
magick "$root/docs/screenshots/desktop/x86_64-desktop.png" -strip -resize 640x \
    -quality 85 "$out/escritorio.jpg"
magick "$root/docs/screenshots/desktop/x86_64-browser.png" -strip -resize 480x \
    -colors 32 "$out/navegador.gif"
ls -la "$out"
