# Startup and installation recovery

Applies to Windows Setup and the native macOS application. Record the exact version and installation path before following these steps. A successful clean installation does not, by itself, establish why an earlier upgrade failed.

## Windows: `NOT_FOUND / os error 2`

A user who had installed multiple earlier versions reported that v6.0.5 could not reopen after an upgrade:

```text
NOT_FOUND: File operation failed:
The system cannot find the file specified. (os error 2)
```

The user recovered after removing application folders and reinstalling. The original missing path was not captured before that reset. Migration, a missing runtime, antivirus quarantine, and stale profile metadata are **not confirmed causes of that incident**. The subsequent successful installer log only proves that the new payload was verified and activated.

### Capture evidence before repairing or resetting

1. Save a screenshot of the complete error, the operation/component if shown, the version upgraded from, the version installed, and whether failure occurs on first launch or after closing and reopening.
2. Copy `<actual install directory>\native\setup-last.log` before another installation overwrites it. For a default Current User installation the directory is `%LOCALAPPDATA%\Programs\lnwjud`; an All Users installation may be under `%ProgramFiles%\lnwjud`. Use the actual registered location for a custom installation.
3. If the application still opens, export its available diagnostic or Live Logs report. If it does not open, do not assume in-app export is available.
4. Keep a private backup of the affected application profile and metadata for investigation. Do not publish a profile, database, tokens, tunnel credentials, or an entire browser-storage directory in an issue.
5. If security software reports a detection, record the exact file, detection, and action. An allowed installer reputation warning alone does not prove a file was quarantined. Do not disable security software as a general repair step.

The renderer also keeps a bounded error journal in browser storage under `lnwjud.error-journal.v1`. It is not a standalone log file at a fixed filesystem path. Preserve WebView data before resetting it when this evidence is needed.

### Least destructive recovery order

