#!/usr/bin/env bash
# Renders assets/icon.svg into the PNG, ICO and ICNS files the app and its installers use.
# Needs resvg (`cargo install resvg`) and Python 3 with Pillow.
set -euo pipefail
cd "$(dirname "$0")"

mkdir -p icons
for size in 16 24 32 48 64 128 256 512 1024; do
    resvg -w "$size" -h "$size" icon.svg "icons/${size}x${size}.png"
done
cp icons/512x512.png icons/icon.png

python3 - <<'EOF'
from PIL import Image

sizes = [16, 24, 32, 48, 64, 128, 256]
images = [Image.open(f"icons/{s}x{s}.png") for s in sizes]
images[-1].save("icons/icon.ico", sizes=[(s, s) for s in sizes], append_images=images[:-1])
Image.open("icons/1024x1024.png").save("icons/icon.icns")
EOF

echo "icons written to $(pwd)/icons"
