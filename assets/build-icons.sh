#!/usr/bin/env bash
# Renders the icon SVGs into the PNG, ICO and ICNS files the app and its installers use.
# icon.svg is Classic, the default that installers and the executable carry; icon-<style>.svg are
# the other styles offered in Preferences. tray*.svg are the same marks without their tile.
# Needs resvg (`cargo install resvg`) and Python 3 with Pillow.
set -euo pipefail
cd "$(dirname "$0")"

render() {
    resvg -w "$1" -h "$1" "$2" "$3"
}

# The tile alone, without the Dock grid's transparent margin: what the app draws inside itself, so
# that it fills the space it is given.
render_logo() {
    sed 's/viewBox="0 0 1024 1024"/viewBox="100 100 824 824"/' "$1" | resvg -w 128 -h 128 --resources-dir . - "$2"
}

mkdir -p icons
for size in 16 24 32 48 64 128 256 512 1024; do
    render "$size" icon.svg "icons/${size}x${size}.png"
done
for size in 48 64; do
    render "$size" tray.svg "icons/tray-${size}x${size}.png"
done
cp icons/512x512.png icons/icon.png
render_logo icon.svg icons/logo.png

for source in icon-*.svg; do
    style="${source#icon-}"
    style="${style%.svg}"
    mkdir -p "icons/$style"
    for size in 32 256; do
        render "$size" "$source" "icons/$style/${size}x${size}.png"
    done
    render_logo "$source" "icons/$style/logo.png"
    render 64 "tray-$style.svg" "icons/$style/tray-64x64.png"
done

python3 - <<'PY'
from PIL import Image

sizes = [16, 24, 32, 48, 64, 128, 256]
images = [Image.open(f"icons/{s}x{s}.png") for s in sizes]
images[-1].save("icons/icon.ico", sizes=[(s, s) for s in sizes], append_images=images[:-1])
Image.open("icons/1024x1024.png").save("icons/icon.icns")
PY

echo "icons written to $(pwd)/icons"
