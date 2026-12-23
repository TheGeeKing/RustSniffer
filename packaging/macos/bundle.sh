#!/usr/bin/env bash
# Makes RustSniffer.app in the current folder, out of one program per processor.
# Usage: bundle.sh <version> <program>...
set -euo pipefail

version="$1"
shift
root="$(cd "$(dirname "$0")/../.." && pwd)"
app=RustSniffer.app
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create -output "$app/Contents/MacOS/rustsniffer" "$@"
sed "s/@VERSION@/$version/g" "$root/packaging/macos/Info.plist" > "$app/Contents/Info.plist"

# Needs none of the dependencies, so this is much faster than cargo.
rustc --edition 2024 -o "$work/draw" "$root/examples/icon.rs"
mkdir "$work/icon.iconset"
for size in 16 32 128 256 512; do
  for scale in 1 2; do
    suffix=""
    if [ "$scale" = 2 ]; then suffix="@2x"; fi
    pixels=$((size * scale))
    "$work/draw" "$pixels" "$work/icon.bmp"
    sips -s format png "$work/icon.bmp" \
      --out "$work/icon.iconset/icon_${size}x${size}$suffix.png" > /dev/null
  done
done
iconutil -c icns -o "$app/Contents/Resources/icon.icns" "$work/icon.iconset"

# Without an Apple certificate. Apple processors only run signed programs.
codesign --force --sign - "$app"
codesign --verify --strict "$app"
