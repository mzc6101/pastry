#!/bin/sh
# Xcode-free build: cargo + iconutil + codesign (+ swiftc for the optional on-device-model helper).
# Produces build/Pastry.app and installs it to /Applications/Pastry.app.
# Usage: ./build.sh                build + install
#        ./build.sh --no-install   build only
#        ./build.sh --dev          build build/Pastry Dev.app (bundle id com.manavchordia.pastry.dev: its own settings,
#                                  login item and Accessibility grant), no install
set -e
cd "$(dirname "$0")"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ID=com.manavchordia.pastry
NAME=Pastry
if [ "$1" = "--dev" ]; then ID=com.manavchordia.pastry.dev; NAME="Pastry Dev"; fi
APP="build/$NAME.app"
rm -rf "$APP" build/AppIcon.iconset
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

# The project's .cargo/config.toml pins /usr/bin/clang as the linker (a `cc` shim earlier on PATH can break linking).
cargo build --release --bins
cp target/release/Pastry "$APP/Contents/MacOS/Pastry"

# Apple Intelligence (FoundationModels) has no C/ObjC API, so suggestions use a tiny Swift helper. Optional: without it
# Pastry ranks suggestions with its built-in heuristic.
if command -v swiftc >/dev/null 2>&1; then
  swiftc -O -target "$(uname -m)-apple-macos14.0" helper/PastryModel.swift -o "$APP/Contents/MacOS/PastryModel" \
    -Xlinker -weak_framework -Xlinker FoundationModels
else
  echo "note: swiftc not found; building without the on-device model helper (quick ranking only)"
fi

target/release/make-icon build/AppIcon.iconset
iconutil -c icns build/AppIcon.iconset -o "$APP/Contents/Resources/AppIcon.icns"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>$NAME</string>
  <key>CFBundleDisplayName</key><string>$NAME</string>
  <key>CFBundleExecutable</key><string>Pastry</string>
  <key>CFBundleIdentifier</key><string>$ID</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
  <key>NSHumanReadableCopyright</key><string>Copyright © 2026 Manav Chordia</string>
</dict></plist>
EOF
plutil -lint "$APP/Contents/Info.plist" >/dev/null
# Stable signature so the Accessibility grant survives rebuilds: sign with the self-signed "Pastry Dev" identity if it exists
# (the designated requirement then pins the certificate, not the cdhash); otherwise ad-hoc with a fixed designated requirement.
# One-time identity setup: see README ("Signing"). The helper is signed first, then the app around it.
if security find-identity -p codesigning | grep -q '"Pastry Dev"'; then
  [ -f "$APP/Contents/MacOS/PastryModel" ] && codesign --force --sign "Pastry Dev" --identifier "$ID.model" "$APP/Contents/MacOS/PastryModel"
  codesign --force --sign "Pastry Dev" "$APP"
else
  echo "note: no 'Pastry Dev' identity; ad-hoc signing (Accessibility grant may need re-granting)"
  [ -f "$APP/Contents/MacOS/PastryModel" ] && codesign --force --sign - --identifier "$ID.model" "$APP/Contents/MacOS/PastryModel"
  codesign --force --sign - -r="designated => identifier \"$ID\"" "$APP"
fi
codesign -dr - "$APP" 2>&1 | sed -n 's/^designated/designated/p'
echo "built $APP ($(du -sh "$APP" | cut -f1))"
[ "$1" = "--no-install" ] || [ "$1" = "--dev" ] && exit 0

# install: quit any running instance first, then replace /Applications/Pastry.app
osascript -e "tell application id \"$ID\" to quit" >/dev/null 2>&1 || true
for i in 1 2 3 4 5 6 7 8 9 10; do pgrep -x Pastry >/dev/null || break; sleep 0.3; done
pkill -x Pastry 2>/dev/null || true
rm -rf /Applications/Pastry.app
cp -R "$APP" /Applications/Pastry.app
echo "installed /Applications/Pastry.app"
