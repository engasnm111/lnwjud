#!/usr/bin/env bash
set -euo pipefail

project=$(cd "$(dirname "$0")/.." && pwd -P)
# A candidate is for the isolated package exercise only. It never receives
# production filenames and does not weaken the default release parity gate.
candidate=false
suffix=
if [ "$#" -eq 4 ] && [ "$1" = --fixture ]; then
    candidate=true
    suffix=-candidate
    set -- "$2" "$3" "" "$4"
fi
if [ "$#" -eq 3 ] && [ "$1" = --build ]; then
    if [ ! -f "$2" ]; then
        printf '%s\n' 'Supply release parity evidence for the native desktop and runtime binaries.' >&2
        exit 1
    fi
    target=${CARGO_TARGET_DIR:-"$project/.local-artifacts/native-target"}
    mkdir -p "$target"
    target=$(cd "$target" && pwd -P)
    (
        cd "$project/native/runtime"
        export CARGO_TARGET_DIR="$target"
        # libgit2's bundled SHA1DC receives byte-aligned Git objects.
        # Select its aligned-buffer implementation and keep collision detection enabled.
        export CFLAGS="${CFLAGS:+$CFLAGS }-DSHA1DC_FORCE_ALIGNED_ACCESS"
        cargo build --locked --release --bin lnwjud-runtime
    )
    (
        cd "$project"
        corepack pnpm@10.15.0 --filter @lnwjud/desktop build:renderer:native
        cd "$project/native/desktop"
        export CARGO_TARGET_DIR="$target"
        export CFLAGS="${CFLAGS:+$CFLAGS }-DSHA1DC_FORCE_ALIGNED_ACCESS"
        cargo build --locked --release --bin lnwjud
    )
    set -- "$target/release/lnwjud-runtime" "$target/release/lnwjud" "$2" "$3"
fi
if [ "$#" -ne 4 ]; then
    printf '%s\n' 'Usage: build-native-unix-package.sh --build <parity evidence> <output directory>' \
        '   or: build-native-unix-package.sh <runtime> <desktop> <parity evidence> <output directory>' \
        '   or: build-native-unix-package.sh --fixture <runtime> <desktop> <output directory>' >&2
    exit 2
fi

runtime=$(cd "$(dirname "$1")" && printf '%s/%s' "$(pwd -P)" "$(basename "$1")")
desktop=$(cd "$(dirname "$2")" && printf '%s/%s' "$(pwd -P)" "$(basename "$2")")
version=$(node -p 'require(process.argv[1]).version' "$project/package.json")

architecture_of_elf() {
    local machine
    machine=$(LC_ALL=C readelf -h -- "$1" | awk -F ': *' '/^[[:space:]]*Machine:/ { print $2 }')
    case "$machine" in
        'Advanced Micro Devices X86-64') printf '%s\n' x86_64 ;;
        AArch64) printf '%s\n' aarch64 ;;
        *) printf 'Unsupported ELF architecture in %s\n' "$1" >&2; return 1 ;;
    esac
}

platform=$(uname -s)
host_arch=$(uname -m)
if [ "$host_arch" = arm64 ]; then host_arch=aarch64; fi
target_arch=$host_arch
version_command=("$runtime")
build_info_args=(--desktop "$desktop" --runtime "$runtime")
if "$candidate"; then
    build_info_args+=(--fixture)
else
    build_info_args+=(--evidence "$3")
fi
if [ "$platform" = Linux ]; then
    target_arch=$(architecture_of_elf "$runtime")
    if [ "$(architecture_of_elf "$desktop")" != "$target_arch" ]; then
        printf '%s\n' 'The Linux runtime and desktop must target the same architecture.' >&2
        exit 1
    fi
    if [ "$target_arch" != "$host_arch" ]; then
        : "${LNWJUD_PACKAGE_RUNTIME_RUNNER:?Choose an executable runner for the Linux target architecture}"
        test -x "$LNWJUD_PACKAGE_RUNTIME_RUNNER"
        version_command=("$LNWJUD_PACKAGE_RUNTIME_RUNNER" "$runtime")
        build_info_args+=(--runner "$LNWJUD_PACKAGE_RUNTIME_RUNNER")
    fi
elif [ "$platform" = Darwin ]; then
    target_arch=$(lipo -archs "$runtime")
    if [ "$target_arch" = arm64 ]; then target_arch=aarch64; fi
    desktop_arch=$(lipo -archs "$desktop")
    if [ "$desktop_arch" = arm64 ]; then desktop_arch=aarch64; fi
    if [ "$target_arch" != "$desktop_arch" ]; then
        printf '%s\n' 'The macOS runtime and desktop must target the same architecture.' >&2
        exit 1
    fi
