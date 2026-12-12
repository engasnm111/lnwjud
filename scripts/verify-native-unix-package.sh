#!/usr/bin/env bash
# Exercise the actual native candidate packages on their owning OS. Never
# publish these files or treat the receipt as full release parity.
set -euo pipefail
production=false
parity_json=
if [ "$#" -eq 5 ] && [ "$1" = --production ]; then
    production=true
    parity_json=$(cd "$(dirname "$4")" && printf '%s/%s' "$(pwd -P)" "$(basename "$4")")
    shift
    set -- "$1" "$2" "$4"
elif [ "$#" -ne 3 ]; then
    printf '%s\n' 'Usage: verify-native-unix-package.sh <runtime> <desktop> <evidence directory>' \
        '   or: verify-native-unix-package.sh --production <runtime> <desktop> <parity json> <evidence directory>' >&2
    exit 2
fi
project=$(cd "$(dirname "$0")/.." && pwd -P)
runtime=$(cd "$(dirname "$1")" && printf '%s/%s' "$(pwd -P)" "$(basename "$1")")
desktop=$(cd "$(dirname "$2")" && printf '%s/%s' "$(pwd -P)" "$(basename "$2")")
mkdir -p "$3"
evidence=$(cd "$3" && pwd -P)
version=$(node -p 'require(process.argv[1]).version' "$project/package.json")
candidate_evidence_args=()
if "$production"; then
    test -f "$parity_json"
    candidate_evidence_args=(--evidence "$parity_json")
fi
case "$(uname -m)" in
    x86_64) arch=x64; debarch=amd64 ;;
    arm64|aarch64) arch=arm64; debarch=arm64 ;;
    *) printf '%s\n' 'Unsupported fixture architecture.' >&2; exit 1 ;;
