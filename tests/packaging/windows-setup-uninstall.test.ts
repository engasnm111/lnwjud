import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const read = (relative: string): string => readFileSync(new URL(`../../${relative}`, import.meta.url), 'utf8');

/** Slice one NSIS section so an ordering assertion cannot be satisfied by the installer half. */
function section(source: string, header: string): string {
  const start = source.indexOf(header);
  expect(start, `${header} is missing`).toBeGreaterThanOrEqual(0);
  const end = source.indexOf('SectionEnd', start);
  expect(end, `${header} is unterminated`).toBeGreaterThan(start);
  return source.slice(start, end);
}

function between(source: string, start: string, end: string): string {
  const from = source.indexOf(start);
  expect(from, `${start} is missing`).toBeGreaterThanOrEqual(0);
  const to = source.indexOf(end, from + start.length);
  expect(to, `${end} is missing after ${start}`).toBeGreaterThan(from);
  return source.slice(from, to);
}

function ordered(block: string, markers: string[]): void {
  let previous = -1;
  for (const marker of markers) {
    const index = block.indexOf(marker);
    expect(index, `${marker} is missing`).toBeGreaterThanOrEqual(0);
    expect(index, `${marker} must run after the preceding step`).toBeGreaterThan(previous);
    previous = index;
  }
}

