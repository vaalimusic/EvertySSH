#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
[[ "$(uname -s)" == Darwin ]] || { echo "Run this script on macOS" >&2; exit 1; }
cargo build --release --locked -p everty-ssh
APP="dist/EvertySSH.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/everty-ssh "$APP/Contents/MacOS/EvertySSH"
cp packaging/macos/Info.plist "$APP/Contents/Info.plist"
ICONSET="$(mktemp -d)/EvertySSH.iconset"
mkdir -p "$ICONSET"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" Logo.png --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" Logo.png --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/EvertySSH.icns"
rm -r "$(dirname "$ICONSET")"
codesign --force --sign - "$APP"
ditto -c -k --sequesterRsrc --keepParent "$APP" dist/EvertySSH-macOS-$(uname -m).zip
echo "Built $APP"
