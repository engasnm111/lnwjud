# Windows packaging

## Rust Setup on Windows x64

The current v6.0.10 packaging contract uses `lnwjud.exe` for the Tauri desktop, `lnwjud-runtime.exe` for direct STDIO, and the verified Windows containment helper. The desktop embeds the original React renderer. Setup activates a versioned release under `native/releases/<release-id>` and points the Start menu shortcut to `desktop/lnwjud.exe`. On successful interactive Setup, Finish offers Run lnwjud checked by default and launches the active release using the interactive user context. Silent installers leave relaunch to the update worker. The existing `lnwjud-mcp-stdio.cmd` routes clients to the sibling Rust runtime. Setup checks the system WebView2 Runtime before it activates the release. [Microsoft WebView2 prerequisites](https://learn.microsoft.com/microsoft-edge/webview2/concepts/distribution)

Use the .NET 8.0.4xx SDK selected by the repository's `global.json` (minimum 8.0.426, latest patch within that feature band). Use the same SDK for native helper packaging and TypeScript containment preparation; a different SDK can produce a different helper digest and the installed service will correctly refuse it. Do not run overlapping preparation commands with different SDKs or weaken package identity checks.

Prepare a desktop directory containing `lnwjud.exe` and the three verified containment files under `resources/native-containment`. Build the helper with `scripts/build-windows-containment-helper.ps1`. Set `LNWJUD_CONTAINMENT_HELPER_SHA256`, `LNWJUD_CONTAINMENT_HELPER_BYTES`, `LNWJUD_CONTAINMENT_PIN_SHA256`, and `LNWJUD_CONTAINMENT_MANIFEST_SHA256` when compiling both Rust executables. The two executables must report identical pins. [Native packaging script](../../scripts/build-native-windows-setup.ps1)

### Verify with isolated profiles

Run `scripts/verify-native-windows-setup.ps1` with `-RuntimeExe`, `-DesktopDirectory`, and `-ExerciseDesktop`. Add `-CleanInstall` for a fresh profile or `-FlatLegacy` for the older layout. With neither switch, the verifier uses the slotted 5.9.7 layout. `-ExerciseRunningGuard` verifies that Setup refuses activation while an installation-owned MCP process is live. The verifier builds `lnwjud-native-fixture.exe` and uses a test registration and directories under `apps/desktop/dist/native-build`.

The Windows fixtures exercised the original React first launch, a clean profile, and upgrades from tagged 5.9.7 database migrations. Both upgrade fixtures kept the original database bytes, Manual tunnel paths, and working profile. Rollback restored prior Start menu and Desktop shortcuts, the MCP launcher, and the Windows registration. The fixture hashed the native desktop, renderer receipt, and runtime. A successful fixture establishes package and migration behavior for its exact binaries.

Interactive **Current User** Setup offers `LnwjudContainment` by default. Approve the separate administrator prompt to install or repair the machine service under `%ProgramFiles%\lnwjud-containment`. The app and its settings stay with the current user. Declining elevation keeps the app installed. Commands that require the service remain unavailable until a compatible service is running. To retry, run the same interactive Setup again. Silent per-user updates never request elevation.

**All Users** Setup under Program Files updates the shared service if present. Otherwise the app owns its own protected service. Uninstalling the app can remove only a service it owns. To retire a separately installed shared service, first check that other users no longer rely on it. Close managed jobs and run the matching verified Setup from an administrator console with `/S /remove-shared-containment`.

If the removal command returns 145, the service is gone but the directory still contains files or remains in use. Setup keeps the machine ownership record so that you can reinstall without deleting those files.

On the hosted Windows runner, `scripts/verify-native-windows-setup-service.ps1` checks the actual Setup, all three installed file pins, automatic startup, repeat installation, retained files and removal. The service-only operation must leave both desktop registration scopes untouched.
 Service history retains the evidence for released attempts and the original legacy ledger. Setup's 5.x cache cleanup verifies name, size, and SHA-256 against the official asset catalog before removing an eligible download. The installer retains user profiles, workspaces, manual paths, legacy rollback files, and unmatched downloads. The Rust runtime provisions tunnel dependencies in Auto mode when needed and stages verified updates independently of the app.

### Build the production installer

`package:windows` invokes the native builder for version 6 and newer. Supply `-RuntimeExe`, `-DesktopDirectory`, and `-ParityEvidence`. The native verifier checks the platform binary digests, the embedded renderer digest, the retained IPC methods, and the retained MCP catalog. It checks linked and standalone containment pins before invoking NSIS. Successful packaging writes `apps/desktop/dist/installers/lnwjud-Setup-6.0.10.exe` by default. The adjacent receipt records the setup hash and Authenticode result. Unsigned Windows community releases are supported: `NotSigned` is acceptable without production publisher credentials. A paid certificate is not a release prerequisite. The integrity and behavior gates are independent of Authenticode.

Production packaging remains gated on full native parity evidence. The user's installed acceptance and exact-commit CI artifacts gate publication. [Release process](RELEASE_PROCESS.md)

### Windows Portable

Version 6 uses a self-extracting native EXE, `lnwjud-Portable-<version>.exe`. Run it from a writable local folder. Desktop and its adjacent MCP launcher resolve the active profile under `lnwjud-portable/profiles`. On first launch, an existing native `lnwjud-portable/data` profile is copied into a verified generation and the original files are retained. Move the whole `lnwjud-portable` directory with its launcher when moving the application. WebView2 must already be installed. Protected service-dependent capabilities require an independently installed compatible service.

The native in-app Portable update uses the verified Portable asset for the next release. The worker waits for the original Desktop and MCP to shut down, extracts the verified candidate beside the launcher, and observes renderer readiness using a staged copy of the profile. It replaces the same outer EXE and selects the staged profile after that check. On failure before selection it can restore the previous verified launcher and reopen the unchanged profile. Production requires its own installed Portable update and rollback evidence.

`scripts/package-windows.ps1` builds Setup and Portable from the same exact production parity evidence. For a local development build, use the command below with `-PortableOnly` added. `scripts/verify-native-windows-portable.ps1` exercises the isolated extraction, payload identity, profile preservation, actual Desktop launch, a same-release relaunch while the app runs, the refusal of a not-yet-installed release while it runs, and rejection of unrelated directories or damaged release bytes. The fixture never authorizes public release.

### Build a normal local Setup before parity is complete

Use `-LocalDevelopment` to build the standard installer named `lnwjud-Setup-<version>.exe` with no Trial label, using the normal per-user/all-users installer flow. The receipt accurately records `mode: local-development`; this is a complete installer of the current development binaries, not certification that all retained features are implemented. The public release path requires exact parity evidence and records `mode: release`. Neither path requires a paid Windows signing certificate.

```powershell
powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File scripts/build-native-windows-setup.ps1 `
  -RuntimeExe native/runtime/target/release/lnwjud-runtime.exe `
  -DesktopDirectory apps/desktop/dist/native-build/tauri-desktop-payload `
  -OutputDirectory apps/desktop/dist/installers -LocalDevelopment
```

### Historical local trial packaging option

`scripts/build-native-windows-setup.ps1 -Trial` builds a normal per-user/all-users Setup from the same verified desktop payload and runtime, but records `mode: local-trial` and names the file `lnwjud-Setup-<version>-trial.exe`. The trial path uses the fixture build receipt check instead of release parity evidence; it is meant only for exercising installation, upgrade, rollback, and the desktop on this machine. It is not a publishable release, and release automation must not treat a `local-trial` receipt as parity evidence.

```powershell
powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File scripts/build-native-windows-setup.ps1 `
  -RuntimeExe native/runtime/target/release/lnwjud-runtime.exe `
  -DesktopDirectory apps/desktop/dist/native-build/tauri-desktop-payload `
  -OutputDirectory apps/desktop/dist/installers -Trial
```


## Published 5.x Electron packaging

**v5.9.0 acceptance:** Local packaging does not publish a release or prove the
automatic updater. The current source keeps automatic updates unavailable
until the native authority, enrolled package trust, work admission, independent
health checks, and trusted application/data rollback are implemented and pass
signed acceptance. The requested user flow confirms the exact target version
once, waits for active work, stops the enrolled Tunnel, installs without more
installer clicks, and relaunches. `latest.yml` and `portable.yml` identify
separate Windows package streams; they do not establish update authority or
acceptance. A fresh final-source installer/service matrix and real signed
updater tests are required before release. Earlier installed candidates and
checks are recorded in the [acceptance ledger](../codebase/2026-10-20-v5.9.0-issues-213-217-acceptance.md).

The lnwjud desktop package is built with Electron and packaged for **Windows 10/11 x64** as both an NSIS installer and a single-file portable executable. The graphical Electron application carries its own Electron runtime; a separate system Node installation is not required merely to open the dashboard.

The packaged MCP stdio launcher is self-contained: `lnwjud-mcp-stdio.cmd` launches the packaged Electron host with `--mcp-stdio`. No private Node executable or generated CJS bundle is shipped, and installed users do not need a separate system Node.js installation for stdio MCP or OpenAI Secure MCP Tunnel.

Core text/file search is also self-contained. Packaging downloads the pinned official Windows x64 ripgrep archive, verifies its SHA-256, preserves its license notices, and ships `resources/runtime-tools/ripgrep/rg.exe` in both Setup and Portable builds. Desktop and `lnwjud-mcp-stdio.cmd` prepend that private directory to the child runtime PATH, so users do not need to install ripgrep themselves.

OpenAI Secure MCP Tunnel is self-contained as well. Packaging pins official `tunnel-client v0.0.16` for Windows amd64 and verifies the archive SHA-256 before extraction. The target-native payload is preserved under `resources/tunnel-client/` with the executable, license/notice inventory, SPDX metadata, and Sigstore provenance; lnwjud also records the archive/runtime hashes used for provenance. The bundled client is selected only when the override is empty, and a missing or invalid custom override fails closed instead of silently falling back.

On the first launch of each lnwjud version, Desktop runs the core Doctor checks automatically before tunnel onboarding. Only core failures (supported Windows x64, database, bundled ripgrep, workspace initialization, and local MCP readiness) interrupt startup and keep navigation on Doctor. Git and optional capabilities such as Codex, WSL, Python, FFmpeg, and Windows OCR may report warnings or feature-specific unavailable states but do not block first-run.

The current release target is x64 only. Windows 7/8/8.1 and 32-bit Windows are not supported release targets.

Windows 10 and Windows 11 use different renderer compatibility defaults. `platform-compatibility.ts` recognizes NT build 10240+ as Windows 10 and build 22000+ as Windows 11. Windows 10 disables Electron hardware acceleration before `app.whenReady()` so older Intel/AMD/NVIDIA drivers use software rendering; Windows 11 keeps hardware acceleration enabled. This does not weaken `sandbox`, `contextIsolation`, or `webSecurity`.

Product-internal Windows plumbing uses built-in `powershell.exe` where required, without requiring PowerShell 7. Managed process containment uses the protected native service rather than a PowerShell launcher. Runtime child launches use `windowsHide: true`. Durable shell has a default 16-job budget shared through its disk index. Managed-writer reservations have a separate budget while retaining the same exclusive import fence. `ProcessManager` has a default cap of 24 active managed processes. Task-list admission counts describe held reservations, not process liveness.

## Build published 5.x from its tag

The commands below apply to a checkout of the 5.x release tag. Run them from that checkout root in PowerShell.

```powershell
corepack pnpm@10.15.0 install --frozen-lockfile
corepack pnpm@10.15.0 package:windows
```

For an installable **validation candidate only** when the currently installed Native Service is broken, run `powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/build-v590-test-installer.ps1` on the Windows developer machine. This builds Setup/Portable and runs local native/unit/typecheck checks but **defers**, not passes, installed-service tests. After installing the candidate as **all users**, run the script with `-RequireInstalledService` and independently verify Native Service shell/process launch plus authenticated zero-active Job termination. A local `RUNNING` service state and matching image SHA256 do not establish that acceptance. On 2026-10-21, an installed candidate recovered Writer Lease generation 42 but `shell` hit `PIPE_LAUNCH_SESSION_CHANGE_FAILED` during token session normalization, while `process_start` returned `INTERNAL_ERROR`. The rebuilt candidate was installed, and its installed `manifest.json` matches workspace SHA256 declarations (helper `35b88b51e7572bd0b27ca862fe1ee01580731fc05c1316e406989e524a146aae`); independent executable-byte hashing was unavailable. Fresh `shell` launches still exit `-1` without output and `process_start` returns `INTERNAL_ERROR`. Numeric Win32 diagnostics and pre-dispatch abort handling are present in source, but installed native launch and authenticated termination have not passed. Do not change PowerShell policy, force-clear reservation markers, claim a green gate or publish v5.9.0 on this evidence alone.

The package script rebuilds the workspace, prepares the first-party Windows containment helper, pin module, manifest and runtime bundle, and updates the compiled integrity pins before the application build. It prepares the target-native stdio launcher, writes both Windows executables to `apps/desktop/dist/installers/`, writes update metadata for both distribution channels, and finishes by generating and verifying `SHA256SUMS.txt` plus `PROVENANCE.json`. Provenance records the exact Git commit, tracked-tree dirty state, release artifact hashes, and critical packaged runtime hashes without storing signing secrets.

For Windows x64 Native Pin compilation, `pin/build.mjs` uses installed LLVM `clang-cl.exe` with `lld-link.exe` when both are present under `C:/Program Files/LLVM/bin`; otherwise it retains the MSVC compiler fallback. Because a newer MSVC STL can reject an older installed clang-cl with `STL1000`, the generated batch tries the LLVM compiler and falls back to `cl.exe` in the same `vcvars64` environment when that attempt fails; a genuine source error still fails both attempts. Both paths keep `/Brepro` and the pinned Node N-API headers, and the produced addon and helper are always SHA-256 bound in `manifest.json` and the generated TypeScript integrity constants. This is a build-tool choice, not an exception to native Job Object zero-active-process proof: MSVC 14.51 can leave a `vctip.exe` telemetry process active after linking even with `VSCMD_SKIP_SENDTELEMETRY=1`, so a `timed_out` native wrapper is not a passing build gate. On 2026-10-22, the LLVM path reproducibly produced Pin SHA-256 `2bce3428ad0e69b4fd28ff7c827ee45296f4ac7d5b520a7cc17ecb7da0d39e5c` in two builds; a separate process loaded its Node N-API export, and the scoped native wrapper completed with exit code zero. Hosted CI and official release evidence must still be established independently.

## Published 5.x electron-builder contract

`apps/desktop/electron-builder.yml` defines the Electron packaging contract.

- `asar: true`.
- Windows x64 targets: NSIS installer + portable executable.
- NSIS defaults to all-users installation (`selectPerMachineByDefault: true`) while keeping the install-mode page available for users who need per-user mode.
- All-users installs register the LocalSystem Windows containment service from `resources/native-containment/lnwjud-containment.exe` with `service-install`; the service is stopped and removed before its installed image is removed. Its image, `manifest.json`, and `lnwjud-containment-pin.node` are hash-checked and protected from user writes.
- ACL validation distinguishes read/execute grants from mutation grants. Normal Program Files and Authenticated Users read/execute permissions are permitted; untrusted effective write, delete, permission-change and ownership grants remain refused. Installer and service-store regressions exercise this distinction. An early local 5.9.0 test installer incorrectly treated read/execute as write and failed service installation with exit125. Replace that test installer with the rebuilt package; changing Program Files permissions or PowerShell policy is not a repair.
- The v5.9.1 service-installer diagnostic change preserves failure exit 125 and aborts rather than running without the protected service. For failed all-users installation or removal, a bounded, path-free native reason such as `SERVICE_INSTALL_ACL_UNTRUSTED` or `SERVICE_PACKAGE_HASH_MISMATCH` is displayed alongside the exit code; unexpected exceptions yield a generic reason and never expose exception paths. A v5.9.0 installer screenshot containing only exit 125 cannot establish the underlying failure: v5.9.0 already contains the earlier ACL-mask fix. Do not weaken Program Files ACLs or release writer reservations to force installation.
- A fresh service store is created with its protected SYSTEM and Administrators ACL already applied. It does not inherit ProgramData's user-write grants before validation. An existing store with untrusted mutation rights, including descendant-only grants, is refused before its permissions or persisted state can be changed.
- Per-user and Portable builds do not register that machine service. They require an installed protected service with the exact matching package hash. Without one, native managed operations fail closed.
- To migrate an existing per-user installation, run Setup and select all-users. If the installer retains the previous per-user scope, uninstall that copy while choosing to keep user data, then install again and select all-users. This does not change PowerShell Execution Policy.
- User-selectable installer directory (`allowToChangeInstallationDirectory: true`).
- Branded `build/icon.ico` for the application, installer, and uninstaller.
- `signAndEditExecutable: true` for executable metadata/icon editing.
- `deleteAppDataOnUninstall: false`; uninstalling the application does **not** automatically remove lnwjud user data.
- NSIS renames electron-builder's generated uninstaller to the stable user-facing `uninstall.exe` and rewrites `UninstallString` / `QuietUninstallString` for the active per-user or per-machine install mode so Windows Settings and upgrades keep using the correct path.
- Portable mode launches without installation but intentionally uses the same per-user lnwjud data/settings location as the installed build. It is portable as an executable, not a "keep every setting beside the EXE" mode.
- The package build generates `latest.yml` for Setup and `portable.yml` for Portable. The app uses the matching stream and asks the user once to confirm the exact displayed target version before it queues installation.
- After confirmation, the installer runs silently without Next pages or further installer interaction, and the app relaunches. The wait-for-work and Tunnel-stop handoff is source-tested, but a successful signed update/restart/health/rollback on an installed copy is still required for updater acceptance.
- The current Portable replacement helper has file-replacement recovery logic, but that does not prove the complete signed update, restart, health, and trusted rollback flow. Do not claim Portable updater acceptance from packaging or unit tests.
- Setup and Portable use separate package streams. The updater does not claim acceptance across either stream until a signed package update is tested on an installed copy.
- Installer and Portable intentionally continue to share the same per-user lnwjud settings/data location.
- The Windows capability bridge is copied as an extra resource.
- `resources/native-containment/` carries the trusted runtime bundle `process-runtime.mjs`; Windows additionally packages the self-contained `lnwjud-containment.exe`, hash-pinned `lnwjud-containment-pin.node`, and schema-versioned `manifest.json`. The desktop package runs `prepare-containment-runtime.mjs` before compiling the app so these hashes are embedded in the host bundle and verified again against packaged files.
- The generated `lnwjud-mcp-stdio.cmd` has one canonical packaged copy beside `lnwjud.exe` for local stdio use. POSIX packages use the matching executable shell launcher. The package also includes the hash-bound native Windows secret migrator for one-time legacy data migration; no PowerShell secret runtime is shipped.
- Pinned ripgrep is shipped under `resources/runtime-tools/ripgrep`; both Desktop and the stdio launcher resolve this private `rg.exe` before any system PATH copy.
- The published Setup and Portable packages carry `lnwjud-scheduled-continuation` under `resources/agent-skills`. `skills_list` and `skills_read` identify bundled, machine-global, and workspace skills by source.
- The launcher never falls back to a system Node runtime; a missing packaged Electron executable fails closed.
- Generated stdio runtime files are ignored by Git and must be regenerated from source for each build/release.

`signAndEditExecutable: true` does not by itself mean the release is Authenticode-signed with a publisher certificate. lnwjud does not require a paid signing credential to publish a community release: when production signing secrets are absent, Windows artifacts may remain `NotSigned` after the same SHA-256/provenance checks; when signing is configured, Setup and Portable must verify as Authenticode `Valid`. Production publisher trust is therefore optional release metadata, not something the package config can manufacture.

## Hidden console-process contract

Internal child processes launched by Desktop/process/capability code use `windowsHide: true` and do not intentionally display CMD/PowerShell windows. Windows can still create a hidden `conhost.exe` for a console-subsystem child such as Windows PowerShell; the presence of a short-lived Console Window Host process alone is normal. A visible flashing console window or a `conhost.exe` with sustained high CPU is not expected and should be treated as a regression/diagnostic signal.

The packaging/release tests include a source-level guard against changing the protected launch sites to `windowsHide: false`.

## Windows OCR helper (sparse package)

The WinRT OCR helper (`native/windows-ocr`) needs a signed sparse package for package identity. On the release machine:

1. `powershell -File scripts\build-windows-ocr.ps1` — publishes `lnwjud-windows-ocr.exe` to `native/windows-ocr/bin` (.NET SDK 8+ required; check with `scripts\check-wave-prereqs.ps1`).
2. `powershell -File scripts\register-windows-ocr.ps1` — signs and registers the sparse package with an external location. Dev mode creates and reuses a self-signed certificate (elevate once so it can be trusted in `LocalMachine\TrustedPeople`); release mode passes `-ReleaseCertPfx`/`-ReleaseCertPassword`.
3. `electron-builder.yml` ships `native/windows-ocr/bin` as the `windows-ocr` extra resource, so the helper is discovered at `%RESOURCES%\windows-ocr\lnwjud-windows-ocr.exe` on packaged machines. The host probes the helper (`{"op":"probe"}`) once and caches the identity result; without registration the `vision` OCR action reports a truthful unavailable state rather than failing.

The `makeappx.exe`/`signtool.exe` steps need the Windows SDK. No certificate or private key belongs in this repository.

## Published 5.x output layout

The Electron packaging workflow uses the source version for its reference builds.

For v6.0.0:

```text
apps/desktop/dist/installers/lnwjud-Setup-6.0.10.exe
apps/desktop/dist/installers/lnwjud-Setup-6.0.10.exe.blockmap
apps/desktop/dist/installers/lnwjud-Portable-5.9.7.exe
apps/desktop/dist/installers/latest.yml
apps/desktop/dist/installers/portable.yml
apps/desktop/dist/installers/SHA256SUMS.txt
apps/desktop/dist/installers/PROVENANCE.json
```

Generic patterns:

```text
lnwjud-Setup-<version>.exe
lnwjud-Portable-<version>.exe
```

The NSIS installer produces its blockmap plus `latest.yml`. Portable has its own `portable.yml`. These files preserve package-specific update metadata; they do not prove that installation, restart, health checks, or rollback work end to end.

## Published 5.x clean-machine smoke

Use a clean Windows 10/11 x64 account or VM with no repository checkout:

1. Install the generated `lnwjud-Setup-*.exe`.
2. Launch lnwjud and confirm the dashboard opens with Electron security settings intact.
3. Confirm the branded executable/tray/installer icon is present.
4. Add a disposable workspace and confirm its canonical path persists after restart.
5. Confirm the loopback MCP endpoint auto-starts and the displayed endpoint is usable by a local MCP client.
6. Run Doctor and confirm SQLite/platform dependency checks are reported truthfully.
7. If stdio/Secure Tunnel is part of the smoke test, verify `lnwjud-mcp-stdio.cmd` works on the clean machine **without** installing system Node.js.
8. Call `skills_list` and check that the bundled `lnwjud-scheduled-continuation` and the fixture's machine-global and workspace skills each have a source-qualified ID. Read each skill by that ID through Desktop MCP and packaged STDIO.
9. Close the app, uninstall it from Windows Settings, and confirm the application binaries are removed while user data remains according to `deleteAppDataOnUninstall: false`.
10. Launch `lnwjud-Portable-*.exe` without installing it and repeat dashboard/workspace/Doctor/tunnel/skill smoke checks.
11. Confirm no visible CMD/PowerShell window flashes during normal internal operations. Short-lived hidden `conhost.exe` processes are acceptable; sustained high CPU is not.
12. From an installed build, verify an available update resolves through `latest.yml` to the next Setup executable; from a Portable build, verify it resolves through `portable.yml` to the next Portable executable and never switches distribution type.
13. For Portable replacement, verify the same outer EXE path restarts after update and that a forced replacement failure restores the backup instead of leaving the app missing.

Record artifact path, OS architecture, launch result, database creation, workspace add, Doctor result, stdio/tunnel result when tested, and uninstall/portable result. Do not record credentials, environment-variable values, runtime API keys, or full terminal history.