else
    printf '%s\n' 'Build this package on Linux or macOS.' >&2
    exit 1
fi
if ! [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || [ "$("${version_command[@]}" --version)" != "lnwjud-runtime $version" ]; then
    printf '%s\n' 'The package and native runtime must have the same release version.' >&2
    exit 1
fi
build_info=$(node "$project/scripts/verify-native-desktop-package.mjs" "${build_info_args[@]}")
provider=$(bash "$project/scripts/build-native-desktop-helper.sh" "$target_arch")
mkdir -p "$4"
output=$(cd "$4" && pwd -P)
if "$candidate" && [ -n "$(ls -A "$output")" ]; then
    printf '%s\n' 'Candidate output directory must be empty.' >&2
    exit 1
fi

case "$target_arch" in
    x86_64) architecture=x64; deb_architecture=amd64 ;;
    aarch64) architecture=arm64; deb_architecture=arm64 ;;
    *) printf '%s\n' 'This processor architecture is unsupported.' >&2; exit 1 ;;
esac

work=$(mktemp -d "${TMPDIR:-/tmp}/lnwjud-package-XXXXXXXX")
macos_keychain=
cleanup() {
    if [ -n "$macos_keychain" ]; then
        security delete-keychain "$macos_keychain" >/dev/null 2>&1 || true
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
install_licenses() {
    mkdir -p "$1"
    install -m 0644 "$project/LICENSE" "$1/LICENSE-lnwjud.txt"
    install -m 0644 "$project/apps/desktop/src/renderer/fonts/prompt/OFL.txt" "$1/LICENSE-Prompt.txt"
}

install_stdio_launcher() {
    cat > "$1" <<EOF
#!/bin/sh
directory=\$(CDPATH='' cd -- "\$(dirname -- "\$0")" && pwd -P)
exec "\$directory/$2" --mcp-stdio "\$@"
EOF
    chmod 0755 "$1"
}

create_macos_dmg() {
    local source_dir="$1"
    local volume_name="$2"
    local target_dmg="$3"
    local log_file="$work/hdiutil-create.log"
    local attempt=1
    while [ "$attempt" -le 5 ]; do
        rm -f "$target_dmg" "$log_file"
        if hdiutil create -srcfolder "$source_dir" -volname "$volume_name" -format UDZO "$target_dmg" >"$log_file" 2>&1; then
            cat "$log_file"
            rm -f "$log_file"
            return 0
        fi
        cat "$log_file" >&2
        if ! grep -qi 'Resource busy' "$log_file" || [ "$attempt" -eq 5 ]; then
            rm -f "$log_file"
            return 1
        fi
        printf 'hdiutil create hit transient Resource busy (attempt %s/5); retrying...\n' "$attempt" >&2
        sleep $((attempt * 2))
        attempt=$((attempt + 1))
    done
    return 1
}

case "$platform" in
    Linux)
        test "$(architecture_of_elf "$provider")" = "$target_arch"
        glibc_version=$(LC_ALL=C readelf --version-info -- "$runtime" "$desktop" "$provider" | \
            sed -n 's/.*Name: GLIBC_\([0-9][0-9.]*\) .*/\1/p' | sort -V | tail -n 1)
        libc_dependency=libc6
        if [ -n "$glibc_version" ]; then libc_dependency="libc6 (>= $glibc_version)"; fi
        package="$work/deb"
        mkdir -p "$package/DEBIAN" "$package/opt/lnwjud" "$package/usr/bin" \
            "$package/usr/share/applications" "$package/usr/share/icons/hicolor/256x256/apps"
        install -m 0755 "$runtime" "$package/opt/lnwjud/lnwjud-runtime"
        install -m 0755 "$desktop" "$package/opt/lnwjud/lnwjud"
        install -m 0755 "$provider" "$package/opt/lnwjud/lnwjud-linux-host"
        sha256sum "$package/opt/lnwjud/lnwjud-linux-host" | awk '{print $1}' > "$package/opt/lnwjud/lnwjud-linux-host.sha256"
        chmod 0755 "$package/opt/lnwjud"
        chmod 0644 "$package/opt/lnwjud/lnwjud-linux-host.sha256"
        printf '%s\n' "$build_info" > "$package/opt/lnwjud/lnwjud-build.json"
        install -m 0644 "$project/apps/desktop/build/icons/256x256.png" "$package/usr/share/icons/hicolor/256x256/apps/lnwjud.png"
        ln -s /opt/lnwjud/lnwjud "$package/usr/bin/lnwjud"
        ln -s /opt/lnwjud/lnwjud-runtime "$package/usr/bin/lnwjud-runtime"
        install_stdio_launcher "$package/opt/lnwjud/lnwjud-mcp-stdio" lnwjud-runtime
        ln -s /opt/lnwjud/lnwjud-mcp-stdio "$package/usr/bin/lnwjud-mcp-stdio"
        install_licenses "$package/usr/share/doc/lnwjud"
        cat > "$package/DEBIAN/control" <<EOF
