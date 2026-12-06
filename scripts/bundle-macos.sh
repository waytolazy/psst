#!/usr/bin/env bash
# Build BenchLab.app from a release binary. Run on macOS: scripts/bundle-macos.sh [target-triple]
set -euo pipefail
cd "$(dirname "$0")/.."
TARGET=${1:-}
BIN=target/${TARGET:+$TARGET/}release/benchlab
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP=dist/BenchLab.app
rm -rf "$APP" && mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/benchlab"
sed "s/__VERSION__/$VERSION/g" packaging/macos/Info.plist > "$APP/Contents/Info.plist"
ICONSET=$(mktemp -d)/benchlab.iconset && mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/icon-1024.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) assets/icon-1024.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/benchlab.icns"
codesign --force --deep --sign - "$APP"   # ad-hoc signature (required on Apple Silicon)
echo "built $APP"
