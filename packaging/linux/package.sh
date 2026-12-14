#!/usr/bin/env bash
# Package a Linux x86_64 tarball containing the binary, desktop entry, icon and notices.
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: $0 <version> <binary> <output-dir>" >&2
  exit 2
fi

version="$1"
binary="$2"
out_dir="$3"

if [[ ! "$version" =~ ^[0-9A-Za-z.+-]+$ ]]; then
  echo "invalid version: $version" >&2
  exit 2
fi

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
desktop_file="$repo_root/packaging/linux/yumuzip.desktop"
icon_svg="$repo_root/assets/app-icon.svg"

for path in "$binary" "$desktop_file" "$icon_svg"; do
  if [ ! -f "$path" ]; then
    echo "missing required file: $path" >&2
    exit 1
  fi
done

mkdir -p "$out_dir"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

bundle_name="YumuZip-${version}-linux-x86_64"
bundle_dir="$stage/$bundle_name"
mkdir -p "$bundle_dir"

install -m 755 "$binary" "$bundle_dir/yumuzip"
install -m 644 "$desktop_file" "$bundle_dir/yumuzip.desktop"
install -m 644 "$icon_svg" "$bundle_dir/yumuzip.svg"
install -m 644 "$repo_root/LICENSE" "$bundle_dir/LICENSE"
install -m 644 "$repo_root/THIRD_PARTY_NOTICES.md" "$bundle_dir/THIRD_PARTY_NOTICES.md"

archive="$out_dir/${bundle_name}.tar.gz"
rm -f "$archive"
tar -C "$stage" -czf "$archive" "$bundle_name"

echo "Created $archive"
