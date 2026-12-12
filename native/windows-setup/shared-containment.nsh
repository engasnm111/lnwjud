; Included only by real Desktop Setup. A shared service belongs to the machine,
; independently of every per-user app and its user-writable rollback receipt.
!include "WordFunc.nsh"
!include "StrFunc.nsh"
${StrStr}
!define SERVICE_STORE_UNSAFE 1336 ; ERROR_INVALID_ACL, also returned by the elevated child
!define SHARED_SERVICE_KEY "SOFTWARE\lnwjud\SharedContainment"
!define SERVICE_REGISTRATION "SYSTEM\CurrentControlSet\Services\LnwjudContainment"
!define INSTALL_SHARED "/S /install-shared-containment"
!define REMOVE_SHARED "/S /remove-shared-containment"
Var ServiceAction
Var SharedRoot
Var MachinePrograms
Var ServiceStage

Function ClassifyServiceFailure
  StrCpy $ServiceResult "5"
  ${StrStr} $2 $1 "(SERVICE_INSTALL_STORE_UNSAFE)"
  ${If} $2 != ""
    StrCpy $ServiceResult "${SERVICE_STORE_UNSAFE}"
  ${EndIf}
FunctionEnd

Function SelectContainmentMode
  StrCpy $ServiceMode "none"
  ${If} $Scope == "user"
    IfSilent done
    ${If} $RequestService == "1"
      StrCpy $ServiceMode "request-shared"
    ${EndIf}
  ${ElseIf} $Scope == "all"
    StrLen $6 "$PROGRAMFILES64\"
    StrCpy $7 $INSTDIR $6
    ${If} $7 == "$PROGRAMFILES64\"
      StrCpy $ServiceMode "owned"
      SetRegView 64
      ReadRegStr $0 HKLM "${SHARED_SERVICE_KEY}" "InstallRoot"
      SetRegView lastused
      ${If} $0 == "$PROGRAMFILES64\lnwjud-containment"
        StrCpy $ServiceMode "shared"
      ${EndIf}
    ${EndIf}
  ${EndIf}
  done:
FunctionEnd

Function RequestSharedService
  StrCpy $ServiceResult "5"
  IfSilent done
  ; The original Setup contains the complete pinned payload. No app,
  ; temp folder, profile, command options or paths cross the runas boundary.
  SetOutPath "$SYSDIR"
  Push "$EXEPATH"
  Push "runas"
  Push "${INSTALL_SHARED}"
  StdUtils::ExecShellWaitEx /NOUNLOAD
  Pop $0
  Pop $1
  ${If} $0 == "ok"
    Push $1
    StdUtils::WaitForProcEx /NOUNLOAD
    Pop $ServiceResult
  ${EndIf}
  done:
FunctionEnd

Function HandleSharedServiceCommand
  ${GetParameters} $0
  ${If} $0 == "${INSTALL_SHARED}"
    StrCpy $ServiceAction "install"
  ${ElseIf} $0 == "${REMOVE_SHARED}"
    StrCpy $ServiceAction "remove"
  ${Else}
    ClearErrors
    ${GetOptions} $0 "/install-shared-containment" $1
    IfErrors 0 invalid
    ClearErrors
    ${GetOptions} $0 "/remove-shared-containment" $1
    IfErrors 0 invalid
    ClearErrors
    Return
  ${EndIf}
  IfSilent 0 invalid
  Call ConfigureSharedService
  SetErrorLevel $ServiceResult
  Quit
  invalid:
    SetErrorLevel 5
    Quit
FunctionEnd

!macro RemoveSharedSlot slot
  nsExec::ExecToStack '"$ServiceStage\lnwjud-runtime.exe" --verify-windows-containment "$SharedRoot\resources\${slot}"'
  Pop $0
  Pop $1
  ${If} $0 == "0"
    Delete "$SharedRoot\resources\${slot}\lnwjud-containment.exe"
    Delete "$SharedRoot\resources\${slot}\lnwjud-containment-pin.node"
    Delete "$SharedRoot\resources\${slot}\manifest.json"
    RMDir "$SharedRoot\resources\${slot}"
  ${EndIf}
!macroend