esac
work=$(mktemp -d)
mounted=false
installed_deb=false
installed_candidate=false
installed_legacy_predecessor=false
cleanup() {
    if "$installed_deb"; then sudo dpkg --remove lnwjud || return 1; fi
    if "$mounted"; then
        hdiutil detach "$work/mount" || return 1
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir "$work/packages" "$work/extracted"

verify_desktop_helper() {
    node --input-type=module - "$1" "$2" <<'EOF'
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {lstatSync, readFileSync} from 'node:fs';
const [helper, manifest] = process.argv.slice(2);
for (const path of [helper, manifest]) {
    const stat = lstatSync(path);
    assert(stat.isFile() && !(stat.mode & 0o6022));
}
const expected = readFileSync(manifest, 'utf8');
const actual = createHash('sha256').update(readFileSync(helper)).digest('hex');
assert.equal(expected, actual + '\n');
const id = 'packaged-window-status';
const input = JSON.stringify({id, operation: 'window', input: {operation: 'status'}}) + '\n';
const probe = spawnSync(helper, [], {input, encoding: 'utf8', timeout: 15000, maxBuffer: 65536});
assert.equal(probe.status, 0);
const reply = JSON.parse(probe.stdout);
assert.equal(reply.id, id);
assert.equal(reply.ok, true);
assert.equal(typeof reply.value.available, 'boolean');
EOF
}

fetch_legacy_package() {
    local name=$1
    local release="$work/legacy-release.json"
    gh api repos/engasnm111/lnwjud/releases/tags/v5.9.7 > "$release"
    gh release download v5.9.7 --repo engasnm111/lnwjud --pattern "$name" --dir "$work"
    node --input-type=module - "$release" "$work/$name" "$evidence/legacy-package.json" <<'EOF'
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {createReadStream} from 'node:fs';
import {lstat,readFile,writeFile} from 'node:fs/promises';
import {basename} from 'node:path';
import process from 'node:process';
const [metadata,file,evidence]=process.argv.slice(2);
const release=JSON.parse(await readFile(metadata,'utf8'));
const name=basename(file);
assert.equal(release.tag_name,'v5.9.7');
assert.equal(release.draft,false);
assert.equal(release.prerelease,false);
const matches=release.assets.filter(asset=>asset.name===name);
assert.equal(matches.length,1);
const asset=matches[0];
assert.equal(asset.state,'uploaded');
assert.equal(asset.browser_download_url,`https://github.com/engasnm111/lnwjud/releases/download/v5.9.7/${name}`);
assert.match(asset.digest,/^sha256:[a-f0-9]{64}$/);
const info=await lstat(file);
assert.ok(info.isFile()&&info.size>0);
assert.equal(info.size,asset.size);
const hash=createHash('sha256');
for await(const chunk of createReadStream(file))hash.update(chunk);
const sha256=hash.digest('hex');
assert.equal(asset.digest,`sha256:${sha256}`);
await writeFile(evidence,JSON.stringify({version:'5.9.7',name,sha256,bytes:info.size},null,2)+'\n',{flag:'wx'});
EOF
}
if [ "$(uname -s)" = Linux ]; then
    bash "$project/scripts/prepare-native-appimage-tools.sh" "$work/appimage-tools"
    export LNWJUD_APPIMAGETOOL="$work/appimage-tools/appimagetool"
    export LNWJUD_APPIMAGE_RUNTIME="$work/appimage-tools/runtime"
fi
if "$production"; then
    if [ "$(uname -s)" = Darwin ]; then
        export LNWJUD_MACOS_SIGNING_RECEIPT="$evidence/macos-signing.json"
    fi
    bash "$project/scripts/build-native-unix-package.sh" "$runtime" "$desktop" "$parity_json" "$work/packages"
    base="lnwjud-$version-$arch"
else
    bash "$project/scripts/build-native-unix-package.sh" --fixture "$runtime" "$desktop" "$work/packages"
    base="lnwjud-$version-$arch-candidate"
fi
case "$(uname -s)" in
    Linux)
        (cd "$work/packages" && sha256sum -c SHA256SUMS)
        package="$work/packages/$base.deb"
        test "$(dpkg-deb -f "$package" Package)" = lnwjud
        test "$(dpkg-deb -f "$package" Version)" = "$version"
        test "$(dpkg-deb -f "$package" Architecture)" = "$debarch"
        dpkg-deb -x "$package" "$work/extracted"
        install="$work/extracted/opt/lnwjud"
        cmp "$runtime" "$install/lnwjud-runtime"
        cmp "$desktop" "$install/lnwjud"
        verify_desktop_helper "$install/lnwjud-linux-host" "$install/lnwjud-linux-host.sha256"
        test "$(readlink "$work/extracted/usr/bin/lnwjud")" = /opt/lnwjud/lnwjud
        test "$(readlink "$work/extracted/usr/bin/lnwjud-runtime")" = /opt/lnwjud/lnwjud-runtime
        test "$(readlink "$work/extracted/usr/bin/lnwjud-mcp-stdio")" = /opt/lnwjud/lnwjud-mcp-stdio
        test "$("$install/lnwjud-mcp-stdio" --version)" = "lnwjud-runtime $version"
        test -s "$work/extracted/usr/share/doc/lnwjud/LICENSE-lnwjud.txt"
        dbus-run-session -- xvfb-run -a node "$project/scripts/verify-native-desktop-candidate.mjs" \
            --desktop "$install/lnwjud" --runtime "$install/lnwjud-runtime" \
            "${candidate_evidence_args[@]}" \
            --output "$evidence/packaged-desktop.json"
        # Only a disposable hosted runner may modify the system package database.
        if [ "${GITHUB_ACTIONS:-}" = true ] && [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ]; then
            if dpkg-query -W lnwjud >/dev/null 2>&1 || [ -e /opt/lnwjud ] || [ -L /opt/lnwjud ]; then
                printf '%s\n' 'Refusing to replace an existing lnwjud installation.' >&2
                exit 1
            fi
            installed_deb=true
            sudo dpkg --install "$package"
            test "$(dpkg-query -W -f='${Status}' lnwjud)" = 'install ok installed'
            test "$(dpkg-query -W -f='${Version}' lnwjud)" = "$version"
            cmp "$runtime" /opt/lnwjud/lnwjud-runtime
            cmp "$desktop" /opt/lnwjud/lnwjud
            test "$(/usr/bin/lnwjud-mcp-stdio --version)" = "lnwjud-runtime $version"
            dbus-run-session -- xvfb-run -a node "$project/scripts/verify-native-desktop-candidate.mjs" \
                --desktop /opt/lnwjud/lnwjud --runtime /opt/lnwjud/lnwjud-runtime \
                "${candidate_evidence_args[@]}" \
                --output "$evidence/system-installed-desktop.json"
            node "$project/scripts/verify-native-legacy-profiles.mjs" /opt/lnwjud/lnwjud-runtime v5.9.7
            sudo dpkg --remove lnwjud
            installed_deb=false
            test ! -e /usr/bin/lnwjud
            test ! -e /usr/bin/lnwjud-runtime
            installed_candidate=true

            predecessor_name="lnwjud-5.9.7-$arch.deb"
            fetch_legacy_package "$predecessor_name"
            predecessor="$work/$predecessor_name"
            test "$(dpkg-deb -f "$predecessor" Package)" = lnwjud
            test "$(dpkg-deb -f "$predecessor" Version)" = 5.9.7
            test "$(dpkg-deb -f "$predecessor" Architecture)" = "$debarch"
            installed_deb=true
            sudo apt-get install --no-install-recommends --yes "$predecessor"
            test "$(dpkg-query -W -f='${Status} ${Version}' lnwjud)" = 'install ok installed 5.9.7'
            predecessor_entry=$(readlink -f /usr/bin/lnwjud)
            test -x "$predecessor_entry"
            sha256sum -- "$predecessor_entry" > "$work/legacy-desktop.sha256"
            sudo dpkg --install "$package"
            test "$(dpkg-query -W -f='${Status} ${Version}' lnwjud)" = "install ok installed $version"
            test "$(/usr/bin/lnwjud-mcp-stdio --version)" = "lnwjud-runtime $version"
            dbus-run-session -- xvfb-run -a node "$project/scripts/verify-native-desktop-candidate.mjs" \
                --desktop /opt/lnwjud/lnwjud --runtime /opt/lnwjud/lnwjud-runtime \
                "${candidate_evidence_args[@]}" \
                --output "$evidence/system-upgraded-desktop.json"
            sudo dpkg --install "$predecessor"
            test "$(dpkg-query -W -f='${Status} ${Version}' lnwjud)" = 'install ok installed 5.9.7'
            test "$(readlink -f /usr/bin/lnwjud)" = "$predecessor_entry"
            sha256sum -c "$work/legacy-desktop.sha256"
            installed_legacy_predecessor=true
            sudo dpkg --remove lnwjud
            installed_deb=false
            test ! -e /usr/bin/lnwjud
            test ! -e /usr/bin/lnwjud-runtime
        fi
        image="$work/packages/$base.AppImage"
        test -x "$image"
        mkdir "$work/appimage"
        (cd "$work/appimage" && "$image" --appimage-extract >/dev/null)
        appdir="$work/appimage/squashfs-root"
        cmp "$runtime" "$appdir/usr/bin/lnwjud-runtime"
        cmp "$desktop" "$appdir/usr/bin/lnwjud"
        verify_desktop_helper "$appdir/usr/bin/lnwjud-linux-host" "$appdir/usr/bin/lnwjud-linux-host.sha256"
        test -s "$appdir/usr/share/licenses/lnwjud/LICENSE-lnwjud.txt"
        test "$(APPIMAGE_EXTRACT_AND_RUN=1 "$image" --mcp-stdio --version)" = "lnwjud-runtime $version"
        APPIMAGE_EXTRACT_AND_RUN=1 dbus-run-session -- xvfb-run -a node "$project/scripts/verify-native-desktop-candidate.mjs" \
            --desktop "$image" --runtime "$appdir/usr/bin/lnwjud-runtime" \
            --output "$evidence/appimage-launch.json"
        ;;
    Darwin)
        (cd "$work/packages" && shasum -a 256 -c SHA256SUMS)
        ditto -x -k "$work/packages/$base.zip" "$work/extracted"
        app="$work/extracted/lnwjud.app"
        test -d "$app/Contents/MacOS"
        test -s "$app/Contents/Resources/AppIcon.icns"
        plutil -lint "$app/Contents/Info.plist"
        test "$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")" = "$version"
        test "$(plutil -extract CFBundleIconFile raw "$app/Contents/Info.plist")" = AppIcon
        codesign --verify --deep --strict "$app"
        codesign -dv "$app" 2>&1 | grep -Eq 'flags=[^ ]*\([^)]*runtime[^)]*\)'
        codesign -dv "$app/Contents/MacOS/lnwjud-runtime" 2>&1 | grep -Eq 'flags=[^ ]*\([^)]*runtime[^)]*\)'
        codesign -dv "$app/Contents/MacOS/lnwjud-macos-host" 2>&1 | grep -Eq 'flags=[^ ]*\([^)]*runtime[^)]*\)'
        verify_desktop_helper "$app/Contents/MacOS/lnwjud-macos-host" "$app/Contents/Resources/lnwjud-macos-host.sha256"
        test "$("$app/Contents/Resources/lnwjud-mcp-stdio" --version)" = "lnwjud-runtime $version"
        test -s "$app/Contents/Resources/LICENSE-lnwjud.txt"
        mkdir "$work/mount"
        hdiutil attach -readonly -nobrowse -mountpoint "$work/mount" "$work/packages/$base.dmg"
        mounted=true
        mountedApp="$work/mount/lnwjud.app"
        codesign --verify --deep --strict "$mountedApp"
        cmp "$app/Contents/Info.plist" "$mountedApp/Contents/Info.plist"
        cmp "$app/Contents/MacOS/lnwjud" "$mountedApp/Contents/MacOS/lnwjud"
        cmp "$app/Contents/MacOS/lnwjud-runtime" "$mountedApp/Contents/MacOS/lnwjud-runtime"
        cmp "$app/Contents/MacOS/lnwjud-macos-host" "$mountedApp/Contents/MacOS/lnwjud-macos-host"
        cmp "$app/Contents/Resources/lnwjud-macos-host.sha256" "$mountedApp/Contents/Resources/lnwjud-macos-host.sha256"
        mkdir "$work/Applications"
        installedApp="$work/Applications/lnwjud.app"
        if [ "${GITHUB_ACTIONS:-}" = true ] && [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ]; then
            hdiutil detach "$work/mount"
            mounted=false
            predecessor_name="lnwjud-5.9.7-$arch.dmg"
            fetch_legacy_package "$predecessor_name"
            hdiutil attach -readonly -nobrowse -mountpoint "$work/mount" "$work/$predecessor_name"
            mounted=true
            ditto "$work/mount/lnwjud.app" "$installedApp"
            codesign --verify --deep --strict "$installedApp"
            test "$(plutil -extract CFBundleShortVersionString raw "$installedApp/Contents/Info.plist")" = 5.9.7
            shasum -a 256 "$installedApp/Contents/MacOS/lnwjud" > "$work/legacy-desktop.sha256"
            hdiutil detach "$work/mount"
            mounted=false
            mkdir "$work/previous-application"
            mv "$installedApp" "$work/previous-application/lnwjud.app"
            hdiutil attach -readonly -nobrowse -mountpoint "$work/mount" "$work/packages/$base.dmg"
            mounted=true
        fi
        ditto "$mountedApp" "$installedApp"
        codesign --verify --deep --strict "$installedApp"
        cmp "$mountedApp/Contents/MacOS/lnwjud" "$installedApp/Contents/MacOS/lnwjud"
        cmp "$mountedApp/Contents/MacOS/lnwjud-runtime" "$installedApp/Contents/MacOS/lnwjud-runtime"
        hdiutil detach "$work/mount"
        mounted=false
        # Signing may change the executable byte hashes. Probe the signed
        # executable from the archive, not the pre-signing input binaries.
        node "$project/scripts/verify-native-desktop-candidate.mjs" \
            --desktop "$app/Contents/MacOS/lnwjud" --runtime "$app/Contents/MacOS/lnwjud-runtime" \
            --output "$evidence/packaged-desktop.json"
        node "$project/scripts/verify-native-desktop-candidate.mjs" \
            --desktop "$installedApp/Contents/MacOS/lnwjud" --runtime "$installedApp/Contents/MacOS/lnwjud-runtime" \
            --output "$evidence/system-installed-desktop.json"
        node "$project/scripts/verify-native-legacy-profiles.mjs" "$installedApp/Contents/MacOS/lnwjud-runtime" v5.9.7
        if [ -d "$work/previous-application/lnwjud.app" ]; then
            mkdir "$work/candidate-application"
            mv "$installedApp" "$work/candidate-application/lnwjud.app"
            mv "$work/previous-application/lnwjud.app" "$installedApp"
            codesign --verify --deep --strict "$installedApp"
            test "$(plutil -extract CFBundleShortVersionString raw "$installedApp/Contents/Info.plist")" = 5.9.7
            shasum -a 256 -c "$work/legacy-desktop.sha256"
            installed_legacy_predecessor=true
        fi
        installed_candidate=true
        ;;
    *) printf '%s\n' 'Unix package exercise requires Linux or macOS.' >&2; exit 1 ;;
