Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "nsDialogs.nsh"

!ifdef DESKTOP_PAYLOAD
  !addplugindir /x86-unicode "${SHELL_PLUGIN_DIRECTORY}"
!endif

!ifdef FIXTURE_INSTALL_DIR
  !ifndef PRODUCT_ID
    !error "The isolated fixture requires its own registration ID"
  !endif
!else
  !ifndef DESKTOP_PAYLOAD
    !error "User Setup requires the verified Rust desktop payload"
  !endif
  !ifndef CONTAINMENT_EXE
    !error "User Setup requires the verified Windows containment package"
  !endif
!endif
!ifndef PRODUCT_ID
  !define PRODUCT_ID "c598442a-a91e-53a9-b4b0-5546c99d3bbf"
!endif
!define UNINSTALL_KEY "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_ID}"
!define LOCATION_KEY "SOFTWARE\${PRODUCT_ID}"
; Compared against `$INSTDIR` in `.onInit` to tell an explicit `/D=` target from
; the profile NSIS would have used anyway.
!define DEFAULT_INSTALL_DIR "$LOCALAPPDATA\Programs\lnwjud"
!define RELEASE_SUBDIR "native\releases\${RELEASE_ID}"
!define WEBVIEW2_KEY "SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
!ifdef DESKTOP_PAYLOAD
  !ifndef DESKTOP_BUILD_INFO
    !error "The verified Rust desktop build receipt is required"
  !endif
  !define DESKTOP_PROGRAM "desktop\lnwjud.exe"
  !define CONTAINMENT_SOURCE "$PLUGINSDIR\payload\desktop\resources\native-containment"
!else
  !define DESKTOP_PROGRAM "lnwjud-native.exe"
  !define CONTAINMENT_SOURCE "$PLUGINSDIR\payload\containment"
!endif

!ifdef FIXTURE_INSTALL_DIR
  Name "lnwjud isolated setup fixture ${APP_VERSION}"
!else
  !ifdef TRIAL_BUILD
    Name "lnwjud ${APP_VERSION} trial"
  !else
    Name "lnwjud ${APP_VERSION}"
  !endif
!endif
OutFile "${SETUP_EXE}"
VIProductVersion "${WIN_VERSION}"
VIAddVersionKey "ProductName" "lnwjud"
VIAddVersionKey "FileDescription" "lnwjud Setup"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "CompanyName" "lnwjud"
VIAddVersionKey "LegalCopyright" "lnwjud contributors (MIT License)"
InstallDir "${DEFAULT_INSTALL_DIR}"
!ifdef FIXTURE_INSTALL_DIR
  SetCompressor /SOLID zlib
!else
  SetCompressor /SOLID lzma
!endif
ShowInstDetails show
ShowUninstDetails show
!define MUI_ICON "${APP_ICON}"
!define MUI_UNICON "${APP_ICON}"
; The Current User application keeps its initiating Windows identity. Its
; optional machine service has a separate, fixed-purpose admin entry point.
RequestExecutionLevel user

Var Scope
Var RegistryView
Var LegacyPath
Var LegacyVersion
Var Receipt
Var ReceiptCreated
Var Programs
Var DesktopFolder
Var Mutex
Var AttemptReceipt
Var FailureStep
Var SetupLog
Var UpdateRoot
Var LegacyUpdaterRelaunch
Var ScopeElevation
Var ElevationArguments
Var CreateDesktop
Var CreateStartMenu
Var OptionsDialog
Var CurrentUserRadio
Var AllUsersRadio
Var DesktopCheckbox
Var StartMenuCheckbox
!ifndef FIXTURE_INSTALL_DIR
  Var ServiceCheckbox
  Var RequestService
  Var ServiceMode
  Var ServiceResult
!endif

!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipElevatedPage
!insertmacro MUI_PAGE_WELCOME
Page custom ScopePageCreate ScopePageLeave
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipElevatedPage
!insertmacro MUI_PAGE_DIRECTORY
Page custom TasksPageCreate TasksPageLeave
!insertmacro MUI_PAGE_INSTFILES
!ifndef FIXTURE_INSTALL_DIR
  ; The checked-by-default Finish option applies only to the interactive wizard.
  !define MUI_FINISHPAGE_RUN "$INSTDIR\${RELEASE_SUBDIR}\${DESKTOP_PROGRAM}"
  !define MUI_FINISHPAGE_RUN_FUNCTION LaunchInstalledDesktop
!endif
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Thai"

LangString SetupFailed ${LANG_ENGLISH} "Setup could not activate this version. Close lnwjud and its MCP adapters before retrying. See the installation details."
LangString SetupFailed ${LANG_THAI} "ติดตั้งรุ่นนี้ไม่สำเร็จ กรุณาปิด lnwjud และตัวเชื่อม MCP แล้วลองอีกครั้ง ดูข้อมูลในรายละเอียดการติดตั้ง"
LangString StopRunning ${LANG_ENGLISH} "lnwjud or its MCP adapters are running. Stop them and continue with the installation?"
LangString StopRunning ${LANG_THAI} "lnwjud หรือตัวเชื่อม MCP กำลังทำงานอยู่ ต้องการหยุดและติดตั้งต่อหรือไม่?"
LangString RollbackFailed ${LANG_ENGLISH} "The previous installation could not be restored. Close lnwjud and verify the rollback files before retrying."
LangString RollbackFailed ${LANG_THAI} "ย้อนกลับไม่สำเร็จ กรุณาปิด lnwjud และตรวจสอบไฟล์สำรองก่อนลองอีกครั้ง"
LangString WrongPath ${LANG_ENGLISH} "Select the existing lnwjud installation folder for an in-place upgrade."
LangString WrongPath ${LANG_THAI} "เลือกโฟลเดอร์ที่ติดตั้ง lnwjud เดิมเพื่อลงทับ"
LangString MissingWebView ${LANG_ENGLISH} "Install the Microsoft Edge WebView2 Runtime and run lnwjud Setup again. An all-users installation requires the machine-wide runtime."
LangString MissingWebView ${LANG_THAI} "ติดตั้ง Microsoft Edge WebView2 Runtime แล้วเปิดตัวติดตั้ง lnwjud อีกครั้ง การติดตั้งสำหรับผู้ใช้ทุกคนต้องใช้ Runtime สำหรับทั้งเครื่อง"
LangString FinishLaunchFailed ${LANG_ENGLISH} "lnwjud was installed successfully, but could not be opened automatically. Open lnwjud from the Start menu or installation folder."
LangString FinishLaunchFailed ${LANG_THAI} "ติดตั้ง lnwjud สำเร็จแล้ว แต่ไม่สามารถเปิดโปรแกรมอัตโนมัติได้ กรุณาเปิด lnwjud จากเมนู Start หรือโฟลเดอร์ติดตั้ง"

