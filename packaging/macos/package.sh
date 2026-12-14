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

# Keep signing credentials out of the environment of the build tools.
certificate="${APPLE_CERTIFICATE_P12:-}"
password="${APPLE_CERTIFICATE_PASSWORD:-}"
identity="${APPLE_SIGNING_IDENTITY:-}"
unset APPLE_CERTIFICATE_P12 APPLE_CERTIFICATE_PASSWORD APPLE_SIGNING_IDENTITY

if [[ ! "$version" =~ ^[0-9A-Za-z.+-]+$ ]]; then
  echo "invalid version: $version" >&2
  exit 2
fi

bundle_version="${BUNDLE_VERSION:-$version}"
if [[ ! "$bundle_version" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]]; then
  echo "invalid bundle version (must be numeric MAJOR.MINOR.PATCH): $bundle_version" >&2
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
keychain=""
cleanup() {
  if [[ -n "$keychain" ]]; then
    security delete-keychain "$keychain" || echo "Could not unregister signing keychain" >&2
  fi
  rm -rf "$stage"
}
trap cleanup EXIT

# Security and codesign diagnostics can include the signing identity.
run_private() {
  if ! "$@" >/dev/null 2>&1; then
    echo "macOS signing failed during $1 $2" >&2
    exit 1
  fi
}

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

sed "s/__VERSION__/$bundle_version/g" "$plist_template" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

cp "$stage/YumuZip.icns" "$app/Contents/Resources/YumuZip.icns"
cp "$repo_root/LICENSE" "$app/Contents/Resources/LICENSE"
cp "$repo_root/THIRD_PARTY_NOTICES.md" "$app/Contents/Resources/THIRD_PARTY_NOTICES.md"

if [[ -n "$certificate" && -n "$password" && -n "$identity" ]]; then
  keychain="$stage/signing.keychain-db"
  keychain_password="$(openssl rand -hex 32)"
  printf '%s' "$certificate" | base64 -D > "$stage/signing.p12"
  run_private security create-keychain -p "$keychain_password" "$keychain"
  run_private security unlock-keychain -p "$keychain_password" "$keychain"
  run_private security import "$stage/signing.p12" -k "$keychain" -P "$password" -T /usr/bin/codesign
  rm -f "$stage/signing.p12"
  run_private security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$keychain_password" "$keychain"

  run_private codesign --force --options runtime --timestamp --sign "$identity" --keychain "$keychain" "$app"
else
  # Ad-hoc sign so Apple Silicon accepts the combined universal binary.
  codesign --force --deep --sign - "$app"
fi

ln -s /Applications "$dmg_root/Applications"

dmg_path="$out_dir/YumuZip-${version}-macos-universal.dmg"
rm -f "$dmg_path"
hdiutil create \
  -volname "YumuZip" \
  -srcfolder "$dmg_root" \
  -ov \
  -format UDZO \
  "$dmg_path"

# The same signed app as a zip, for YumuZip's in-app updater, which unpacks
# zips itself (src/update.rs). Plain files only: no resource forks, extended
# attributes, quarantine flags or ACLs. People downloading by hand use the DMG.
app_zip="$out_dir/YumuZip-${version}-macos-universal.app.zip"
rm -f "$app_zip"
ditto -c -k --keepParent --norsrc --noextattr --noqtn --noacl "$app" "$app_zip"
echo "Created $app_zip"

if [[ -n "$keychain" ]]; then
  run_private codesign --force --timestamp --sign "$identity" --keychain "$keychain" "$dmg_path"
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    echo "signed=true" >> "$GITHUB_OUTPUT"
  fi
fi

echo "Created $dmg_path"
