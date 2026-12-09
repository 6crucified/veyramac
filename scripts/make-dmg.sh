#!/usr/bin/env bash
# Packs build/Pixel.app into a drag-to-install disk image: the app next to a
# link to /Applications.
#
#   scripts/make-dmg.sh build/Pixel-0.2.0.dmg
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:?usage: make-dmg.sh <out.dmg>}"
APP="$ROOT/build/Pixel.app"
[ -d "$APP" ] || { echo "build/Pixel.app missing: run scripts/build-app.sh first" >&2; exit 1; }

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
ditto "$APP" "$STAGE/Pixel.app"
ln -s /Applications "$STAGE/Applications"
rm -f "$OUT"
hdiutil create -volname "Pixel" -srcfolder "$STAGE" -fs HFS+ -format UDZO -imagekey zlib-level=9 -ov "$OUT" >/dev/null
echo "Built $OUT ($(du -h "$OUT" | cut -f1))"