LangString ScopeTitle ${LANG_ENGLISH} "Choose who can use lnwjud"
LangString ScopeTitle ${LANG_THAI} "เลือกผู้ใช้ที่สามารถใช้งาน lnwjud"
LangString ScopeDescription ${LANG_ENGLISH} "Choose the installation scope for this computer."
LangString ScopeDescription ${LANG_THAI} "เลือกขอบเขตการติดตั้งบนคอมพิวเตอร์เครื่องนี้"
LangString CurrentUserOption ${LANG_ENGLISH} "Install for me only (Current User)"
LangString CurrentUserOption ${LANG_THAI} "ติดตั้งสำหรับฉันเท่านั้น (Current User)"
LangString AllUsersOption ${LANG_ENGLISH} "Install for all users (requires administrator permission)"
LangString AllUsersOption ${LANG_THAI} "ติดตั้งสำหรับผู้ใช้ทุกคน (ต้องใช้สิทธิ์ผู้ดูแลระบบ)"
LangString ExistingScope ${LANG_ENGLISH} "This upgrade keeps the existing installation scope and folder. To change scope, uninstall first while keeping your application data."
LangString ExistingScope ${LANG_THAI} "การอัปเกรดจะใช้ขอบเขตและโฟลเดอร์เดิม หากต้องการเปลี่ยนขอบเขต ให้ถอนการติดตั้งโดยเก็บข้อมูลแอปไว้ก่อน"
LangString TasksTitle ${LANG_ENGLISH} "Choose installation options"
LangString TasksTitle ${LANG_THAI} "เลือกตัวเลือกการติดตั้ง"
LangString TasksDescription ${LANG_ENGLISH} "Setup remembers your shortcut choices for future updates."
LangString TasksDescription ${LANG_THAI} "โปรแกรมติดตั้งจะจำตัวเลือกทางลัดไว้สำหรับการอัปเดตครั้งต่อไป"
!ifndef FIXTURE_INSTALL_DIR
  LangString ServiceOption ${LANG_ENGLISH} "Install or repair LnwjudContainment for all users (requires administrator permission)"
  LangString ServiceOption ${LANG_THAI} "ติดตั้งหรือซ่อมแซม LnwjudContainment สำหรับทั้งเครื่อง (ต้องใช้สิทธิ์ผู้ดูแลระบบ)"
  LangString ServiceExplanation ${LANG_ENGLISH} "Only you can use this copy of lnwjud. Managed commands need this shared service in Program Files. You can decline the admin prompt and still install the app."
  LangString ServiceExplanation ${LANG_THAI} "แอปนี้ยังติดตั้งสำหรับคุณเท่านั้น คำสั่งที่ต้องควบคุมโปรเซสใช้บริการส่วนกลางใน Program Files หากปฏิเสธสิทธิ์ผู้ดูแลระบบก็ยังติดตั้งแอปได้"
  LangString MachineService ${LANG_ENGLISH} "Setup installs or repairs LnwjudContainment for managed commands when you install lnwjud under Program Files."
  LangString MachineService ${LANG_THAI} "เมื่อติดตั้ง lnwjud ใน Program Files โปรแกรมติดตั้งจะติดตั้งหรือซ่อมแซมบริการ LnwjudContainment สำหรับคำสั่งที่ต้องควบคุมโปรเซส"
  LangString ServiceAppOnly ${LANG_ENGLISH} "lnwjud is installed for you. Managed commands still require LnwjudContainment."
  LangString ServiceAppOnly ${LANG_THAI} "ติดตั้ง lnwjud สำหรับคุณแล้ว คำสั่งที่ต้องควบคุมโปรเซสยังต้องใช้ LnwjudContainment"
  LangString ServiceStoreUnsafe ${LANG_ENGLISH} "Setup could not verify the permissions on %ProgramData%\lnwjud-containment. Service setup stopped and the folder was left unchanged. Ask an administrator to check the folder and its permissions before running Setup again."
  LangString ServiceStoreUnsafe ${LANG_THAI} "ตัวติดตั้งตรวจสอบสิทธิ์ของ %ProgramData%\lnwjud-containment ไม่ผ่าน จึงหยุดติดตั้งบริการและเก็บข้อมูลในโฟลเดอร์ไว้ตามเดิม ให้ผู้ดูแลระบบตรวจสอบโฟลเดอร์และสิทธิ์ก่อนติดตั้งอีกครั้ง"
  LangString ServiceNotConfirmed ${LANG_ENGLISH} "lnwjud is installed for you. Setup could not confirm administrator approval or complete service setup. Managed commands require LnwjudContainment. To retry, run Setup again and approve the service installation."
  LangString ServiceNotConfirmed ${LANG_THAI} "ติดตั้ง lnwjud สำหรับคุณแล้ว แต่ไม่ได้รับการยืนยันสิทธิ์ผู้ดูแลระบบหรือติดตั้งบริการไม่สำเร็จ คำสั่งที่ต้องควบคุมโปรเซสต้องใช้ LnwjudContainment หากต้องการลองอีกครั้ง ให้เปิดตัวติดตั้งและอนุมัติการติดตั้งบริการ"
!endif
LangString DesktopOption ${LANG_ENGLISH} "Create a desktop shortcut"
LangString DesktopOption ${LANG_THAI} "สร้างทางลัดบนเดสก์ท็อป"
LangString StartMenuOption ${LANG_ENGLISH} "Create a Start Menu shortcut"
LangString StartMenuOption ${LANG_THAI} "สร้างทางลัดในเมนู Start"
LangString ElevationFailed ${LANG_ENGLISH} "Administrator permission was not granted. No installation changes were made. Run Setup again to retry or choose Current User for a new installation."
LangString ElevationFailed ${LANG_THAI} "ไม่ได้รับสิทธิ์ผู้ดูแลระบบ จึงยังไม่มีการเปลี่ยนแปลงการติดตั้ง กรุณาเปิดตัวติดตั้งอีกครั้ง หรือเลือก Current User สำหรับการติดตั้งใหม่"

!ifdef TRIAL_BUILD
  !define MUI_WELCOMEPAGE_TITLE "lnwjud ${APP_VERSION} trial"
  !define MUI_WELCOMEPAGE_TEXT "Local trial build for installation and UI testing on this machine.$\r$\n$\r$\nThis build is not a published release and does not yet include the full native parity gate.$\r$\n$\r$\nรุ่นทดลองในเครื่องนี้สำหรับตรวจการติดตั้งและหน้าจอเท่านั้น ยังไม่ใช่รุ่นเผยแพร่"
!endif

!macro OwnSetup
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\lnwjud-Setup-${PRODUCT_ID}") p .r0 ?e'
  Pop $1
  ${If} $0 P= 0
  ${OrIf} $1 = 183
    SetErrorLevel 32
    Abort
  ${EndIf}
  StrCpy $Mutex $0
!macroend

!macro DetectInstallation hive scope view match
  ${If} $LegacyPath == ""
    SetRegView ${view}
    ReadRegStr $0 ${hive} "${UNINSTALL_KEY}" "DisplayVersion"
    ${If} $0 != ""
      StrCpy $R0 $0
      ReadRegStr $R1 ${hive} "${LOCATION_KEY}" "InstallLocation"
      ${If} $R1 == ""
        ReadRegStr $R1 ${hive} "${UNINSTALL_KEY}" "InstallLocation"
      ${EndIf}
      ${If} $R1 == ""
        ; Very old installers only registered their uninstaller command.
        ReadRegStr $1 ${hive} "${UNINSTALL_KEY}" "UninstallString"
        StrCpy $2 $1 1
        ${If} $2 == '$\"'
          StrCpy $3 1
          ${Do}
            StrCpy $2 $1 1 $3
            ${IfThen} $2 == "" ${|} ${ExitDo} ${|}
            ${If} $2 == '$\"'
              IntOp $3 $3 - 1
              StrCpy $1 $1 $3 1
              ${GetParent} "$1" $R1
              ${ExitDo}
            ${EndIf}
            IntOp $3 $3 + 1
          ${Loop}
        ${EndIf}
      ${EndIf}
      StrCpy $2 $R1 1 -1
      ${If} $2 == "\"
        StrLen $3 $R1
        ${If} $3 > 3
          IntOp $3 $3 - 1
          StrCpy $R1 $R1 $3
        ${EndIf}
      ${EndIf}
      ${If} $R1 == ""
        ${If} "${match}" == ""
          DetailPrint "The existing Windows registration does not identify an install folder."
          IfSilent +2
          MessageBox MB_ICONSTOP|MB_OK "$(SetupFailed)"
          SetErrorLevel 5
          Abort
        ${EndIf}
      ${Else}
        ${If} "${match}" == ""
        ${OrIf} $R1 == "${match}"
          StrCpy $LegacyVersion $R0
          StrCpy $LegacyPath $R1
          StrCpy $Scope "${scope}"
          StrCpy $RegistryView "${view}"
        ${EndIf}
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro SelectViews
  ${If} $RegistryView == "32"
    SetRegView 32
  ${Else}
    SetRegView 64
  ${EndIf}
  ${If} $Scope == "all"
    SetShellVarContext all
  ${Else}
    SetShellVarContext current
  ${EndIf}
  !ifdef FIXTURE_INSTALL_DIR
    StrCpy $Programs "$INSTDIR\Fixture Programs"
    StrCpy $DesktopFolder "$INSTDIR\Fixture Desktop"
  !else
    StrCpy $Programs "$SMPROGRAMS"
    StrCpy $DesktopFolder "$DESKTOP"
  !endif
!macroend

; A runas handoff has already collected these choices in the initiating user's
; wizard. It must not offer a second scope change under the administrator's SID.
Function SkipElevatedPage
  ${If} $ScopeElevation == "yes"
    Abort
  ${EndIf}
FunctionEnd

Function ScopePageCreate
  Call SkipElevatedPage
  !insertmacro MUI_HEADER_TEXT "$(ScopeTitle)" "$(ScopeDescription)"
  nsDialogs::Create 1018
  Pop $OptionsDialog
  ${If} $OptionsDialog == error
    Abort
  ${EndIf}
  ${NSD_CreateRadioButton} 0 12u 100% 16u "$(CurrentUserOption)"
  Pop $CurrentUserRadio
  ${NSD_CreateRadioButton} 0 40u 100% 24u "$(AllUsersOption)"
  Pop $AllUsersRadio
  ${If} $Scope == "all"
    ${NSD_Check} $AllUsersRadio
  ${Else}
    ${NSD_Check} $CurrentUserRadio
  ${EndIf}
  ${If} $LegacyPath != ""
    EnableWindow $CurrentUserRadio 0
    EnableWindow $AllUsersRadio 0
    ${NSD_CreateLabel} 0 80u 100% 48u "$(ExistingScope)"
    Pop $0
  ${EndIf}
  !ifdef FIXTURE_INSTALL_DIR
    EnableWindow $CurrentUserRadio 0
    EnableWindow $AllUsersRadio 0
  !endif
  nsDialogs::Show