1. Quit lnwjud from its tray menu and close its MCP adapters. Confirm its own processes have ended; avoid interrupting unrelated project processes.
2. Keep the evidence and profile backup, then rerun the official installer for the intended version and existing installation scope/location. Download from [official GitHub Releases](https://github.com/engasnm111/lnwjud/releases). Do not delete AppData as the first step.
3. Launch from the new Start Menu entry and compare it with any old Desktop shortcut. Record a stale target if one exists.
4. Close the app completely and launch again. First-launch success alone does not verify the reported regression.
5. If recovery still fails, retain the diagnostic information and ask for a targeted repair. A clean profile reset is a last resort, not a guaranteed remedy for every `NOT_FOUND` error.

### If a clean profile reset is necessary

After all lnwjud processes have stopped, back up the relevant folders and **rename** them with a unique suffix such as `.backup-20261210-1`. Do not overwrite an earlier backup. Use the actual Windows account and installation scope.

| Observed path | Contents / handling |
| --- | --- |
| `%APPDATA%\lnwjud-native` | Native profiles, active-profile metadata, and `profile-*\data\lnwjud.sqlite`. Preserve the entire folder; resetting may remove access to settings, registered workspaces, and saved application state. |
| `%LOCALAPPDATA%\lnwjud-native` | Native local/tunnel ownership state. Do not move this while its owner is running. |
| `%LOCALAPPDATA%\com.lnwjud.desktop` | WebView data, including browser storage. Reset separately only when needed; it can remove the error journal. |
| `%APPDATA%\@lnwjud` | An observed legacy profile location. Preserve it; old data may be offered for migration. |
| `%LOCALAPPDATA%\@lnwjuddesktop-updater` | Observed legacy updater cache. This is not the native profile database. |
| `%LOCALAPPDATA%\com.lnwjud.dashboard-preview` | Observed preview WebView data. Its presence alone is not evidence of a fault. |

These paths were observed on one affected machine. They are not an exhaustive list or a directive to delete all matching folders. Do not search the disk for `*lnwjud*` and recursively delete the results.

Use Windows Apps & Features / Installed apps to uninstall program files when necessary. Do not manually delete Program Files, services, registry entries, or another user's AppData as a blanket cleanup.

A reset must preserve project source directories such as `E:\lnwjud` and `C:\Projects\my-project`. Workspace registration is separate from the actual project files. Backing up or resetting application state must not follow registered paths and remove their contents.

Keep the backup until the new installation has survived repeated launches and required settings/data have been recovered. Do not overwrite a new profile's database with an old database while the application is running.

## Windows Setup: installation scope and shortcuts

### Earlier v6.0.5 behavior

The tagged [v6.0.5 NSIS installer](https://github.com/engasnm111/lnwjud/blob/v6.0.5/native/windows-setup/setup.nsi) has no interactive Installation Scope page. It defaults to Current User on a fresh installation and recognizes this command-line option:

```powershell
.\lnwjud-setup-6.0.5.exe /allusers
```

This selects All Users **only when no existing installation was detected**. An upgrade keeps the detected installation's scope and directory. Adding `/allusers` is not a supported way to silently convert an existing Current User installation to All Users.

In that version the Desktop shortcut is recreated only when an existing Desktop shortcut was backed up. Consequently a fresh install without an earlier shortcut does not create one automatically. The Start Menu shortcut can be used to launch the app; any manually created Desktop shortcut should be checked again after an update because its target may point to a versioned release.

### v6.0.6 behavior

The v6.0.6 installer exposes Current User / All Users selection, preserves scope during upgrades, requests elevation for machine-wide installation, and offers Desktop / Start Menu shortcut choices enabled by default for a fresh install. Explicit shortcut preferences persist across silent updates, and reinstall repairs enabled shortcuts that are missing.

Windows Current User acceptance passed with the freshly built v6.0.6 binaries in isolated install/profile directories: default shortcuts, opt-out persistence, repair, activation rollback, original-renderer first launch, clean uninstall, and preservation of unrelated pre-existing shortcuts. A separate upgrade fixture using v5.9.7 slotted data passed profile preservation, MCP launch, and restoration of the prior registration and shortcuts.

The v6.0.6 release also passed the isolated All Users fixture on an elevated [Windows CI runner](https://github.com/engasnm111/lnwjud/actions/runs/48465629916). That fixture verifies machine-scope registration, shortcut defaults and stored choices, repair and rollback behavior, installed renderer startup, and uninstall behavior using unique registration keys and fixture-local shortcut directories. It does not exercise an interactive UAC credential prompt or the actual Public Desktop location; those behaviors require separate interactive verification.

## macOS: closing the window then clicking the Dock icon does nothing

### Verified source finding

In v6.0.3, the native application could keep running after closing its main window to the tray, but the event loop did not handle macOS `RunEvent::Reopen`. Clicking the Dock icon did not call the existing show/unminimize/focus path.

Commit [3572f56798ce328cb77242408466c148a5c91c66](https://github.com/engasnm111/lnwjud/commit/3572f56798ce328cb77242408466c148a5c91c66) added that handler in [native/desktop/src/main.rs](../../native/desktop/src/main.rs). The fix is included in the **v6.0.4, v6.0.5, and v6.0.6 source**. The existing [show_main_window helper](../../native/desktop/src/shell.rs) restores the retained main window.

For the reported v6.0.3 case, update to a release containing that fix. This investigation did not reproduce the behavior on a physical Mac and does not prove that every possible Dock or window-lifecycle failure is resolved.

### Manual macOS regression check

1. Record macOS version, processor architecture, lnwjud version, and the exact `.app` path launched. Avoid launching an older duplicate app.
2. Launch the app and wait until startup has completed.
3. With the app configured to keep running after its window closes, click the red window-close button. Confirm that the app is still running.
4. Click the same app's Dock icon. Verify that the main window becomes visible and focused, including after minimizing it, and that settings/workspace state is retained.
5. Repeat close and Dock reopen at least twice. Check the tray/menu Open action as well.
6. Verify that an explicit Quit still exits the application. Do not confuse close-to-tray with Quit.
7. If the issue persists on v6.0.4 or newer, collect the exact version and reproduction sequence as a new report rather than assuming it is the v6.0.3 omission.

Existing native macOS package checks exercise renderer startup. They do not currently verify a real close-to-tray followed by Dock reopen. Windows checks or source inspection are not substitutes for that macOS UI evidence.

## Scope of the v6.0.6 startup hardening

Two code-level failure modes were reproduced and fixed separately from the historical incident:

- A backup-listing error could reject dashboard initialization even when the main snapshot succeeded. The fix keeps the usable dashboard available with a visible backup warning and retry, distinguishes unavailable backup data from an empty list in Settings, and disables bulk deletion while the list cannot be read. Core snapshot failures remain errors.
- A missing `active-profile.json` could make startup create an empty profile while an existing native generation remained. Setup and Windows Portable now recover only one verified, completed generation under the existing locks. Active, ambiguous, incomplete, or damaged data remains preserved with a contextual error. Database inspection is read-only, and an incomplete legacy migration without its completion receipt is not selected.

These findings do not identify the exact file missing in the original user's incident. They do not authorize automatic database deletion, resetting every profile, removing live locks, or running unverified binaries.
