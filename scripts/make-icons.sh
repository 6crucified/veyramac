#!/usr/bin/env bash
# Regenerates the app icons from scripts/make-icon.swift:
#   assets/Pixel.icns     release builds (dark plate)
#   assets/PixelDev.icns  local development builds (Apple's blank template plate)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
icns() { # <png 1024> <out.icns>
  local set="$TMP/$(basename "$2" .icns).iconset"
  mkdir -p "$set"
  for s in 16 32 128 256 512; do
    sips -z $s $s "$1" --out "$set/icon_${s}x${s}.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) "$1" --out "$set/icon_${s}x${s}@2x.png" >/dev/null
  done
  iconutil -c icns "$set" -o "$2"
}
swift scripts/make-icon.swift assets/icon-1024.png
swift scripts/make-icon.swift assets/icon-dev-1024.png --dev
icns assets/icon-1024.png assets/Pixel.icns
icns assets/icon-dev-1024.png assets/PixelDev.icns
ls -la assets