esac
# Reuse the actual startup receipt and bind each candidate package to its hash.
# Linux exercises the DEB and the actual pinned-runtime AppImage launcher.
node --input-type=module - "$work/packages" "$evidence" "$installed_candidate" "$installed_legacy_predecessor" "$production" "$parity_json" <<'EOF'
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {createReadStream} from 'node:fs';
import {readFile,readdir,stat,writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import process from 'node:process';
const [packages,evidence,installed,legacyRestored,productionFlag,parityPath]=process.argv.slice(2);
const production=productionFlag==='true';
const parity=production&&parityPath?JSON.parse(await readFile(parityPath,'utf8')):undefined;
const launch=JSON.parse(await readFile(join(evidence,'packaged-desktop.json'),'utf8'));
assert.equal(launch.rendererStarted,true);
if(process.platform==='darwin'){
 assert.equal(launch.build.releaseReady,production);
 if(production){
  assert.equal(parity?.releaseParity,true);
  assert.equal(launch.build.version,parity.version);
  assert.equal(launch.build.rendererSha256,parity.rendererSha256);
 }
}else{
 assert.equal(launch.releaseParityVerified,production);
}
const installedChecks=[];
if(installed==='true'){
 const receipt=JSON.parse(await readFile(join(evidence,'system-installed-desktop.json'),'utf8'));
 assert.equal(receipt.rendererStarted,true);
 if(process.platform==='darwin'){
  assert.equal(receipt.build.releaseReady,production);
  if(production){
   assert.equal(receipt.build.version,parity.version);
   assert.equal(receipt.build.rendererSha256,parity.rendererSha256);
  }
 }else{
  assert.equal(receipt.releaseParityVerified,production);
 }
 assert.equal(receipt.sourceCommit,launch.sourceCommit);
 assert.equal(receipt.build.runtimeSha256,launch.build.runtimeSha256);
 assert.equal(receipt.build.desktopSha256,launch.build.desktopSha256);
 installedChecks.push(process.platform==='darwin'?'dmg-copied-install':'deb-system-install-remove','installed-legacy-profile-fixture');
}
const legacyPackage=legacyRestored==='true'
  ? JSON.parse(await readFile(join(evidence,'legacy-package.json'),'utf8'))
  : undefined;
if(legacyPackage)installedChecks.push('installed-predecessor-replacement','installed-predecessor-binary-restored');
if(legacyPackage&&process.platform==='linux'){
 const upgraded=JSON.parse(await readFile(join(evidence,'system-upgraded-desktop.json'),'utf8'));
 assert.equal(upgraded.rendererStarted,true);
 assert.equal(upgraded.sourceCommit,launch.sourceCommit);
 assert.equal(upgraded.build.desktopSha256,launch.build.desktopSha256);
 assert.equal(upgraded.build.runtimeSha256,launch.build.runtimeSha256);
}
const pattern=production?/^(?!.*-candidate\.).*\.(deb|dmg|zip|AppImage)$/: /-candidate\.(deb|dmg|zip|AppImage)$/;
const names=(await readdir(packages)).filter(name=>pattern.test(name)).sort();
assert.equal(names.length,2);
if(process.platform==='linux'){
 const image=JSON.parse(await readFile(join(evidence,'appimage-launch.json'),'utf8'));
 assert.equal(image.rendererStarted,true);
 assert.equal(image.build.releaseReady,production);
 assert.equal(image.build.rendererSha256,launch.build.rendererSha256);
 assert.equal(image.build.runtimeSha256,launch.build.runtimeSha256);
}
const artifacts=[];
for(const name of names){
 const path=join(packages,name);
 const hash=createHash('sha256');
 for await(const chunk of createReadStream(path)) hash.update(chunk);
 artifacts.push({name,bytes:(await stat(path)).size,sha256:hash.digest('hex')});
}
await writeFile(join(evidence,'unix-package.json'),JSON.stringify({
 schemaVersion:1,mode:production?'native-production-package':'native-package-fixture',releaseParity:production,
 sourceCommit:launch.sourceCommit,sourceDirty:launch.sourceDirty,platform:launch.platform,architecture:launch.architecture,
 artifacts,packagedBuild:launch.build,rendererStarted:true,legacyPackage,
 checks:[...(process.platform==='darwin'?['archive-launch','dmg-bundle','ad-hoc-signature','stdio-launcher']:['deb-layout','extracted-launch','binary-digests','stdio-launcher','appimage-extract','appimage-launch','appimage-stdio']),...installedChecks],
 notCovered:process.platform==='darwin'?['notarization','public-updater',...(!legacyPackage?['installed-predecessor-replacement']:[])]:[...(installed==='true'?[]:['system-install']),...(!legacyPackage?['installed-predecessor-replacement']:[]),'public-updater','appimage-fuse-mount'],
},null,2)+'\n',{flag:'wx'});
EOF

# Keep the exact packages that survived all native fixture assertions. These
# remain explicitly non-production candidates, not release-ready artifacts.
package_evidence="$evidence/package-assets"
mkdir -p "$package_evidence"
case "$(uname -s)" in
    Linux) extensions=(deb AppImage) ;;
    Darwin) extensions=(dmg zip) ;;
esac
for extension in "${extensions[@]}"; do
    source="$work/packages/$base.$extension"
    destination="$package_evidence/$base.$extension"
    test -f "$source" && test ! -e "$destination"
    cp "$source" "$destination"
    cmp "$source" "$destination"
done
