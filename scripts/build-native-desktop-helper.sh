#!/usr/bin/env bash
# Print only the requested architecture's installed-provider binary on stdout.
set -euo pipefail
project=$(cd "$(dirname "$0")/.." && pwd -P)
target=${CARGO_TARGET_DIR:-"$project/.local-artifacts/native-target"}
mkdir -p "$target"
target=$(cd "$target" && pwd -P)
case "${1:-}" in
    x86_64) mac_arch=x86_64 ;;
    aarch64) mac_arch=arm64 ;;
    *) printf '%s\n' 'Supply desktop helper architecture x86_64 or aarch64.' >&2; exit 2 ;;
esac

case "$(uname -s)" in
    Linux)
        triple="$1-unknown-linux-gnu"
        cargo build --manifest-path "$project/native/linux-host/Cargo.toml" \
            --locked --release --target "$triple" --target-dir "$target" --bin lnwjud-linux-host >&2
        helper="$target/$triple/release/lnwjud-linux-host"
        ;;
    Darwin)
        options=(--package-path "$project/native/macos-host" --configuration release \
            --scratch-path "$target/macos-host" --arch "$mac_arch")
        swift build "${options[@]}" --product lnwjud-macos-host >&2
        helper="$(swift build "${options[@]}" --show-bin-path)/lnwjud-macos-host"
        ;;
    *) printf '%s\n' 'Desktop helpers require Linux or macOS.' >&2; exit 1 ;;
esac
test -f "$helper" && test ! -L "$helper" && test -x "$helper" || exit 1
printf '%s\n' "$helper"
