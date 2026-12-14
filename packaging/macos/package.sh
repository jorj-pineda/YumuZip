#!/usr/bin/env bash
# Package a universal (Apple Silicon + Intel) macOS YumuZip.app inside a DMG.
# Requires macOS tools (lipo, iconutil, plutil, codesign, hdiutil) and rsvg-convert.
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "usage: $0 <version> <arm64-bin> <x86_64-bin> <output-dir>" >&2
  exit 2
fi

version="$1"
arm64_bin="$2"
x86_64_bin="$3"
out_dir="$4"

if [[ ! "$version" =~ ^[0-9A-Za-z.+-]+$ ]]; then
  echo "invalid version: $version" >&2
  exit 2
fi

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
icon_svg="$repo_root/assets/app-icon.svg"
plist_template="$repo_root/packaging/macos/Info.plist"

for path in "$arm64_bin" "$x86_64_bin" "$icon_svg" "$plist_template"; do
  if [ ! -f "$path" ]; then
    echo "missing required file: $path" >&2
    exit 1
  fi
done

mkdir -p "$out_dir"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

# Render assets/app-icon.svg into an Apple iconset and compile to .icns.
iconset="$stage/YumuZip.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  rsvg-convert -w "$size" -h "$size" "$icon_svg" -o "$iconset/icon_${size}x${size}.png"
  double=$((size * 2))
  rsvg-convert -w "$double" -h "$double" "$icon_svg" -o "$iconset/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$iconset" -o "$stage/YumuZip.icns"

# Assemble YumuZip.app with a universal Mach-O binary.
dmg_root="$stage/dmg"
app="$dmg_root/YumuZip.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

lipo -create -output "$app/Contents/MacOS/yumuzip" "$arm64_bin" "$x86_64_bin"
chmod 755 "$app/Contents/MacOS/yumuzip"

sed "s/__VERSION__/$version/g" "$plist_template" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

cp "$stage/YumuZip.icns" "$app/Contents/Resources/YumuZip.icns"
cp "$repo_root/LICENSE" "$app/Contents/Resources/LICENSE"
cp "$repo_root/THIRD_PARTY_NOTICES.md" "$app/Contents/Resources/THIRD_PARTY_NOTICES.md"

# Ad-hoc sign so Apple Silicon accepts the combined universal binary.
codesign --force --deep --sign - "$app"

ln -s /Applications "$dmg_root/Applications"

dmg_path="$out_dir/YumuZip-${version}-macos-universal.dmg"
rm -f "$dmg_path"
hdiutil create \
  -volname "YumuZip" \
  -srcfolder "$dmg_root" \
  -ov \
  -format UDZO \
  "$dmg_path"

echo "Created $dmg_path"