describe('Windows Setup uninstall', () => {
  const setup = read('native/windows-setup/setup.nsi');
  const install = section(setup, 'Section "Install lnwjud"');
  const uninstall = section(setup, 'Section "Uninstall"');
  const shared = read('native/windows-setup/shared-containment.nsh');

  it('restricts the per-user elevation request to a fixed service-only command', () => {
    const request = between(shared, 'Function RequestSharedService', 'FunctionEnd');
    ordered(request, ['IfSilent done', 'Push "$EXEPATH"', 'Push "runas"', 'Push "${INSTALL_SHARED}"', 'StdUtils::ExecShellWaitEx']);
    expect(request).not.toMatch(/\$(?:INSTDIR|PLUGINSDIR|Receipt|TEMP|CMDLINE)/i);
    const child = between(shared, 'Function ConfigureSharedService', 'FunctionEnd');
    ordered(child, [
      '!insertmacro ReadTokenElevation', 'SetRegView 64', 'ProgramFilesDir',
      'CreateDirectoryW(w "$ServiceStage"', '--verify-windows-containment',
      '--install-windows-containment "$SharedRoot"', '--uninstall-windows-containment "$SharedRoot"',
    ]);
    expect(child).not.toMatch(/HKCU|RMDir \/r|\$(?:INSTDIR|Receipt|PLUGINSDIR|TEMP)\b/i);
    ordered(setup, ['Function .onInit', 'Call HandleSharedServiceCommand', '!insertmacro OwnSetup']);
  });

  it('explains a refused service store after rollback or a per-user install without the service', () => {
    const classify = between(shared, 'Function ClassifyServiceFailure', 'FunctionEnd');
    ordered(classify, ['(SERVICE_INSTALL_STORE_UNSAFE)', 'StrCpy $ServiceResult "${SERVICE_STORE_UNSAFE}"']);
    const sharedInstall = between(shared, '--install-windows-containment "$SharedRoot"', '--uninstall-windows-containment');
    ordered(sharedInstall, ['Call ClassifyServiceFailure', 'Goto cleanup']);
    const owned = between(install, '--install-windows-containment "$INSTDIR"', 'containment_installed:');
    ordered(owned, ['Call ClassifyServiceFailure', 'Goto revert_activation']);
    const requested = between(install, 'Call RequestSharedService', 'service_skipped:');
    ordered(requested, ['"not-confirmed"', '$ServiceResult == "${SERVICE_STORE_UNSAFE}"', '$(ServiceAppOnly)', '$(ServiceStoreUnsafe)', '$(ServiceNotConfirmed)']);
    const failed = between(install, '  setup_failed:', '  setup_done:');
    ordered(failed, ['$ServiceResult == "${SERVICE_STORE_UNSAFE}"', '$(ServiceStoreUnsafe)', 'IfSilent', 'MessageBox', 'SetErrorLevel 5']);
    for (const lang of ['THAI', 'ENGLISH']) {
      const message = setup.split('\n').find(line => line.includes('LangString ServiceStoreUnsafe ${LANG_' + lang + '}'));
      expect(message).toContain('lnwjud-containment');
    }
  });

  it('keeps shared service ownership separate from either application uninstall', () => {
    ordered(install, ['Call SelectContainmentMode', 'Call RequestSharedService', 'SetupTrace "Shared Windows containment service installed or verified"', '"Containment" "not-confirmed"']);
    const removal = between(uninstall, 'ReadINIStr $3 "$Receipt" "Install" "Containment"', '--uninstall-windows-containment');
    ordered(removal, ['$3 == ""', '$Scope == "all"', '$3 == "yes"']);
    expect(uninstall).not.toMatch(/ConfigureSharedService|remove-shared-containment/);
  });

  it('keeps the protected ownership record when other service versions prevent directory removal', () => {
    const removal = between(shared, '--uninstall-windows-containment', '  cleanup:');
    ordered(removal, [
      'RemoveSharedSlot "${CONTAINMENT_REPAIR_SLOT}"',
      'ClearErrors',
      'RMDir "$SharedRoot"',
      'IfErrors',
      'StrCpy $ServiceResult "145"',
      'Goto cleanup',
      'DeleteRegValue HKLM "${SHARED_SERVICE_KEY}" "InstallRoot"',
    ]);
  });

  it('keeps the registration and Autostart value until every refusing step has passed', () => {
    // A live writer (idle check, STDIO restore) or a locked payload file used to
    // abort the uninstall after the Run value and the Apps & Features entry were
    // already gone, leaving no way to close the application and retry.
    ordered(uninstall, [
      '--check-windows-install-idle',
      '--prune-windows-release',
      '--restore-windows-stdio',
      '--remove-windows-desktop-payload',
      'DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "lnwjud"',
      '!insertmacro Rollback',
    ]);
    const refusal = uninstall.indexOf('--remove-windows-desktop-payload');
    const rollback = uninstall.indexOf('!insertmacro Rollback');
    expect(uninstall.slice(refusal, rollback)).toContain('rollback_failed');
  });

  it('removes every release slot instead of only the one this uninstaller was built for', () => {
    // Each upgrade stages a new `native\releases\<id>\` slot next to the old
    // one, and Uninstall only deleted ${RELEASE_SUBDIR}, so every superseded
    // slot survived forever along with `native\setup.lock` and `native\`.
    expect(uninstall).not.toContain('RMDir "$INSTDIR\\${RELEASE_SUBDIR}"');
    ordered(uninstall, [
      'FindFirst $4 $5 "$INSTDIR\\native\\releases\\*.*"',
      '!insertmacro RemoveSlotPayload "$INSTDIR\\native\\releases\\$5"',
      'Delete "$INSTDIR\\native\\setup.lock"',
      'Delete "$INSTDIR\\native\\setup-last.log"',
      'RMDir "$INSTDIR\\native\\releases"',
      'RMDir "$INSTDIR\\native"',
      'RMDir "$INSTDIR"',
    ]);
    // The restored STDIO launcher and any legacy 5.x file must survive, so the
    // removal of the installation folder cannot be recursive.
    expect(uninstall).not.toContain('RMDir /r "$INSTDIR"');
  });

  it('skips the `.` and `..` entries that FindFirst returns in every release-slot sweep', () => {
    // NSIS `FindFirst` returns `.` and `..`. The prune step deleted
    // "$INSTDIR\native\releases\.." - the entire `native\` tree, including the
    // setup log written one line earlier - and the installer still exited 0, so
    // verify-native-windows-setup.ps1 failed on a successful installation.
    const sweeps = [
      ...setup.matchAll(/FindFirst \$4 \$5 "\$INSTDIR\\native\\releases\\\*\.\*"/g),
    ]
      .map((match) => match.index)
      .filter((index): index is number => index !== undefined);
    expect(sweeps.length, 'no release-slot sweep found').toBeGreaterThanOrEqual(3);
    for (const start of sweeps) {
      const findNext = setup.indexOf('FindNext $4 $5', start);
      expect(findNext, 'the sweep never advances').toBeGreaterThan(start);
      const body = setup.slice(start, findNext);
      const destructive = [
        body.indexOf('!insertmacro RemoveSlotPayload "$INSTDIR\\native\\releases\\$5"'),
        body.indexOf('--prune-windows-release'),
      ].filter((index) => index >= 0);
      expect(destructive.length, 'the sweep neither prunes nor deletes a slot').toBeGreaterThan(0);
      const first = Math.min(...destructive);
      expect(body.indexOf('StrCmp $5 "."'), 'the sweep deletes `.`').toBeGreaterThanOrEqual(0);
      expect(body.indexOf('StrCmp $5 ".."'), 'the sweep deletes `..`').toBeGreaterThanOrEqual(0);
      expect(body.indexOf('StrCmp $5 "."')).toBeLessThan(first);
      expect(body.indexOf('StrCmp $5 ".."')).toBeLessThan(first);
    }
  });

  it('deletes only the package-owned paths of a slot instead of recursing into the slot root', () => {
    // `RMDir /r` on the slot root also deleted a user file that lived beside the
    // payload, so a rollback failed its own "outside the package inventory"
    // assertion. A slot may only lose exactly what Setup wrote into it, and the
    // `desktop\` payload is owned by the runtime that verifies its manifest.
    const remove = between(setup, '!macro RemoveSlotPayload', '!macroend');
    expect([...remove.matchAll(/RMDir \/r /g)]).toEqual([]);
    for (const owned of [
      'Delete "${slot}\\lnwjud-runtime.exe"',
      'Delete "${slot}\\lnwjud-native.exe"',
      'Delete "${slot}\\LICENSE-lnwjud.txt"',
      'Delete "${slot}\\LICENSE-Prompt.txt"',
      // Non-recursive: a surviving user file keeps the folder, and that is fine.
      'RMDir "${slot}\\desktop"',
      'RMDir "${slot}"',
    ]) {
      expect(remove, `${owned} is missing`).toContain(owned);
    }
    // The manifest is the inventory itself: if a file could not be deleted, it
    // has to survive so the next attempt can still verify against it.
    expect(remove).not.toContain('desktop-manifest.json');
    // A slot with a payload tree is only swept after the runtime proves its
    // files, in both the installer prune and the uninstaller cleanup.
    expect(setup).not.toContain('RMDir /r "$INSTDIR\\native\\releases\\$5"');
    expect([...setup.matchAll(/!insertmacro RemoveSlotPayload /g)].length).toBe(2);
    ordered(uninstall, ['--prune-windows-release', '!insertmacro RemoveSlotPayload']);
  });

  it('prunes superseded slots only once the activated release can no longer be reverted', () => {
    ordered(install, [
      '--install-windows-containment',
      'revert_activation:',
      'setup_done:',
      'StrCmp $5 "${RELEASE_ID}" prune_slots_next',
      '--prune-windows-release',
      '!insertmacro RemoveSlotPayload "$INSTDIR\\native\\releases\\$5"',
    ]);
  });

  it('discards a receipt it created itself when the attempt is reverted', () => {
    // The receipt records the scope and registry view of an installation that
    // was never created, and `have_backup` then refuses every retry that picks
    // different ones - so the folder could never be installed again.
    const discard = between(setup, '!macro DiscardAttemptReceipt', '!macroend');
    expect(discard).toContain('${If} $ReceiptCreated == "yes"');
    expect(discard).toContain('Delete "$Receipt"');
    expect(discard).toContain('RMDir /r "$INSTDIR\\native\\rollback"');

    // Marked only on the branch that had to create the receipt.
    ordered(install, [
      'IfFileExists "$Receipt" have_backup',
      'StrCpy $ReceiptCreated "yes"',
      'WriteINIStr "$Receipt.new" "Install" "Path" "$INSTDIR"',
    ]);
    expect(between(install, 'revert_activation:', 'setup_failed:')).toContain(
      '!insertmacro DiscardAttemptReceipt',
    );
    expect(between(install, 'setup_failed:', 'setup_done:')).toContain(
      '!insertmacro DiscardAttemptReceipt',
    );
  });

  it('keeps an explicit /D= target for /allusers and skips the service outside Program Files', () => {
    // `/allusers` used to overwrite `$INSTDIR` unconditionally, discarding /D=.
    expect(setup).toContain('!define DEFAULT_INSTALL_DIR "$LOCALAPPDATA\\Programs\\lnwjud"');
    expect(setup).toContain('InstallDir "${DEFAULT_INSTALL_DIR}"');
    ordered(between(setup, 'Function .onInit', 'FunctionEnd'), [
      '${GetOptions} $0 "/allusers" $1',
      '${If} $INSTDIR == "${DEFAULT_INSTALL_DIR}"',
      'StrCpy $INSTDIR "$PROGRAMFILES64\\lnwjud"',
    ]);

    // `configure_service` refuses any root outside Program Files, so enrollment
    // has to skip that directory instead of aborting the whole activation.
    ordered(between(shared, 'Function SelectContainmentMode', 'FunctionEnd'), [
      'StrCpy $7 $INSTDIR $6',
      '${If} $7 == "$PROGRAMFILES64\\"',
      'StrCpy $ServiceMode "owned"',
    ]);
    ordered(install, [
      'Call SelectContainmentMode',
      '$ServiceMode == "owned"',
      '--install-windows-containment',
      'WriteINIStr "$Receipt" "Install" "Containment" "yes"',
      'WriteINIStr "$Receipt" "Install" "Containment" "no"',
    ]);

    // Uninstall has to match: `--uninstall-windows-containment` calls the same
    // `configure_service`, which would refuse the root and block the uninstall.
    ordered(uninstall, [
      'ReadINIStr $3 "$Receipt" "Install" "Containment"',
      '${AndIf} $3 == "yes"',
      '--uninstall-windows-containment',
    ]);
  });
  it('elevates only machine scope and relays the child result before mutation', () => {
    expect(setup).toContain('RequestExecutionLevel user');
    expect(setup).not.toContain('RequestExecutionLevel highest');
    const token = between(setup, '!macro ReadTokenElevation', '!macroend');
    ordered(token, ['OpenProcessToken', 'GetTokenInformation(p r3, i 20', 'CloseHandle']);
    const handoff = between(setup, '!macro ElevateSelectedScope', '!macroend');
    ordered(handoff, [
      '${If} $Scope == "all"', '!insertmacro ReadTokenElevation $0',
      'CloseHandle(p $Mutex)', 'StdUtils::ExecShellWaitEx',
      'StdUtils::WaitForProcEx', 'SetErrorLevel $2', 'Quit',
    ]);
    ordered(install, ['Call RequireSelectedScope', 'InitPluginsDir', '--check-windows-install-idle']);
    const selection = between(setup, 'Function RequireSelectedScope', 'FunctionEnd');
    ordered(selection, [
      '/allusers /scope-elevated', '$ElevationArguments /S',
      '$ElevationArguments /oneclick-update', '$ElevationArguments --updated --force-run',
      '$ElevationArguments /D=$INSTDIR', '!insertmacro ElevateSelectedScope',
    ]);
    const uninit = between(setup, 'Function un.onInit', 'FunctionEnd');
    ordered(uninit, ['!insertmacro ReadTokenElevation', 'ReadINIStr $Scope', '$ElevationArguments _?=$INSTDIR', '!insertmacro ElevateSelectedScope']);
  });

  it('pins a cross-account elevation to the chosen machine installation', () => {
    const init = between(setup, 'Function .onInit', 'FunctionEnd');
    const machine = between(init, 'A credential prompt can change HKCU.', '; When /D=');
    // Another administrator's HKCU must not capture a machine upgrade.
    expect(machine).not.toContain('DetectInstallation HKCU');
    ordered(machine, [
      'StrCpy $Scope "all"', '!insertmacro DetectInstallation HKLM all 64 "$INSTDIR"',
      '!insertmacro DetectInstallation HKLM all 32 "$INSTDIR"',
      '$LegacyPath != $INSTDIR', 'Abort',
    ]);
    ordered(init, ['/scope-elevated', '!insertmacro ReadTokenElevation', 'SetErrorLevel 5']);
    const scope = between(setup, 'Function ScopePageLeave', 'FunctionEnd');
    ordered(scope, ['${If} $LegacyPath != ""', 'Return', 'StrCpy $Scope "all"']);
  });

  it('launches the activated Desktop from interactive Finish by default without elevating it or disturbing silent updates', () => {
    const finish = between(setup, '!insertmacro MUI_PAGE_INSTFILES', '!insertmacro MUI_PAGE_FINISH');
    expect(finish).toContain('!ifndef FIXTURE_INSTALL_DIR');
    expect(finish).toContain('!define MUI_FINISHPAGE_RUN_FUNCTION LaunchInstalledDesktop');
    expect(finish).not.toContain('MUI_FINISHPAGE_RUN_NOTCHECKED');
    const launch = between(setup, 'Function LaunchInstalledDesktop', 'FunctionEnd');
    ordered(launch, [
      'IfSilent finish_launch_done',
      '${If} $LegacyUpdaterRelaunch == "yes"',
      'Push "$INSTDIR\\${RELEASE_SUBDIR}\\${DESKTOP_PROGRAM}"',
      'StdUtils::ExecShellAsUser',
      '$(FinishLaunchFailed)',
    ]);
    expect(install).not.toContain('Call LaunchInstalledDesktop');
    expect(launch).not.toContain('SetErrorLevel');
  });

  it('commits shortcut intent transactionally and uninstalls new desktop links', () => {
    const init = between(setup, 'Function .onInit', 'FunctionEnd');
    expect(init).toContain('StrCpy $CreateDesktop "1"');
    expect(init).toContain('StrCpy $CreateStartMenu "1"');
    expect(init).toContain('ReadRegStr $0 SHCTX "${UNINSTALL_KEY}" "CreateDesktopShortcut"');
    const stage = between(install, 'write uninstaller and pending shortcuts', '; Test-only barrier');
    expect(stage).toContain('${If} $CreateDesktop == "1"');
    expect(stage).not.toContain('${If} ${FileExists} "$PLUGINSDIR\\attempt\\desktop\\lnwjud.lnk"');
    for (const value of ['CreateDesktopShortcut', 'CreateStartMenuShortcut']) {
      expect(install).toContain('!insertmacro RecordValue "' + value + '" "$AttemptReceipt" setup_failed');
      expect(install).toContain('WriteRegStr SHCTX "${UNINSTALL_KEY}" "' + value + '"');
      expect(between(install, 'revert_activation:', 'setup_failed:')).toContain('!insertmacro RestoreValue "' + value + '" "$AttemptReceipt"');
    }
    const rollback = between(setup, '!macro Rollback', '!macroend');
    ordered(rollback, [
      'Delete "$DesktopFolder\\lnwjud.lnk"',
      'ReadINIStr $0 "$Receipt" "Install" "DesktopShortcut"',
      'CopyFiles /SILENT /FILESONLY "$INSTDIR\\native\\rollback\\desktop\\lnwjud.lnk"',
    ]);
  });

});