Package: lnwjud
Version: $version
Architecture: $deb_architecture
Section: devel
Priority: optional
Maintainer: Adisorn <engasnm111@users.noreply.github.com>
Depends: $libc_dependency, libwebkit2gtk-4.1-0, libgtk-3-0t64 | libgtk-3-0, libayatana-appindicator3-1 | libappindicator3-1
Description: lnwjud desktop agent and local MCP host
EOF
        cat > "$package/usr/share/applications/lnwjud.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=lnwjud
Exec=lnwjud
Icon=lnwjud
Categories=Development;
Terminal=false
EOF
        dpkg-deb --root-owner-group --build "$package" "$output/lnwjud-$version-$architecture$suffix.deb"
        (cd "$output" && sha256sum "lnwjud-$version-$architecture$suffix.deb" > SHA256SUMS)
        if [ -n "${LNWJUD_APPIMAGETOOL:-}" ] || [ -n "${LNWJUD_APPIMAGE_RUNTIME:-}" ]; then
            : "${LNWJUD_APPIMAGETOOL:?Choose the verified appimagetool executable}"
            : "${LNWJUD_APPIMAGE_RUNTIME:?Choose the verified AppImage runtime for this architecture}"
            test -x "$LNWJUD_APPIMAGETOOL"
            test -f "$LNWJUD_APPIMAGE_RUNTIME"
            if [ "$(architecture_of_elf "$LNWJUD_APPIMAGE_RUNTIME")" != "$target_arch" ]; then
                printf '%s\n' 'The AppImage runtime must target the package architecture.' >&2
                exit 1
            fi
            appdir="$work/lnwjud.AppDir"
            mkdir -p "$appdir/usr/bin" "$appdir/usr/share/licenses/lnwjud"
            chmod 0755 "$appdir/usr/bin"
            install -m 0755 "$runtime" "$appdir/usr/bin/lnwjud-runtime"
            install -m 0755 "$desktop" "$appdir/usr/bin/lnwjud"
            install -m 0755 "$package/opt/lnwjud/lnwjud-linux-host" "$appdir/usr/bin/lnwjud-linux-host"
            install -m 0644 "$package/opt/lnwjud/lnwjud-linux-host.sha256" "$appdir/usr/bin/lnwjud-linux-host.sha256"
            printf '%s\n' "$build_info" > "$appdir/usr/bin/lnwjud-build.json"
            install_licenses "$appdir/usr/share/licenses/lnwjud"
            install -m 0644 "$package/usr/share/applications/lnwjud.desktop" "$appdir/lnwjud.desktop"
            install -m 0644 "$package/usr/share/icons/hicolor/256x256/apps/lnwjud.png" "$appdir/lnwjud.png"
            install_stdio_launcher "$appdir/lnwjud-mcp-stdio" usr/bin/lnwjud-runtime
            cat > "$appdir/AppRun" <<'EOF'
#!/bin/sh
directory=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
if [ "${1:-}" = --mcp-stdio ]; then
    exec "$directory/usr/bin/lnwjud-runtime" "$@"
