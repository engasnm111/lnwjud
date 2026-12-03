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
trap 'rm -rf -- "$work"' EXIT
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

case "$platform" in
    Linux)
        glibc_version=$(LC_ALL=C readelf --version-info -- "$runtime" "$desktop" | \
            sed -n 's/.*Name: GLIBC_\([0-9][0-9.]*\) .*/\1/p' | sort -V | tail -n 1)
        libc_dependency=libc6
        if [ -n "$glibc_version" ]; then libc_dependency="libc6 (>= $glibc_version)"; fi
        package="$work/deb"
        mkdir -p "$package/DEBIAN" "$package/opt/lnwjud" "$package/usr/bin" \
            "$package/usr/share/applications" "$package/usr/share/icons/hicolor/256x256/apps"
        install -m 0755 "$runtime" "$package/opt/lnwjud/lnwjud-runtime"
        install -m 0755 "$desktop" "$package/opt/lnwjud/lnwjud"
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
            install -m 0755 "$runtime" "$appdir/usr/bin/lnwjud-runtime"
            install -m 0755 "$desktop" "$appdir/usr/bin/lnwjud"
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
        install -m 0755 "$runtime" "$bundle/MacOS/lnwjud-runtime"
        install -m 0755 "$desktop" "$bundle/MacOS/lnwjud"
        printf '%s\n' "$build_info" > "$bundle/Resources/lnwjud-build.json"
        install_stdio_launcher "$bundle/Resources/lnwjud-mcp-stdio" ../MacOS/lnwjud-runtime
        install_licenses "$bundle/Resources"
        cat > "$bundle/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.lnwjud.desktop</string>
<key>CFBundleName</key><string>lnwjud</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleExecutable</key><string>lnwjud</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
EOF
        plutil -lint "$bundle/Info.plist"
        codesign --force --options runtime --timestamp=none --sign - "$bundle/MacOS/lnwjud-runtime"
        codesign --force --options runtime --timestamp=none --sign - "$app"
        codesign --verify --deep --strict "$app"
        ditto -c -k --keepParent "$app" "$output/lnwjud-$version-$architecture$suffix.zip"
        hdiutil create -srcfolder "$work/dmg-root" -volname lnwjud -format UDZO "$output/lnwjud-$version-$architecture$suffix.dmg"
        (cd "$output" && shasum -a 256 "lnwjud-$version-$architecture$suffix.zip" "lnwjud-$version-$architecture$suffix.dmg" > SHA256SUMS)
        ;;
esac
