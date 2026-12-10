#!/usr/bin/env bash
# Build Psst.app from a release binary. Run on macOS: scripts/bundle-macos.sh [target-triple]
set -euo pipefail
cd "$(dirname "$0")/.."
TARGET=${1:-}
BIN=target/${TARGET:+$TARGET/}release/psst
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP=dist/Psst.app
rm -rf "$APP" && mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/psst"
sed "s/__VERSION__/$VERSION/g" packaging/macos/Info.plist > "$APP/Contents/Info.plist"
ICONSET=$(mktemp -d)/psst.iconset && mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/icon-1024.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) assets/icon-1024.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/psst.icns"
# Sign with the local code-signing certificate when it exists, so macOS keeps
# permissions (Screen Recording, Accessibility...) across rebuilds; an ad-hoc
# signature changes every build. Override with SIGN_IDENTITY=- (ad-hoc) or a name.
IDENTITY=${SIGN_IDENTITY:-}
if [ -z "$IDENTITY" ]; then
  IDENTITY=-
  security find-identity -p codesigning 2>/dev/null | grep -q '"Local Code Signing (Brady)"' && IDENTITY="Local Code Signing (Brady)"
fi
codesign --force --deep --sign "$IDENTITY" "$APP"
echo "built $APP"
