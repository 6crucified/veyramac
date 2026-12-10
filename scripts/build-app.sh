#!/usr/bin/env bash
# Builds Pixel.app (arm64, release) with Cargo (Rust, gpui) and the Command Line Tools —
# full Xcode is not required. Output: "build/Pixel Dev.app" (release: build/Pixel.app)
#
#   scripts/build-app.sh            # release build + bundle + ad-hoc signature
#   scripts/build-app.sh --open     # ... and launch it
#   PIXEL_VERSION=0.2.0 scripts/build-app.sh   # release version number
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [ ! -f ThirdParty/chiaki/lib/libchiaki.a ]; then
  echo "note: Remote Play backend not built (scripts/build-chiaki.sh). Building without it." >&2
fi

(cd rust && cargo build --release -p pixel-app)
BIN="rust/target/release/Pixel"
# Release builds (CI) pass PIXEL_VERSION=X.Y.Z. Local builds are "<VERSION>-dev":
# the updater treats them as older than any release of that line and never
# checks on its own.
VERSION="${PIXEL_VERSION:-$(cat VERSION 2>/dev/null || echo 0.0)-dev}"

# Releases are "Pixel" (build/Pixel.app). Local builds are "Pixel Dev"
# (build/Pixel Dev.app) with the template icon, so they never look like the
# installed app in the Dock or menu bar. Same bundle ID, so settings, Keychain
# items and pairing are shared.
ICON=assets/Pixel.icns NAME=Pixel
[ -n "${PIXEL_VERSION:-}" ] || { ICON=assets/PixelDev.icns; NAME="Pixel Dev"; }
APP="build/${NAME}.app"
rm -rf "$APP"
[ "$NAME" = "Pixel Dev" ] && rm -rf build/Pixel.app   # stale non-dev local build
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/licenses"
cp "$BIN" "$APP/Contents/MacOS/Pixel"
cp LICENSE NOTICE.md "$APP/Contents/Resources/"
# Icons come from scripts/make-icons.sh. Local (dev) builds get the template-style
# icon so they're easy to tell apart from an installed release.
cp "$ICON" "$APP/Contents/Resources/Pixel.icns"
cp -R licenses/. "$APP/Contents/Resources/licenses/"
[ -f ThirdParty/chiaki/COPYING ] && cp ThirdParty/chiaki/COPYING "$APP/Contents/Resources/licenses/chiaki-ng-COPYING.txt"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>${NAME}</string>
  <key>CFBundleDisplayName</key><string>${NAME}</string>
  <key>CFBundleIdentifier</key><string>app.pixel.mac</string>
  <key>CFBundleExecutable</key><string>Pixel</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIconFile</key><string>Pixel</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.games</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSCameraUsageDescription</key><string>Pixel reads video from your HDMI capture card (macOS treats capture cards as cameras).</string>
  <key>NSLocalNetworkUsageDescription</key><string>Pixel finds and connects to your PlayStation 5 on the local network for Remote Play.</string>
  <key>NSHumanReadableCopyright</key><string>Pixel for macOS — GPL-3.0. Based on Veyra by Likely7. See Resources/NOTICE.md.</string>
</dict>
</plist>
EOF

codesign --force --sign - --timestamp=none "$APP"
echo "Built $APP ($(du -sh "$APP" | cut -f1)), $(lipo -archs "$APP/Contents/MacOS/Pixel")"
[ "${1:-}" = "--open" ] && open "$APP"
exit 0
