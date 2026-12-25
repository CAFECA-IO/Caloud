#!/bin/sh
# Info: (20261219 - Luphia) 由標誌原始檔產生管理介面用的點陣圖（docs/04 §4.1）。需要 rsvg-convert 與 Python Pillow。
# Info: (20261219 - Luphia)   sh docs/images/brand/build.sh
set -eu
cd "$(dirname "$0")"
out=../../../web/ds
tmp=$(mktemp -d)
trap 'rm -r "$tmp"' EXIT
python3 sync.py
cp caloud-favicon-16.svg "$out/favicon.svg"
cp caloud-mark.svg "$out/logo.svg"
cp caloud-favicon-32.svg "$out/logo-small.svg"
rsvg-convert -w 512 -h 512 caloud-mark.svg -o "$out/logo-512.png"
# Info: (20261219 - Luphia) favicon：16px 用專門的 16 格線版本，32／48px 用 32 格線版本（不從完整標誌縮小）
rsvg-convert -w 16 -h 16 caloud-favicon-16.svg -o "$tmp/16.png"
rsvg-convert -w 32 -h 32 caloud-favicon-32.svg -o "$tmp/32.png"
rsvg-convert -w 48 -h 48 caloud-favicon-32.svg -o "$tmp/48.png"
python3 - "$tmp" "$out/favicon.ico" <<'PY'
import sys
from PIL import Image
d, out = sys.argv[1], sys.argv[2]
ims = {s: Image.open(f"{d}/{s}.png").convert("RGBA") for s in (16, 32, 48)}
ims[48].save(out, format="ICO", sizes=[(16, 16), (32, 32), (48, 48)], append_images=[ims[16], ims[32]])
PY
echo "已更新 web/ds/logo.svg、logo-small.svg、logo-512.png、favicon.svg、favicon.ico"