fi
exec "$directory/usr/bin/lnwjud" "$@"
EOF
            chmod 0755 "$appdir/AppRun"
            package_name="lnwjud-$version-$architecture$suffix.AppImage"
            ARCH="$target_arch" APPIMAGE_EXTRACT_AND_RUN=1 "$LNWJUD_APPIMAGETOOL" \
                --runtime-file "$LNWJUD_APPIMAGE_RUNTIME" "$appdir" "$output/$package_name"
            (cd "$output" && sha256sum "$package_name" >> SHA256SUMS)
        fi
        ;;
    Darwin)
        # DMG must contain the app bundle as a directory, not its bare Contents.
        app="$work/dmg-root/lnwjud.app"
        bundle="$app/Contents"
        mkdir -p "$bundle/MacOS" "$bundle/Resources"
        chmod 0755 "$bundle" "$bundle/MacOS" "$bundle/Resources"
        install -m 0755 "$runtime" "$bundle/MacOS/lnwjud-runtime"
        install -m 0755 "$desktop" "$bundle/MacOS/lnwjud"
        test "$(lipo -archs "$provider")" = "$(lipo -archs "$runtime")"
        install -m 0755 "$provider" "$bundle/MacOS/lnwjud-macos-host"
        printf '%s\n' "$build_info" > "$bundle/Resources/lnwjud-build.json"
        install_stdio_launcher "$bundle/Resources/lnwjud-mcp-stdio" ../MacOS/lnwjud-runtime
        install_licenses "$bundle/Resources"
        icon_src="$project/apps/desktop/build/icon-1024.png"
        test -f "$icon_src"
        iconset="$work/AppIcon.iconset"
        mkdir -p "$iconset"
        sips -z 16 16     "$icon_src" --out "$iconset/icon_16x16.png" >/dev/null
        sips -z 32 32     "$icon_src" --out "$iconset/icon_16x16@2x.png" >/dev/null
        sips -z 32 32     "$icon_src" --out "$iconset/icon_32x32.png" >/dev/null
        sips -z 64 64     "$icon_src" --out "$iconset/icon_32x32@2x.png" >/dev/null
        sips -z 128 128   "$icon_src" --out "$iconset/icon_128x128.png" >/dev/null
        sips -z 256 256   "$icon_src" --out "$iconset/icon_128x128@2x.png" >/dev/null
        sips -z 256 256   "$icon_src" --out "$iconset/icon_256x256.png" >/dev/null
        sips -z 512 512   "$icon_src" --out "$iconset/icon_256x256@2x.png" >/dev/null
        sips -z 512 512   "$icon_src" --out "$iconset/icon_512x512.png" >/dev/null
        sips -z 1024 1024 "$icon_src" --out "$iconset/icon_512x512@2x.png" >/dev/null
        iconutil -c icns "$iconset" -o "$bundle/Resources/AppIcon.icns"
        cat > "$bundle/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.lnwjud.desktop</string>
