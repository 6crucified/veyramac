#!/usr/bin/env bash
# Builds Veyra.app (arm64, release) with SwiftPM and the Command Line Tools —
# full Xcode is not required. Output: build/Veyra.app
#
#   scripts/build-app.sh            # release build + bundle + ad-hoc signature
#   scripts/build-app.sh --open     # ... and launch it
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [ ! -f ThirdParty/chiaki/lib/libchiaki.a ]; then
  echo "note: Remote Play backend not built (scripts/build-chiaki.sh). Building without it." >&2
fi

swift build -c release --arch arm64 --product VeyraMac
BIN="$(swift build -c release --arch arm64 --show-bin-path)/VeyraMac"
VERSION="$(cat VERSION 2>/dev/null || echo 0.1.0)"

APP="build/Veyra.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/licenses"
cp "$BIN" "$APP/Contents/MacOS/Veyra"
cp LICENSE NOTICE.md "$APP/Contents/Resources/"
cp -R licenses/. "$APP/Contents/Resources/licenses/"
[ -f ThirdParty/chiaki/COPYING ] && cp ThirdParty/chiaki/COPYING "$APP/Contents/Resources/licenses/chiaki-ng-COPYING.txt"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Veyra</string>
  <key>CFBundleDisplayName</key><string>Veyra</string>
  <key>CFBundleIdentifier</key><string>app.veyra.mac</string>
  <key>CFBundleExecutable</key><string>Veyra</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.games</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSCameraUsageDescription</key><string>Veyra reads video from your HDMI capture card (macOS treats capture cards as cameras).</string>
  <key>NSLocalNetworkUsageDescription</key><string>Veyra finds and connects to your PlayStation 5 on the local network for Remote Play.</string>
  <key>NSHumanReadableCopyright</key><string>Veyra for macOS — GPL-3.0. Based on Veyra by Likely7. See Resources/NOTICE.md.</string>
</dict>
</plist>
EOF

codesign --force --sign - --timestamp=none "$APP"
echo "Built $APP ($(du -sh "$APP" | cut -f1)), $(lipo -archs "$APP/Contents/MacOS/Veyra")"
[ "${1:-}" = "--open" ] && open "$APP"
exit 0