Function ConfigureSharedService
  StrCpy $ServiceResult "5"
  !insertmacro ReadTokenElevation $0
  ${If} $0 != 1
    Return
  ${EndIf}
  ; Serialize admin maintenance across interactive Windows sessions, while
  ; leaving the initiating app wizard in sole possession of its own mutex.
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Global\lnwjud-SharedContainment-${PRODUCT_ID}") p .r8 ?e'
  Pop $0
  ${If} $8 P= 0
  ${OrIf} $0 = 183
    StrCpy $ServiceResult "32"
    Return
  ${EndIf}
  SetRegView 64
  ReadRegStr $MachinePrograms HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion" "ProgramFilesDir"
  StrCpy $0 $MachinePrograms 2 1
  StrCmp $0 ":\" 0 done
  System::Call 'kernel32::GetFileAttributesW(w "$MachinePrograms") i .r0'
  IntOp $0 $0 & 0x410
  StrCmp $0 16 0 done
  StrCpy $SharedRoot "$MachinePrograms\lnwjud-containment"
  ReadRegStr $0 HKLM "${SERVICE_REGISTRATION}" "ImagePath"
  ${If} $0 != ""
    StrLen $1 '$\"$SharedRoot\resources\native-containment-v6-'
    StrCpy $0 $0 $1
    StrCmp $0 '$\"$SharedRoot\resources\native-containment-v6-' 0 done
  ${EndIf}
  ReadRegStr $0 HKLM "${SHARED_SERVICE_KEY}" "InstallRoot"
  ${If} $0 == ""
    StrCmp $ServiceAction "install" 0 done
    System::Call 'kernel32::CreateDirectoryW(w "$SharedRoot", p 0) i .r0'
    StrCmp $0 1 0 done
    ClearErrors
    WriteRegStr HKLM "${SHARED_SERVICE_KEY}" "InstallRoot" "$SharedRoot"
    ${If} ${Errors}
      RMDir "$SharedRoot"
      Goto done
    ${EndIf}
  ${Else}
    StrCmp $0 $SharedRoot 0 done
    ReadRegStr $0 HKLM "${SHARED_SERVICE_KEY}" "Version"
    ${If} $0 != ""
      ${VersionCompare} "$0" "${WIN_VERSION}" $1
      StrCmp $1 "1" done
    ${EndIf}
    ${If} $ServiceAction == "install"
      System::Call 'kernel32::CreateDirectoryW(w "$SharedRoot", p 0) i .r0 ?e'
      Pop $1
      ${If} $0 == 0
      ${AndIf} $1 != 183
        Goto done
      ${EndIf}
    ${EndIf}
  ${EndIf}
  System::Call 'kernel32::GetFileAttributesW(w "$SharedRoot") i .r0'
  IntOp $0 $0 & 0x410
  StrCmp $0 16 0 done

  System::Call 'kernel32::GetCurrentProcessId() i .r0'
  StrCpy $ServiceStage "$MachinePrograms\.lnwjud-service-setup-$0"
  System::Call 'kernel32::CreateDirectoryW(w "$ServiceStage", p 0) i .r0'
  StrCmp $0 1 0 done
  ClearErrors
  SetOutPath "$ServiceStage"
  IfErrors cleanup
  File /oname=lnwjud-runtime.exe "${RUNTIME_EXE}"
  IfErrors cleanup
  ${If} $ServiceAction == "install"
    File /oname=lnwjud-containment.exe "${CONTAINMENT_EXE}"
    File /oname=lnwjud-containment-pin.node "${CONTAINMENT_PIN}"
    File /oname=manifest.json "${CONTAINMENT_MANIFEST}"
    IfErrors cleanup
    nsExec::ExecToStack '"$ServiceStage\lnwjud-runtime.exe" --verify-windows-containment "$ServiceStage"'
    Pop $0
    Pop $1
    StrCmp $0 "0" 0 cleanup
    nsExec::ExecToStack '"$ServiceStage\lnwjud-runtime.exe" --install-windows-containment "$SharedRoot" --containment-source "$ServiceStage"'
    Pop $0
    Pop $1
    ${If} $0 != "0"
      Call ClassifyServiceFailure
      Goto cleanup
    ${EndIf}
    ClearErrors
    WriteRegStr HKLM "${SHARED_SERVICE_KEY}" "Version" "${WIN_VERSION}"
    IfErrors cleanup
  ${ElseIf} $ServiceAction == "remove"
    nsExec::ExecToStack '"$ServiceStage\lnwjud-runtime.exe" --uninstall-windows-containment "$SharedRoot"'
    Pop $0
    Pop $1
    StrCmp $0 "0" 0 cleanup
    !insertmacro RemoveSharedSlot "${CONTAINMENT_SLOT}"
    !insertmacro RemoveSharedSlot "${CONTAINMENT_REPAIR_SLOT}"
    RMDir "$SharedRoot\resources"
    ClearErrors
    RMDir "$SharedRoot"
    IfErrors 0 removed
      StrCpy $ServiceResult "145"
      Goto cleanup
    removed:
    DeleteRegValue HKLM "${SHARED_SERVICE_KEY}" "Version"
    DeleteRegValue HKLM "${SHARED_SERVICE_KEY}" "InstallRoot"
    DeleteRegKey /ifempty HKLM "${SHARED_SERVICE_KEY}"
  ${Else}
    Goto cleanup
  ${EndIf}
  StrCpy $ServiceResult "0"
  cleanup:
    SetOutPath "$MachinePrograms"
    Delete "$ServiceStage\manifest.json"
    Delete "$ServiceStage\lnwjud-containment-pin.node"
    Delete "$ServiceStage\lnwjud-containment.exe"
    Delete "$ServiceStage\lnwjud-runtime.exe"
    RMDir "$ServiceStage"
  done:
    SetRegView lastused
    System::Call 'kernel32::CloseHandle(p r8)'
    ClearErrors
FunctionEnd