<key>CFBundleName</key><string>lnwjud</string>
<key>CFBundleDisplayName</key><string>lnwjud</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleExecutable</key><string>lnwjud</string>
<key>CFBundleIconFile</key><string>AppIcon</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>LSMinimumSystemVersion</key><string>13.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSDesktopFolderUsageDescription</key><string>lnwjud reads and modifies files only inside authorized workspaces.</string>
<key>NSDocumentsFolderUsageDescription</key><string>lnwjud reads and modifies files only inside authorized workspaces.</string>
<key>NSDownloadsFolderUsageDescription</key><string>lnwjud reads and modifies files only inside authorized workspaces.</string>
<key>NSLocalNetworkUsageDescription</key><string>lnwjud hosts a loopback MCP server for local agent clients.</string>
</dict></plist>
EOF
        plutil -lint "$bundle/Info.plist"
        signing_mode=ad-hoc
        notarized=false
        if [ -n "${MACOS_CSC_LINK:-}" ] || [ -n "${MACOS_CSC_KEY_PASSWORD:-}" ]; then
            if [ -z "${MACOS_CSC_LINK:-}" ] || [ -z "${MACOS_CSC_KEY_PASSWORD:-}" ]; then
                printf '%s\n' 'macOS Developer ID signing requires both MACOS_CSC_LINK and MACOS_CSC_KEY_PASSWORD.' >&2
                exit 1
            fi
            p12_file="$work/signing.p12"
            if [ -f "$MACOS_CSC_LINK" ]; then
                cp "$MACOS_CSC_LINK" "$p12_file"
            else
                node -e 'const raw=process.env.MACOS_CSC_LINK.replace(/^data:[^;]+;base64,/,"").trim(); require("node:fs").writeFileSync(process.argv[1], Buffer.from(raw, "base64"));' "$p12_file"
            fi
            keychain_password=$(node -e 'process.stdout.write(require("node:crypto").randomBytes(24).toString("hex"))')
            macos_keychain="$work/lnwjud-signing.keychain-db"
            security create-keychain -p "$keychain_password" "$macos_keychain"
            security set-keychain-settings -lut 21600 "$macos_keychain"
            security unlock-keychain -p "$keychain_password" "$macos_keychain"
            security import "$p12_file" -k "$macos_keychain" -P "$MACOS_CSC_KEY_PASSWORD" -T /usr/bin/codesign
            security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$keychain_password" "$macos_keychain" >/dev/null
            signing_identity=$(security find-identity -v -p codesigning "$macos_keychain" | sed -En 's/^[[:space:]]*[0-9]+\)[[:space:]]+([0-9A-F]{40})[[:space:]]+"Developer ID Application:.*/\1/p' | head -n 1)
            if [ -z "$signing_identity" ]; then
                printf '%s\n' 'MACOS_CSC_LINK does not contain a Developer ID Application certificate.' >&2
                exit 1
            fi
            codesign --force --options runtime --timestamp --keychain "$macos_keychain" --sign "$signing_identity" "$bundle/MacOS/lnwjud-macos-host"
            shasum -a 256 "$bundle/MacOS/lnwjud-macos-host" | awk '{print $1}' > "$bundle/Resources/lnwjud-macos-host.sha256"
            chmod 0644 "$bundle/Resources/lnwjud-macos-host.sha256"
            codesign --force --options runtime --timestamp --keychain "$macos_keychain" --sign "$signing_identity" "$bundle/MacOS/lnwjud-runtime"
            codesign --force --options runtime --timestamp --keychain "$macos_keychain" --sign "$signing_identity" "$app"
            signing_mode=developer-id
        else
            if [ "${LNWJUD_REQUIRE_CODESIGN:-0}" = 1 ]; then
                printf '%s\n' 'LNWJUD_REQUIRE_CODESIGN=1 requires MACOS_CSC_LINK and MACOS_CSC_KEY_PASSWORD.' >&2
                exit 1
            fi
            codesign --force --options runtime --timestamp=none --sign - "$bundle/MacOS/lnwjud-macos-host"
            shasum -a 256 "$bundle/MacOS/lnwjud-macos-host" | awk '{print $1}' > "$bundle/Resources/lnwjud-macos-host.sha256"
            chmod 0644 "$bundle/Resources/lnwjud-macos-host.sha256"
            codesign --force --options runtime --timestamp=none --sign - "$bundle/MacOS/lnwjud-runtime"
            codesign --force --options runtime --timestamp=none --sign - "$app"
        fi
        codesign --verify --deep --strict "$app"
        dmg_path="$output/lnwjud-$version-$architecture$suffix.dmg"
        zip_path="$output/lnwjud-$version-$architecture$suffix.zip"
        create_macos_dmg "$work/dmg-root" lnwjud "$dmg_path"
        if [ "$signing_mode" = developer-id ]; then
            codesign --force --timestamp --keychain "$macos_keychain" --sign "$signing_identity" "$dmg_path"
            notary_args=()
            if [ -n "${APPLE_KEYCHAIN_PROFILE:-}" ]; then
                notary_args=(--keychain-profile "$APPLE_KEYCHAIN_PROFILE" --keychain "$macos_keychain")
            elif [ -n "${APPLE_API_KEY:-}" ] && [ -n "${APPLE_API_KEY_ID:-}" ] && [ -n "${APPLE_API_ISSUER:-}" ]; then
                api_key_file="$work/AuthKey.p8"
                if [ -f "$APPLE_API_KEY" ]; then cp "$APPLE_API_KEY" "$api_key_file"; else printf '%s\n' "$APPLE_API_KEY" > "$api_key_file"; fi
                notary_args=(--key "$api_key_file" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER")
            elif [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_APP_SPECIFIC_PASSWORD:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ]; then
                notary_args=(--apple-id "$APPLE_ID" --password "$APPLE_APP_SPECIFIC_PASSWORD" --team-id "$APPLE_TEAM_ID")
            fi
            if [ "${#notary_args[@]}" -gt 0 ]; then
                xcrun notarytool submit "$dmg_path" "${notary_args[@]}" --wait
                xcrun stapler staple "$app"
                xcrun stapler staple "$dmg_path"
                notarized=true
            elif [ "${LNWJUD_REQUIRE_NOTARIZATION:-0}" = 1 ]; then
                printf '%s\n' 'LNWJUD_REQUIRE_NOTARIZATION=1 requires Apple notarization credentials.' >&2
                exit 1
            fi
        fi
        ditto -c -k --keepParent "$app" "$zip_path"
        if [ -n "${LNWJUD_MACOS_SIGNING_RECEIPT:-}" ]; then
            if [ "$signing_mode" = developer-id ]; then
                printf '{"mode":"developer-id","verified":true,"notarized":%s}\n' "$notarized" > "$LNWJUD_MACOS_SIGNING_RECEIPT"
            else
                printf '{"mode":"ad-hoc","verified":true}\n' > "$LNWJUD_MACOS_SIGNING_RECEIPT"
            fi
        fi
        (cd "$output" && shasum -a 256 "lnwjud-$version-$architecture$suffix.zip" "lnwjud-$version-$architecture$suffix.dmg" > SHA256SUMS)
        ;;
esac