FunctionEnd

Function ScopePageLeave
  ${If} $LegacyPath != ""
    Return
  ${EndIf}
  !ifdef FIXTURE_INSTALL_DIR
    Return
  !endif
  ${NSD_GetState} $AllUsersRadio $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $Scope "all"
    ${If} $INSTDIR == "${DEFAULT_INSTALL_DIR}"
      StrCpy $INSTDIR "$PROGRAMFILES64\lnwjud"
    ${EndIf}
  ${Else}
    StrCpy $Scope "user"
    ${If} $INSTDIR == "$PROGRAMFILES64\lnwjud"
      StrCpy $INSTDIR "${DEFAULT_INSTALL_DIR}"
    ${EndIf}
  ${EndIf}
FunctionEnd

Function TasksPageCreate
  Call SkipElevatedPage
  !insertmacro MUI_HEADER_TEXT "$(TasksTitle)" "$(TasksDescription)"
  nsDialogs::Create 1018
  Pop $OptionsDialog
  ${If} $OptionsDialog == error
    Abort
  ${EndIf}
  ${NSD_CreateCheckbox} 0 12u 100% 20u "$(DesktopOption)"
  Pop $DesktopCheckbox
  ${NSD_SetState} $DesktopCheckbox $CreateDesktop
  ${NSD_CreateCheckbox} 0 40u 100% 20u "$(StartMenuOption)"
  Pop $StartMenuCheckbox
  ${NSD_SetState} $StartMenuCheckbox $CreateStartMenu
  !ifndef FIXTURE_INSTALL_DIR
    ${If} $Scope == "user"
      ${NSD_CreateCheckbox} 0 62u 100% 26u "$(ServiceOption)"
      Pop $ServiceCheckbox
      ${If} $RequestService != "0"
        ${NSD_Check} $ServiceCheckbox
      ${EndIf}
      ${NSD_CreateLabel} 10u 91u 95% 46u "$(ServiceExplanation)"
    ${Else}
      ${NSD_CreateLabel} 0 67u 100% 52u "$(MachineService)"
    ${EndIf}
    Pop $0
  !endif
  nsDialogs::Show
FunctionEnd

Function TasksPageLeave
  ${NSD_GetState} $DesktopCheckbox $CreateDesktop
  ${NSD_GetState} $StartMenuCheckbox $CreateStartMenu
  !ifndef FIXTURE_INSTALL_DIR
    ${If} $Scope == "user"
      ${NSD_GetState} $ServiceCheckbox $RequestService
    ${EndIf}
  !endif
FunctionEnd

; Query the effective process token, not Administrators group membership:
; a split-token administrator running Current User setup is still unelevated.
!macro ReadTokenElevation output
  Push $3
  Push $4
  Push $5
  Push $6
  StrCpy ${output} 0
  System::Call 'advapi32::OpenProcessToken(p -1, i 0x0008, *p .r3) i .r4'
  ${If} $4 != 0
    StrCpy $5 0
    System::Call 'advapi32::GetTokenInformation(p r3, i 20, *i .r5, i 4, *i .r4) i .r6'
    System::Call 'kernel32::CloseHandle(p r3)'
    ${If} $6 != 0
    ${AndIf} $5 != 0
      StrCpy ${output} 1
    ${EndIf}
  ${EndIf}
  Pop $6
  Pop $5
  Pop $4
  Pop $3
!macroend

; The verified StdUtils plugin keeps the original process alive until the
; elevated installer finishes, including its exit code for silent update callers.
; Release our mutex before spawning; the child reacquires it before any mutation.
!macro ElevateSelectedScope executable
  !ifndef FIXTURE_INSTALL_DIR
    ${If} $Scope == "all"
      !insertmacro ReadTokenElevation $0
      ${If} $0 != 1
        System::Call 'kernel32::CloseHandle(p $Mutex)'
        StrCpy $Mutex 0
        Push "${executable}"
        Push "runas"
        Push "$ElevationArguments"
        StdUtils::ExecShellWaitEx /NOUNLOAD
        Pop $0
        Pop $1
        ${If} $0 == "ok"
          Push $1
          StdUtils::WaitForProcEx /NOUNLOAD
          Pop $2
          ${If} $2 == "error"
            StrCpy $2 5
          ${EndIf}
          SetErrorLevel $2
          Quit
        ${EndIf}
        IfSilent +2
        MessageBox MB_ICONSTOP|MB_OK "$(ElevationFailed)"
        SetErrorLevel 5
        Abort
      ${EndIf}
    ${EndIf}
  !endif
!macroend

Function RequireSelectedScope
  StrCpy $ElevationArguments "/allusers /scope-elevated /desktopshortcut=$CreateDesktop /startmenushortcut=$CreateStartMenu /setup-language=$LANGUAGE"
  IfSilent 0 +2
    StrCpy $ElevationArguments "$ElevationArguments /S"
  ${If} $UpdateRoot != ""
    StrCpy $ElevationArguments "$ElevationArguments /oneclick-update"
  ${EndIf}
  ${If} $LegacyUpdaterRelaunch == "yes"
    StrCpy $ElevationArguments "$ElevationArguments --updated --force-run"
  ${EndIf}
  ; NSIS requires /D= last, with the path (including spaces) left unquoted.
  StrCpy $ElevationArguments "$ElevationArguments /D=$INSTDIR"
  !insertmacro ElevateSelectedScope "$EXEPATH"
FunctionEnd

!ifndef FIXTURE_INSTALL_DIR
  !include "shared-containment.nsh"
!endif

