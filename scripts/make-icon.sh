#!/usr/bin/env bash
# Regenerate packaging/AppIcon.icns from packaging/AppIcon.svg.
# Uses whatever SVG rasterizer is available; all ship with macOS.
set -euo pipefail
cd "$(dirname "$0")/.."

svg="packaging/AppIcon.svg"
out="packaging/AppIcon.icns"
[ -f "$svg" ] || { echo "missing $svg" >&2; exit 1; }

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
set_dir="$tmp/AppIcon.iconset"
mkdir -p "$set_dir"

render() { # <pixels> <outfile>
  local px="$1" file="$2"
  if command -v rsvg-convert >/dev/null 2>&1; then
    rsvg-convert -w "$px" -h "$px" "$svg" -o "$file"
  elif command -v magick >/dev/null 2>&1; then
    magick -background none "$svg" -resize "${px}x${px}" "$file"
  elif command -v qlmanage >/dev/null 2>&1; then
    local dir
    dir="$(dirname "$file")"
    qlmanage -t -s "$px" -o "$dir" "$svg" >/dev/null 2>&1
    mv "$dir/$(basename "$svg").png" "$file"
  else
    sips -s format png --resampleHeightWidth "$px" "$px" "$svg" --out "$file" >/dev/null
  fi
}

for base in 16 32 128 256 512; do
  render "$base" "$set_dir/icon_${base}x${base}.png"
  render "$((base * 2))" "$set_dir/icon_${base}x${base}@2x.png"
done

iconutil -c icns "$set_dir" -o "$out"
echo "wrote $out"
