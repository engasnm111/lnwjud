#!/usr/bin/env bash
# Stable upstream release assets, pinned to GitHub release SHA-256 and length.
# Do not use mutable continuous releases.
set -euo pipefail
if [ "$(uname -s)" != Linux ] || [ "$#" -ne 1 ]; then
    echo 'Usage on Linux: prepare-native-appimage-tools.sh <output directory>' >&2
    exit 2
fi
case "$(uname -m)" in
    x86_64)
        arch=x86_64
        tool_sha=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
        tool_bytes=15092216
        runtime_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
        runtime_bytes=944632
        ;;
    aarch64|arm64)
        arch=aarch64
        tool_sha=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158
        tool_bytes=14678536
        runtime_sha=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444
        runtime_bytes=936456
        ;;
    *) echo 'Unsupported AppImage architecture.' >&2; exit 1 ;;
esac
mkdir -p "$1"
output=$(cd "$1" && pwd -P)
work=$(mktemp -d "$output/.appimage-download-XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
download() {
    local url=$1 file=$2 sha=$3 bytes=$4
    if [ -f "$output/$file" ] && [ ! -L "$output/$file" ] &&
        [ "$(wc -c < "$output/$file")" -eq "$bytes" ] &&
        printf '%s  %s\n' "$sha" "$output/$file" | sha256sum -c --status; then
        return
    fi
    curl --fail --location --silent --show-error --retry 3 --max-time 120 --proto '=https' \
        "$url" --output "$work/$file"
    test "$(wc -c < "$work/$file")" -eq "$bytes"
    printf '%s  %s\n' "$sha" "$work/$file" | sha256sum -c
    chmod 0755 "$work/$file"
    mv -fT "$work/$file" "$output/$file"
}
download "https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-$arch.AppImage" appimagetool "$tool_sha" "$tool_bytes"
download "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-$arch" runtime "$runtime_sha" "$runtime_bytes"
chmod 0755 "$output/appimagetool" "$output/runtime"