Function .onInit
  !ifndef FIXTURE_INSTALL_DIR
    Call HandleSharedServiceCommand
  !endif
  !insertmacro OwnSetup
  StrCpy $Scope "user"
  StrCpy $RegistryView "64"
  StrCpy $ReceiptCreated "no"
  ; Capture /D before either the fixture or registry can change $INSTDIR.
  StrCpy $UpdateRoot ""
  StrCpy $LegacyUpdaterRelaunch "no"
  StrCpy $ScopeElevation "no"
  StrCpy $CreateDesktop "1"
  StrCpy $CreateStartMenu "1"
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/scope-elevated" $1
  ${IfNot} ${Errors}
    StrCpy $ScopeElevation "yes"
    !insertmacro ReadTokenElevation $1
    ${If} $1 != 1
      SetErrorLevel 5
      Abort
    ${EndIf}
  ${EndIf}
  ClearErrors
  ${GetOptions} $0 "/oneclick-update" $1
  ${IfNot} ${Errors}
    IfSilent +3
    SetErrorLevel 5
    Abort
    StrCpy $UpdateRoot "$INSTDIR"
  ${EndIf}
  !ifdef FIXTURE_INSTALL_DIR
    StrCpy $INSTDIR "${FIXTURE_INSTALL_DIR}"
    !ifdef FIXTURE_ALL_USERS
      StrCpy $Scope "all"
      !insertmacro DetectInstallation HKLM all 64 ""
    !else
      !insertmacro DetectInstallation HKCU user 64 ""
    !endif
    ${If} $LegacyPath != ""
    ${AndIf} $LegacyPath != "${FIXTURE_INSTALL_DIR}"
      SetErrorLevel 5
      Abort
    ${EndIf}
  !else
    ${If} $ScopeElevation == "yes"
      ; A credential prompt can change HKCU. The selected machine root must
      ; never fall back to the administrator account's per-user installation.
      StrCpy $Scope "all"
      !insertmacro DetectInstallation HKLM all 64 "$INSTDIR"
      !insertmacro DetectInstallation HKLM all 32 "$INSTDIR"
      !insertmacro DetectInstallation HKLM all 64 ""
      !insertmacro DetectInstallation HKLM all 32 ""
      ${If} $LegacyPath != ""
      ${AndIf} $LegacyPath != $INSTDIR
        SetErrorLevel 5
        Abort
      ${EndIf}
    ${Else}
    ; When /D= (or UpdateRoot) targets a specific path, match that exact
    ; installation across HKCU and HKLM before falling back to hive order.
    ${If} $INSTDIR != ""
      !insertmacro DetectInstallation HKCU user 64 "$INSTDIR"
      !insertmacro DetectInstallation HKCU user 32 "$INSTDIR"
      !insertmacro DetectInstallation HKLM all 64 "$INSTDIR"
      !insertmacro DetectInstallation HKLM all 32 "$INSTDIR"
    ${EndIf}
    !insertmacro DetectInstallation HKCU user 64 ""
    !insertmacro DetectInstallation HKCU user 32 ""
    !insertmacro DetectInstallation HKLM all 64 ""
    !insertmacro DetectInstallation HKLM all 32 ""
    ${If} $LegacyPath == ""
      ${GetParameters} $0
      ${GetOptions} $0 "/allusers" $1
      ${IfNot} ${Errors}
        StrCpy $Scope "all"
        ; `/D=` is an explicit target and must survive `/allusers`; only the
        ; folder NSIS would have picked on its own moves to Program Files.
        ${If} $INSTDIR == "${DEFAULT_INSTALL_DIR}"
          StrCpy $INSTDIR "$PROGRAMFILES64\lnwjud"
        ${EndIf}
      ${EndIf}
    ${EndIf}
    ${EndIf}
    ${If} $ScopeElevation == "yes"
      ${GetParameters} $0
      ClearErrors
      ${GetOptions} $0 "/setup-language=" $1
      ${If} $1 == ${LANG_ENGLISH}
      ${OrIf} $1 == ${LANG_THAI}
        StrCpy $LANGUAGE $1
      ${EndIf}
    ${Else}
      IfSilent skip_setup_language
      !insertmacro MUI_LANGDLL_DISPLAY
      skip_setup_language:
    ${EndIf}
  !endif
  ; Never turn an explicit one-click update into a fresh install or redirect
  ; it to a different registration, even with an elevated Windows account.
  ${If} $UpdateRoot != ""
    ${If} $LegacyPath == ""
    ${OrIf} $LegacyPath != $UpdateRoot
      SetErrorLevel 5
      Abort
    ${EndIf}
  ${EndIf}
  ${If} $LegacyPath != ""
    StrCpy $INSTDIR "$LegacyPath"
  ${EndIf}
  !ifdef DESKTOP_PAYLOAD
    Push "updated"
    StdUtils::TestParameter /NOUNLOAD
    Pop $0
    ${If} $0 == "true"
      ; The electron-updater handoff is an upgrade of an existing 5.x install.
      StrCpy $0 $LegacyVersion 2
      ${If} $LegacyPath == ""
      ${OrIf} $0 != "5."
        SetErrorLevel 5
        Abort
      ${EndIf}
      IfSilent +3
      SetErrorLevel 5
      Abort
      Push "force-run"
      StdUtils::TestParameter /NOUNLOAD
      Pop $0
      ${If} $0 == "true"
        StrCpy $LegacyUpdaterRelaunch "yes"
      ${EndIf}
    ${EndIf}
  !endif
  !insertmacro SelectViews
  ReadRegStr $0 SHCTX "${UNINSTALL_KEY}" "CreateDesktopShortcut"
  ${If} $0 == "0"
    StrCpy $CreateDesktop "0"
  ${EndIf}
  ReadRegStr $0 SHCTX "${UNINSTALL_KEY}" "CreateStartMenuShortcut"
  ${If} $0 == "0"
    StrCpy $CreateStartMenu "0"
  ${EndIf}
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/desktopshortcut=" $1
  ${IfNot} ${Errors}
    ${If} $1 != "0"
    ${AndIf} $1 != "1"
      SetErrorLevel 5
      Abort
    ${EndIf}
    StrCpy $CreateDesktop $1
  ${EndIf}
  ClearErrors
  ${GetOptions} $0 "/startmenushortcut=" $1
  ${IfNot} ${Errors}
    ${If} $1 != "0"
    ${AndIf} $1 != "1"
      SetErrorLevel 5
      Abort
    ${EndIf}
    StrCpy $CreateStartMenu $1
  ${EndIf}
FunctionEnd

!ifdef DESKTOP_PAYLOAD
Function RequireWebView
  ; https://learn.microsoft.com/microsoft-edge/webview2/concepts/distribution
  SetRegView 32
  ReadRegStr $0 HKLM "${WEBVIEW2_KEY}" "pv"
  ${If} $Scope == "user"
    ${If} $0 == ""
    ${OrIf} $0 == "0.0.0.0"
      ReadRegStr $0 HKCU "${WEBVIEW2_KEY}" "pv"
    ${EndIf}
  ${EndIf}
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    DetailPrint "$(MissingWebView)"
    IfSilent +2
    MessageBox MB_ICONSTOP|MB_OK "$(MissingWebView)"
    SetErrorLevel 5
    Abort
  ${EndIf}
FunctionEnd
!endif

!macro RecordValue name receipt failure
  ClearErrors
  ReadRegStr $0 SHCTX "${UNINSTALL_KEY}" "${name}"
  ${If} ${Errors}
    ClearErrors
    WriteINIStr "${receipt}" "Present" "${name}" "0"
  ${Else}
    WriteINIStr "${receipt}" "Present" "${name}" "1"
    WriteINIStr "${receipt}" "Registry" "${name}" "$0"
  ${EndIf}
  IfErrors ${failure}
!macroend

!macro RestoreValue name receipt
  ReadINIStr $1 "${receipt}" "Present" "${name}"
  ${If} $1 == "1"
    ReadINIStr $0 "${receipt}" "Registry" "${name}"
    WriteRegStr SHCTX "${UNINSTALL_KEY}" "${name}" "$0"
  ${Else}
    ClearErrors
    DeleteRegValue SHCTX "${UNINSTALL_KEY}" "${name}"
    ClearErrors
  ${EndIf}
!macroend

!macro Rollback
  ReadINIStr $0 "$Receipt" "Install" "Legacy"
  ${If} $0 == "yes"
    !insertmacro RestoreValue "DisplayName" "$Receipt"
    !insertmacro RestoreValue "DisplayVersion" "$Receipt"
    !insertmacro RestoreValue "DisplayIcon" "$Receipt"
    !insertmacro RestoreValue "InstallLocation" "$Receipt"
    !insertmacro RestoreValue "Publisher" "$Receipt"
    !insertmacro RestoreValue "UninstallString" "$Receipt"
    !insertmacro RestoreValue "QuietUninstallString" "$Receipt"
    !insertmacro RestoreValue "CreateDesktopShortcut" "$Receipt"
    !insertmacro RestoreValue "CreateStartMenuShortcut" "$Receipt"
  ${Else}
    DeleteRegKey SHCTX "${UNINSTALL_KEY}"
  ${EndIf}
  Delete "$Programs\lnwjud.lnk"
  ReadINIStr $0 "$Receipt" "Install" "Shortcut"
  ${If} $0 == "yes"
    CopyFiles /SILENT /FILESONLY "$INSTDIR\native\rollback\lnwjud.lnk" "$Programs"
  ${EndIf}
  Delete "$DesktopFolder\lnwjud.lnk"
  ReadINIStr $0 "$Receipt" "Install" "DesktopShortcut"
  ${If} $0 == "yes"
    CopyFiles /SILENT /FILESONLY "$INSTDIR\native\rollback\desktop\lnwjud.lnk" "$DesktopFolder"
  ${EndIf}
!macroend

!macro SetupTrace message
  DetailPrint "${message}"
  ClearErrors
  FileOpen $9 "$SetupLog" a
  ${IfNot} ${Errors}
    FileSeek $9 0 END
    FileWrite $9 "${message}$\r$\n"
    FileClose $9
  ${EndIf}
  ClearErrors
!macroend

!macro SaveAttemptFile folder name backup
  ClearErrors
  CreateDirectory "$PLUGINSDIR\attempt\${backup}"
  IfErrors setup_failed
  ${If} ${FileExists} "${folder}\${name}"
    CopyFiles /SILENT /FILESONLY "${folder}\${name}" "$PLUGINSDIR\attempt\${backup}"
    IfErrors setup_failed
  ${EndIf}
!macroend

!macro RestoreAttemptFile folder name backup
  ClearErrors
  ${If} ${FileExists} "$PLUGINSDIR\attempt\${backup}\${name}"
    CopyFiles /SILENT /FILESONLY "$PLUGINSDIR\attempt\${backup}\${name}" "${folder}"
    IfErrors attempt_restore_failed
  ${Else}
    ${If} ${FileExists} "${folder}\${name}"
      Delete "${folder}\${name}"
      IfErrors attempt_restore_failed
    ${EndIf}
  ${EndIf}
!macroend

; A release slot is installer-owned only where Setup itself wrote a file: the
; runtime image, the legacy `lnwjud-native.exe` and the two license files.
; Everything inside `desktop\` is proven by the slot's own payload manifest, and
; only `--prune-windows-release` reads that manifest - so this sweep never
; recurses into the tree. `RMDir /r` on the slot root or on `desktop\` deleted a
; user file the fixture plants beside the payload, and a rollback then failed
; its own "outside the package inventory" assertion; a non-recursive `RMDir`
; leaves both the file and its folder in place. `desktop-manifest.json` stays
; too: a sweep that could not delete a locked payload file must leave the
; manifest for the next attempt to verify against.
!macro RemoveSlotPayload slot
  Delete "${slot}\lnwjud-runtime.exe"
  Delete "${slot}\lnwjud-native.exe"
  Delete "${slot}\LICENSE-lnwjud.txt"
  Delete "${slot}\LICENSE-Prompt.txt"
  RMDir "${slot}\desktop"
  RMDir "${slot}"
!macroend

; A failed attempt that created the uninstall receipt must not leave it behind.
; It describes an installation that does not exist, and `have_backup` refuses
; every later retry that picks a different scope or registry view - so the
; directory could never be installed again. The STDIO receipt goes with it:
; `RestoreAttemptFile` already put the launcher back, so nothing references it.
!macro DiscardAttemptReceipt
  ${If} $ReceiptCreated == "yes"
    ClearErrors
    Delete "$Receipt"
    Delete "$Receipt.new"
    RMDir /r "$INSTDIR\native\rollback"
    ClearErrors
    StrCpy $ReceiptCreated "no"
  ${EndIf}
!macroend

Section "Install lnwjud"
  Call RequireSelectedScope
  StrCpy $FailureStep "initialization"
  StrCpy $SetupLog "$TEMP\lnwjud-setup.log"
  !ifdef FIXTURE_INSTALL_DIR
    ${If} $INSTDIR != "${FIXTURE_INSTALL_DIR}"
      SetErrorLevel 5
      Abort
    ${EndIf}
  !endif
  ${If} $LegacyPath != ""
  ${AndIf} $LegacyPath != $INSTDIR
    IfSilent +2
    MessageBox MB_ICONSTOP|MB_OK "$(WrongPath)"
    SetErrorLevel 5
    Abort
  ${EndIf}
  !ifdef DESKTOP_PAYLOAD
    Call RequireWebView
  !endif
  !insertmacro SelectViews
  InitPluginsDir
  SetOutPath "$PLUGINSDIR\payload"
  File /oname=lnwjud-runtime.exe "${RUNTIME_EXE}"
  !ifdef DESKTOP_PAYLOAD
    File /oname=desktop-manifest.json "${DESKTOP_MANIFEST}"
    SetOutPath "$PLUGINSDIR\payload\desktop"
    File /r "${DESKTOP_PAYLOAD}\*"
    File /oname=lnwjud-build.json "${DESKTOP_BUILD_INFO}"
  !else
    File /oname=lnwjud-native.exe "${DESKTOP_EXE}"
    !ifdef CONTAINMENT_EXE
      SetOutPath "${CONTAINMENT_SOURCE}"
      File /oname=lnwjud-containment.exe "${CONTAINMENT_EXE}"
      File /oname=lnwjud-containment-pin.node "${CONTAINMENT_PIN}"
      File /oname=manifest.json "${CONTAINMENT_MANIFEST}"
    !endif
  !endif
  IfFileExists "$INSTDIR\*.*" 0 install_payload
  nsExec::ExecToLog '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --check-windows-install-idle "$INSTDIR"'
  Pop $0
  StrCmp $0 "0" install_payload
  IfSilent 0 prompt_stop_running
    ; Allow an exiting Desktop/updater handoff (e.g. legacy 5.x electron-updater
    ; quit race) up to 15 seconds to finish releasing installation locks.
    ; Fixture builds can acknowledge the actual busy observation. The
    ; standard-user test keeps its real MCP process alive until this marker
    ; exists; production Setup has no fixture observation code.
    !ifdef FIXTURE_INSTALL_DIR
      ${If} ${FileExists} "$INSTDIR\fixture-idle-wait-arm"
        ClearErrors
        FileOpen $9 "$INSTDIR\fixture-idle-wait-ready" w
        IfErrors setup_failed
        FileClose $9
      ${EndIf}
    !endif
    StrCpy $8 60
    wait_idle_loop:
      Sleep 250
      nsExec::ExecToLog '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --check-windows-install-idle "$INSTDIR"'
      Pop $0
      StrCmp $0 "0" install_payload
      IntOp $8 $8 - 1
      StrCmp $8 0 setup_failed
      Goto wait_idle_loop
  prompt_stop_running:
  MessageBox MB_YESNO|MB_ICONQUESTION "$(StopRunning)" IDNO setup_failed
    DetailPrint "Stopping running lnwjud and MCP processes under $INSTDIR"
    nsExec::ExecToLog '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --stop-windows-install-processes "$INSTDIR"'
    Pop $0
    StrCmp $0 "0" install_payload
    Goto setup_failed
  install_payload:
  !ifdef CONTAINMENT_EXE
    nsExec::ExecToLog '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --verify-windows-containment "${CONTAINMENT_SOURCE}"'
    Pop $0
    StrCmp $0 "0" containment_verified
    DetailPrint "verify-windows-containment exit code $0"
    FileOpen $9 "$TEMP\lnwjud-setup.log" a
    FileWrite $9 "verify-windows-containment exit code $0$\r$\n"
    FileClose $9
    Goto setup_failed
    containment_verified:
  !endif
  nsExec::ExecToLog '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --install-windows-payload "$PLUGINSDIR\payload" --install-root "$INSTDIR" --release-id ${RELEASE_ID} --runtime-sha ${RUNTIME_SHA} --desktop-sha ${DESKTOP_SHA}'
  Pop $0
  StrCmp $0 "0" payload_installed
  DetailPrint "install-windows-payload exit code $0"
  FileOpen $9 "$TEMP\lnwjud-setup.log" a
  FileWrite $9 "install-windows-payload exit code $0$\r$\n"
  FileClose $9
  Goto setup_failed
  payload_installed:
  StrCpy $SetupLog "$INSTDIR\native\setup-last.log"
  Delete "$SetupLog"
  !insertmacro SetupTrace "lnwjud Setup ${RELEASE_ID}: payload verified"
  StrCpy $FailureStep "license and uninstall receipt"

  SetOutPath "$INSTDIR\${RELEASE_SUBDIR}"
  ClearErrors
  File /oname=LICENSE-lnwjud.txt "${LNWJUD_LICENSE}"
  File /oname=LICENSE-Prompt.txt "${PROMPT_LICENSE}"
  IfErrors setup_failed

  StrCpy $Receipt "$INSTDIR\native\rollback.ini"
  IfFileExists "$Receipt" have_backup
  StrCpy $ReceiptCreated "yes"
  ClearErrors
  CreateDirectory "$INSTDIR\native\rollback"
  WriteINIStr "$Receipt.new" "Install" "Path" "$INSTDIR"
  WriteINIStr "$Receipt.new" "Install" "Scope" "$Scope"
  WriteINIStr "$Receipt.new" "Install" "RegistryView" "$RegistryView"
  ${If} $LegacyPath != ""
    WriteINIStr "$Receipt.new" "Install" "Legacy" "yes"
  ${Else}
    WriteINIStr "$Receipt.new" "Install" "Legacy" "no"
  ${EndIf}
  WriteINIStr "$Receipt.new" "Install" "Shortcut" "no"
  WriteINIStr "$Receipt.new" "Install" "DesktopShortcut" "no"
  IfErrors setup_failed
  IfFileExists "$Programs\lnwjud.lnk" 0 record_desktop
  CopyFiles /SILENT /FILESONLY "$Programs\lnwjud.lnk" "$INSTDIR\native\rollback"
  WriteINIStr "$Receipt.new" "Install" "Shortcut" "yes"
  IfErrors setup_failed
  record_desktop:
    IfFileExists "$DesktopFolder\lnwjud.lnk" 0 record_registry
    CreateDirectory "$INSTDIR\native\rollback\desktop"
    CopyFiles /SILENT /FILESONLY "$DesktopFolder\lnwjud.lnk" "$INSTDIR\native\rollback\desktop"
    WriteINIStr "$Receipt.new" "Install" "DesktopShortcut" "yes"
    IfErrors setup_failed
  record_registry:
    !insertmacro RecordValue "DisplayName" "$Receipt.new" setup_failed
    !insertmacro RecordValue "DisplayVersion" "$Receipt.new" setup_failed
    !insertmacro RecordValue "DisplayIcon" "$Receipt.new" setup_failed
    !insertmacro RecordValue "InstallLocation" "$Receipt.new" setup_failed
    !insertmacro RecordValue "Publisher" "$Receipt.new" setup_failed
    !insertmacro RecordValue "UninstallString" "$Receipt.new" setup_failed
    !insertmacro RecordValue "QuietUninstallString" "$Receipt.new" setup_failed
    !insertmacro RecordValue "CreateDesktopShortcut" "$Receipt.new" setup_failed
    !insertmacro RecordValue "CreateStartMenuShortcut" "$Receipt.new" setup_failed
    Rename "$Receipt.new" "$Receipt"
    IfErrors setup_failed

  have_backup:
    ReadINIStr $0 "$Receipt" "Install" "Path"
    StrCmp $0 $INSTDIR +2
    Goto setup_failed
    ReadINIStr $0 "$Receipt" "Install" "Scope"
    StrCmp $0 $Scope +2
    Goto setup_failed
    ReadINIStr $0 "$Receipt" "Install" "RegistryView"
    StrCmp $0 $RegistryView +2
    Goto setup_failed
    ; Permanent receipt is for uninstall only. Snapshot the version active
    ; immediately before this attempt, including native-to-native upgrades.
    StrCpy $FailureStep "save current activation"
    StrCpy $AttemptReceipt "$PLUGINSDIR\attempt\registry.ini"
    !insertmacro SaveAttemptFile "$Programs" "lnwjud.lnk" "programs"
    !insertmacro SaveAttemptFile "$DesktopFolder" "lnwjud.lnk" "desktop"
    !insertmacro SaveAttemptFile "$INSTDIR" "lnwjud-mcp-stdio.cmd" "root"
    !insertmacro SaveAttemptFile "$INSTDIR" "uninstall-native.exe" "root"
    !insertmacro RecordValue "DisplayName" "$AttemptReceipt" setup_failed
    !insertmacro RecordValue "DisplayVersion" "$AttemptReceipt" setup_failed
    !insertmacro RecordValue "DisplayIcon" "$AttemptReceipt" setup_failed
    !insertmacro RecordValue "InstallLocation" "$AttemptReceipt" setup_failed
    !insertmacro RecordValue "Publisher" "$AttemptReceipt" setup_failed
    !insertmacro RecordValue "UninstallString" "$AttemptReceipt" setup_failed
    !insertmacro RecordValue "QuietUninstallString" "$AttemptReceipt" setup_failed
    !insertmacro RecordValue "CreateDesktopShortcut" "$AttemptReceipt" setup_failed
    !insertmacro RecordValue "CreateStartMenuShortcut" "$AttemptReceipt" setup_failed
    StrCpy $FailureStep "write uninstaller and pending shortcuts"
    ClearErrors
    WriteUninstaller "$INSTDIR\uninstall-native.exe"
    IfErrors revert_activation
    ; Remove only staging links owned by previous Setup attempts, including
    ; a crashed attempt whose later retry opts out of creating shortcuts.
    Delete "$Programs\lnwjud-native-pending.lnk"
    Delete "$DesktopFolder\lnwjud-native-pending.lnk"
    ClearErrors
    SetOutPath "$INSTDIR\${RELEASE_SUBDIR}"
    ${If} $CreateStartMenu == "1"
      CreateDirectory "$Programs"
      IfErrors revert_activation
      CreateShortCut "$Programs\lnwjud-native-pending.lnk" "$INSTDIR\${RELEASE_SUBDIR}\${DESKTOP_PROGRAM}" "" "$INSTDIR\${RELEASE_SUBDIR}\${DESKTOP_PROGRAM}" 0
      IfErrors revert_activation
    ${EndIf}
    ${If} $CreateDesktop == "1"
      ClearErrors
      CreateDirectory "$DesktopFolder"
      IfErrors revert_activation
      CreateShortCut "$DesktopFolder\lnwjud-native-pending.lnk" "$INSTDIR\${RELEASE_SUBDIR}\${DESKTOP_PROGRAM}" "" "$INSTDIR\${RELEASE_SUBDIR}\${DESKTOP_PROGRAM}" 0
      IfErrors revert_activation
    ${EndIf}

    ; Test-only barrier: exercise a process that starts after the first idle
    ; check. Production Setup never accepts the fixture switch.
    !ifdef FIXTURE_INSTALL_DIR
      ${GetParameters} $0
      ClearErrors
      ${GetOptions} $0 "/fixture-pause-activation" $1
      ${IfNot} ${Errors}
        FileOpen $9 "$INSTDIR\fixture-activation-ready" w
        IfErrors revert_activation
        FileClose $9
        StrCpy $8 200
        ${Do}
          ${If} ${FileExists} "$INSTDIR\fixture-activation-continue"
            ${ExitDo}
          ${EndIf}
          Sleep 100
          IntOp $8 $8 - 1
          StrCmp $8 0 revert_activation
        ${Loop}
      ${EndIf}
    !endif
    ; A new writer could have started during staging. Do not force-stop it
    ; without its own shutdown acknowledgement, even in silent mode.
    StrCpy $FailureStep "recheck installation idle"
    nsExec::ExecToLog '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --check-windows-install-idle "$INSTDIR"'
    Pop $0
    StrCmp $0 "0" +2
    Goto revert_activation
    StrCpy $FailureStep "activate MCP launcher"
    nsExec::ExecToStack '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --activate-windows-stdio "$INSTDIR" --release-id ${RELEASE_ID}'
    Pop $0
    Pop $1
    StrCmp $0 "0" stdio_activated
    !insertmacro SetupTrace "activate-windows-stdio exit code $0: $1"
    Goto revert_activation
    stdio_activated:

    StrCpy $FailureStep "activate Start menu shortcut"
    ClearErrors
    ${If} $CreateStartMenu == "1"
    ${OrIf} $LegacyPath != ""
      ${If} ${FileExists} "$Programs\lnwjud.lnk"
        Delete "$Programs\lnwjud.lnk"
        IfErrors revert_activation
      ${EndIf}
    ${EndIf}
    ${If} $CreateStartMenu == "1"
      Rename "$Programs\lnwjud-native-pending.lnk" "$Programs\lnwjud.lnk"
      IfErrors revert_activation
    ${EndIf}
    StrCpy $FailureStep "activate Desktop shortcut"
    ClearErrors
    ${If} $CreateDesktop == "1"
    ${OrIf} $LegacyPath != ""
      ${If} ${FileExists} "$DesktopFolder\lnwjud.lnk"
        Delete "$DesktopFolder\lnwjud.lnk"
        IfErrors revert_activation
      ${EndIf}
    ${EndIf}
    ${If} $CreateDesktop == "1"
      Rename "$DesktopFolder\lnwjud-native-pending.lnk" "$DesktopFolder\lnwjud.lnk"
      IfErrors revert_activation
    ${EndIf}

    StrCpy $FailureStep "register installed version"
    ClearErrors
    WriteRegStr SHCTX "${UNINSTALL_KEY}" "DisplayName" "lnwjud"
    WriteRegStr SHCTX "${UNINSTALL_KEY}" "DisplayVersion" "${APP_VERSION}"
    WriteRegStr SHCTX "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${RELEASE_SUBDIR}\${DESKTOP_PROGRAM}"
    WriteRegStr SHCTX "${UNINSTALL_KEY}" "Publisher" "lnwjud"
    WriteRegStr SHCTX "${UNINSTALL_KEY}" "CreateDesktopShortcut" "$CreateDesktop"
    WriteRegStr SHCTX "${UNINSTALL_KEY}" "CreateStartMenuShortcut" "$CreateStartMenu"
    WriteRegStr SHCTX "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr SHCTX "${UNINSTALL_KEY}" "UninstallString" '$\"$INSTDIR\uninstall-native.exe$\"'
    WriteRegStr SHCTX "${UNINSTALL_KEY}" "QuietUninstallString" '$\"$INSTDIR\uninstall-native.exe$\" /S'
    IfErrors revert_activation
    !ifdef CONTAINMENT_EXE
      !ifndef FIXTURE_INSTALL_DIR
        Call SelectContainmentMode
        ${If} $ServiceMode == "owned"
          StrCpy $FailureStep "configure Windows containment service"
          nsExec::ExecToStack '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --install-windows-containment "$INSTDIR" --containment-source "${CONTAINMENT_SOURCE}"'
          Pop $0
          Pop $1
          StrCmp $0 "0" containment_installed
          !insertmacro SetupTrace "install-windows-containment exit code $0: $1"
          Call ClassifyServiceFailure
          Goto revert_activation
          containment_installed:
          ClearErrors
          WriteINIStr "$Receipt" "Install" "Containment" "yes"
        ${ElseIf} $ServiceMode == "shared"
          StrCpy $FailureStep "update shared Windows containment service"
          StrCpy $ServiceAction "install"
          Call ConfigureSharedService
          StrCmp $ServiceResult "0" 0 revert_activation
          WriteINIStr "$Receipt" "Install" "Containment" "shared"
        ${ElseIf} $ServiceMode == "request-shared"
          Call RequestSharedService
          ${If} $ServiceResult == "0"
            WriteINIStr "$Receipt" "Install" "Containment" "shared"
            !insertmacro SetupTrace "Shared Windows containment service installed or verified"
          ${Else}
            WriteINIStr "$Receipt" "Install" "Containment" "not-confirmed"
            !insertmacro SetupTrace "Shared Windows containment service was not confirmed (result $ServiceResult)"
            ${If} $ServiceResult == "${SERVICE_STORE_UNSAFE}"
              MessageBox MB_ICONEXCLAMATION|MB_OK "$(ServiceAppOnly)$\r$\n$\r$\n$(ServiceStoreUnsafe)"
            ${Else}
              MessageBox MB_ICONEXCLAMATION|MB_OK "$(ServiceNotConfirmed)"
            ${EndIf}
          ${EndIf}
        ${ElseIf} $Scope == "all"
          !insertmacro SetupTrace "Windows containment service skipped: $INSTDIR is outside $PROGRAMFILES64"
          WriteINIStr "$Receipt" "Install" "Containment" "no"
        ${Else}
          IfSilent service_skipped
          WriteINIStr "$Receipt" "Install" "Containment" "not-requested"
          service_skipped:
          !insertmacro SetupTrace "No shared Windows containment service change requested"
        ${EndIf}
        ClearErrors
      !endif
    !endif
    !ifdef FIXTURE_INSTALL_DIR
      ${GetParameters} $0
      ClearErrors
      ${GetOptions} $0 "/fixture-fail-activation" $1
      ${IfNot} ${Errors}
        StrCpy $FailureStep "injected fixture activation failure"
        Goto revert_activation
      ${EndIf}
    !endif
    Goto setup_done

  revert_activation:
    !insertmacro SetupTrace "Activation failed at: $FailureStep; restoring immediately previous version"
    !insertmacro RestoreAttemptFile "$INSTDIR" "lnwjud-mcp-stdio.cmd" "root"
    !insertmacro RestoreAttemptFile "$INSTDIR" "uninstall-native.exe" "root"
    !insertmacro RestoreAttemptFile "$Programs" "lnwjud.lnk" "programs"
    !insertmacro RestoreAttemptFile "$DesktopFolder" "lnwjud.lnk" "desktop"
    ${If} $LegacyPath == ""
      DeleteRegKey SHCTX "${UNINSTALL_KEY}"
      ClearErrors
    ${Else}
      !insertmacro RestoreValue "DisplayName" "$AttemptReceipt"
      IfErrors attempt_restore_failed
      !insertmacro RestoreValue "DisplayVersion" "$AttemptReceipt"
      IfErrors attempt_restore_failed
      !insertmacro RestoreValue "DisplayIcon" "$AttemptReceipt"
      IfErrors attempt_restore_failed
      !insertmacro RestoreValue "InstallLocation" "$AttemptReceipt"
      IfErrors attempt_restore_failed
      !insertmacro RestoreValue "Publisher" "$AttemptReceipt"
      IfErrors attempt_restore_failed
      !insertmacro RestoreValue "UninstallString" "$AttemptReceipt"
      IfErrors attempt_restore_failed
      !insertmacro RestoreValue "QuietUninstallString" "$AttemptReceipt"
      IfErrors attempt_restore_failed
      !insertmacro RestoreValue "CreateDesktopShortcut" "$AttemptReceipt"
      IfErrors attempt_restore_failed
      !insertmacro RestoreValue "CreateStartMenuShortcut" "$AttemptReceipt"
      IfErrors attempt_restore_failed
    ${EndIf}
    Delete "$Programs\lnwjud-native-pending.lnk"
    Delete "$DesktopFolder\lnwjud-native-pending.lnk"
    !insertmacro DiscardAttemptReceipt
    !insertmacro SetupTrace "Previous activation restored"
    Goto setup_failed
  attempt_restore_failed:
    !insertmacro SetupTrace "Activation rollback incomplete at $FailureStep"
    IfSilent +2
    MessageBox MB_ICONSTOP|MB_OK "$(RollbackFailed)$\r$\n$SetupLog"
    SetErrorLevel 6
    Abort
  setup_failed:
    !insertmacro DiscardAttemptReceipt
    !insertmacro SetupTrace "Setup failed: $FailureStep"
    StrCpy $0 "$(SetupFailed)"
    !ifndef FIXTURE_INSTALL_DIR
      ${If} $ServiceResult == "${SERVICE_STORE_UNSAFE}"
        !insertmacro SetupTrace "SERVICE_INSTALL_STORE_UNSAFE"
        StrCpy $0 "$(ServiceStoreUnsafe)"
      ${EndIf}
    !endif
    IfSilent +2
    MessageBox MB_ICONSTOP|MB_OK "$0$\r$\n$FailureStep$\r$\n$SetupLog"
    SetErrorLevel 5
    Abort
  setup_done:
    !insertmacro SetupTrace "Activation completed: ${RELEASE_ID}"
    ; Every step that can still refuse has passed, so superseded slots are now
    ; dead weight: the MCP launcher, the shortcuts and the registered
    ; uninstaller all belong to ${RELEASE_ID}. Keep exactly that slot, and the
    ; staging directory a killed earlier Setup left behind goes with the rest.
    FindFirst $4 $5 "$INSTDIR\native\releases\*.*"
    prune_slots:
      StrCmp $5 "" prune_slots_done
      ; NSIS `FindFirst` returns `.` and `..`, and `RMDir /r
      ; "$INSTDIR\native\releases\.."` deletes the whole `native\` tree -
      ; including the setup log written one line above and the release that was
      ; just activated - while Setup still exits 0.
      StrCmp $5 "." prune_slots_next
      StrCmp $5 ".." prune_slots_next
      StrCmp $5 "${RELEASE_ID}" prune_slots_next
      ; A superseded slot carries its own payload manifest, so the runtime
      ; deletes exactly the files that manifest vouches for and leaves anything
      ; a user kept in `desktop\` alone. A locked file only postpones the
      ; cleanup: the listing below still removes what it owns, and the next
      ; activation retries the payload.
      IfFileExists "$INSTDIR\native\releases\$5\desktop-manifest.json" 0 prune_slots_pruned
      nsExec::ExecToLog '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --prune-windows-release "$INSTDIR" --release-id "$5"'
      Pop $0
      StrCmp $0 "0" prune_slots_pruned
        !insertmacro SetupTrace "prune-windows-release $5 exit code $0"
      prune_slots_pruned:
      !insertmacro RemoveSlotPayload "$INSTDIR\native\releases\$5"
      prune_slots_next:
      FindNext $4 $5
      Goto prune_slots
    prune_slots_done:
    FindClose $4
    !ifndef FIXTURE_INSTALL_DIR
      StrCpy $0 $LegacyVersion 2
      ${If} $0 == "5."
        DetailPrint "Checking verified lnwjud 5.x updater downloads"
        nsExec::ExecToLog '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --clean-windows-legacy-update-cache'
        Pop $0
      ${EndIf}
    !endif
    !ifdef DESKTOP_PAYLOAD
      ${If} $LegacyUpdaterRelaunch == "yes"
        StrCpy $1 "--legacy-update-launch"
        !ifdef FIXTURE_INSTALL_DIR
          ${GetParent} "$INSTDIR" $2
          StrCpy $1 '$1 --data-root $\"$2\native profile$\" --legacy-profile $\"$2\legacy profile$\" --ready-file $\"$2\legacy-updater-ready$\"'
        !endif
        !ifdef FIXTURE_INSTALL_DIR
          ; The isolated fixture is started with a restricted basic-user token.
          ; Launch directly so the Desktop inherits that non-elevated context
          ; instead of depending on the runner's interactive shell.
          ClearErrors
          Exec '"$INSTDIR\${RELEASE_SUBDIR}\${DESKTOP_PROGRAM}" $1'
          IfErrors 0 fixture_relaunched
            !insertmacro SetupTrace "Installed ${RELEASE_ID}; the fixture Desktop launch failed"
            SetErrorLevel 7
          fixture_relaunched:
        !else
          ; Use the interactive shell rather than inheriting the installer's token.
          Push "$INSTDIR\${RELEASE_SUBDIR}\${DESKTOP_PROGRAM}"
          Push "open"
          Push "$1"
          StdUtils::ExecShellAsUser /NOUNLOAD
          Pop $0
          ${If} $0 != "ok"
            !insertmacro SetupTrace "Installed ${RELEASE_ID}; the interactive Desktop launch was not confirmed: $0"
            SetErrorLevel 7
          ${EndIf}
        !endif
      ${EndIf}
    !endif
SectionEnd

!ifndef FIXTURE_INSTALL_DIR
Function LaunchInstalledDesktop
  ; MUI invokes this only when Finish is clicked with Run selected. Never
  ; relaunch during a silent install: the update worker owns that lifecycle.
  IfSilent finish_launch_done
  ${If} $LegacyUpdaterRelaunch == "yes"
    Return
  ${EndIf}
  ; The elevated All Users child must not start the app with its own token.
  Push "$INSTDIR\${RELEASE_SUBDIR}\${DESKTOP_PROGRAM}"
  Push "open"
  Push ""
  StdUtils::ExecShellAsUser /NOUNLOAD
  Pop $0
  ${If} $0 != "ok"
    !insertmacro SetupTrace "Installed ${RELEASE_ID}; Finish page Desktop launch was not confirmed: $0"
    MessageBox MB_ICONEXCLAMATION|MB_OK "$(FinishLaunchFailed)"
  ${EndIf}
  finish_launch_done:
FunctionEnd
!endif

Function un.onInit
  !insertmacro OwnSetup
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/scope-elevated" $1
  ${IfNot} ${Errors}
    !insertmacro ReadTokenElevation $1
    ${If} $1 != 1
      SetErrorLevel 5
      Abort
    ${EndIf}
  ${EndIf}
  !ifdef FIXTURE_INSTALL_DIR
    ${If} $INSTDIR != "${FIXTURE_INSTALL_DIR}"
      SetErrorLevel 5
      Abort
    ${EndIf}
  !endif
  StrCpy $Receipt "$INSTDIR\native\rollback.ini"
  ReadINIStr $0 "$Receipt" "Install" "Path"
  ReadINIStr $Scope "$Receipt" "Install" "Scope"
  ReadINIStr $RegistryView "$Receipt" "Install" "RegistryView"
  ${If} $0 != $INSTDIR
    SetErrorLevel 5
    Abort
  ${EndIf}
  ; The original uninstaller is already running from NSIS's temporary copy.
  ; _?= keeps the selected root and avoids a second detached uninstaller process,
  ; allowing the unelevated parent to relay the actual uninstall exit code.
  StrCpy $ElevationArguments "/scope-elevated"
  IfSilent 0 +2
    StrCpy $ElevationArguments "$ElevationArguments /S"
  StrCpy $ElevationArguments "$ElevationArguments _?=$INSTDIR"
  !insertmacro ElevateSelectedScope "$EXEPATH"
  !insertmacro SelectViews
FunctionEnd

Section "Uninstall"
  ReadINIStr $0 "$Receipt" "Install" "Shortcut"
  ${If} $0 == "yes"
    IfFileExists "$INSTDIR\native\rollback\lnwjud.lnk" +2
    Goto rollback_failed
  ${EndIf}
  ReadINIStr $0 "$Receipt" "Install" "DesktopShortcut"
  ${If} $0 == "yes"
    IfFileExists "$INSTDIR\native\rollback\desktop\lnwjud.lnk" +2
    Goto rollback_failed
  ${EndIf}
  ; Every step that can still refuse - a running writer, a locked payload
  ; file - runs while the registration and the Autostart value exist, so the
  ; user can close the application and retry from Apps & Features.
  ClearErrors
  nsExec::ExecToLog '"$INSTDIR\${RELEASE_SUBDIR}\lnwjud-runtime.exe" --check-windows-install-idle "$INSTDIR"'
  Pop $0
  StrCmp $0 "0" 0 rollback_failed
  !ifdef DESKTOP_PAYLOAD
    ; A locked old release must leave the active desktop, launcher and service usable.
    FindFirst $4 $5 "$INSTDIR\native\releases\*.*"
    desktop_cleanup_slots:
      StrCmp $5 "" desktop_cleanup_slots_done
      StrCmp $5 "." desktop_cleanup_slots_next
      StrCmp $5 ".." desktop_cleanup_slots_next
      StrCmp $5 "${RELEASE_ID}" desktop_cleanup_slots_next
      IfFileExists "$INSTDIR\native\releases\$5\desktop-manifest.json" 0 desktop_cleanup_slots_next
      nsExec::ExecToLog '"$INSTDIR\${RELEASE_SUBDIR}\lnwjud-runtime.exe" --prune-windows-release "$INSTDIR" --release-id "$5"'
      Pop $0
      StrCmp $0 "0" desktop_cleanup_slots_next
      FindClose $4
      Goto rollback_failed
      desktop_cleanup_slots_next:
      FindNext $4 $5
      Goto desktop_cleanup_slots
    desktop_cleanup_slots_done:
    FindClose $4
  !endif
  nsExec::ExecToLog '"$INSTDIR\${RELEASE_SUBDIR}\lnwjud-runtime.exe" --restore-windows-stdio "$INSTDIR"'
  Pop $0
  StrCmp $0 "0" 0 rollback_failed
  !ifdef CONTAINMENT_EXE
    !ifndef FIXTURE_INSTALL_DIR
      ReadINIStr $0 "$Receipt" "Install" "Legacy"
      ReadINIStr $3 "$Receipt" "Install" "Containment"
      ${If} $3 == ""
        ; Older machine receipts predate the Containment field.
        StrCpy $3 "yes"
      ${EndIf}
      ${If} $Scope == "all"
      ${AndIf} $0 == "no"
      ${AndIf} $3 == "yes"
        nsExec::ExecToLog '"$INSTDIR\${RELEASE_SUBDIR}\lnwjud-runtime.exe" --uninstall-windows-containment "$INSTDIR"'
        Pop $0
        ${If} $0 != "0"
          nsExec::ExecToLog '"$INSTDIR\${RELEASE_SUBDIR}\lnwjud-runtime.exe" --activate-windows-stdio "$INSTDIR" --release-id ${RELEASE_ID}'
          Pop $0
          Goto rollback_failed
        ${EndIf}
      ${EndIf}
    !endif
  !endif
  !ifdef DESKTOP_PAYLOAD
    ; `lnwjud-runtime.exe` sits outside `desktop\`, so removing the payload is
    ; safe before Rollback drops the Apps & Features entry. A locked file must
    ; abort with the registration still present.
    IfFileExists "$INSTDIR\${RELEASE_SUBDIR}\desktop-manifest.json" 0 desktop_cleanup_done
    nsExec::ExecToLog '"$INSTDIR\${RELEASE_SUBDIR}\lnwjud-runtime.exe" --remove-windows-desktop-payload "$INSTDIR" --release-id ${RELEASE_ID} --manifest-sha ${DESKTOP_SHA}'
    Pop $0
    StrCmp $0 "0" 0 rollback_failed
    desktop_cleanup_done:
  !else
    Delete "$INSTDIR\${RELEASE_SUBDIR}\lnwjud-native.exe"
  !endif
  ; Nothing below can be refused by a running payload, so only now drop the
  ; startup entry and the registration/shortcuts.
  ClearErrors
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "lnwjud"
  ${IfNot} ${Errors}
    StrLen $1 '$\"$INSTDIR\'
    StrCpy $2 $0 $1
    ${If} $2 == '$\"$INSTDIR\'
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "lnwjud"
    ${EndIf}
  ${EndIf}
  ClearErrors
  !insertmacro Rollback
  IfErrors rollback_failed
  ; A 6.0.x upgrade leaves the slot it replaced on disk, so deleting only
  ; ${RELEASE_SUBDIR} would orphan ~100 MB per upgrade plus `native\` itself.
  FindFirst $4 $5 "$INSTDIR\native\releases\*.*"
  remove_slots:
    StrCmp $5 "" remove_slots_done
    StrCmp $5 "." remove_slots_next
    StrCmp $5 ".." remove_slots_next
    !insertmacro RemoveSlotPayload "$INSTDIR\native\releases\$5"
    remove_slots_next:
    FindNext $4 $5
    Goto remove_slots
  remove_slots_done:
  FindClose $4
  Delete "$INSTDIR\native\rollback\lnwjud.lnk"
  Delete "$INSTDIR\native\rollback\desktop\lnwjud.lnk"
  RMDir "$INSTDIR\native\rollback\desktop"
  Delete "$INSTDIR\native\rollback\stdio-launcher.json"
  Delete "$Receipt"
  RMDir "$INSTDIR\native\rollback"
  Delete "$INSTDIR\native\setup.lock"
  Delete "$INSTDIR\native\setup-last.log"
  RMDir "$INSTDIR\native\releases"
  RMDir "$INSTDIR\native"
  Delete "$INSTDIR\uninstall-native.exe"
  ; `lnwjud-mcp-stdio.cmd` stays: `--restore-windows-stdio` already put back the
  ; launcher this installation replaced, and a legacy 5.x directory still owns
  ; its files. `RMDir` only succeeds once nothing else is left inside.
  RMDir "$INSTDIR"
  Goto rollback_done

  rollback_failed:
    IfSilent +2
    MessageBox MB_ICONSTOP|MB_OK "$(RollbackFailed)"
    SetErrorLevel 5
    Abort
  rollback_done:
SectionEnd
