Unicode true
!include "LogicLib.nsh"
!include "FileFunc.nsh"
Name "lnwjud Portable ${APP_VERSION}"
OutFile "${PORTABLE_EXE}"
RequestExecutionLevel user
SilentInstall silent
AutoCloseWindow true
SetCompressor /SOLID lzma
Icon "${APP_ICON}"
VIProductVersion "${WIN_VERSION}"
VIAddVersionKey "ProductName" "lnwjud Portable"
VIAddVersionKey "FileDescription" "lnwjud Portable"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "CompanyName" "lnwjud"
VIAddVersionKey "LegalCopyright" "lnwjud contributors (MIT License)"
!define RELEASE_SUBDIR "native\releases\${RELEASE_ID}"
!define WEBVIEW2_KEY "SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
Var Root
Var Data
Var Marker
Var Mutex
Var FailureStep
Var ExtractOnly

; Only ordinary directories may hold the portable layout.
!macro CheckDirectory path
  System::Call 'kernel32::GetFileAttributesW(w "${path}") i .r0'
  ${If} $0 != -1
    IntOp $1 $0 & 0x400
    ${If} $1 != 0
      Goto failed
    ${EndIf}
    IntOp $1 $0 & 0x10
    ${If} $1 == 0
      Goto failed
    ${EndIf}
  ${EndIf}
!macroend

Section
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/extract-only" $1
  StrCpy $ExtractOnly 0
  IfErrors +2
    StrCpy $ExtractOnly 1

  StrCpy $FailureStep "another portable extraction is active"
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\lnwjud-Portable-Extractor") p .r0 ?e'
  Pop $1
  StrCpy $Mutex $0
  ${If} $0 P= 0
  ${OrIf} $1 = 183
    Goto failed
  ${EndIf}

  StrCpy $FailureStep "portable directory"
  StrCpy $Root "$EXEDIR\lnwjud-portable"
  StrCpy $Data "$Root\data"
  StrCpy $Marker "$Root\portable-layout.txt"
  !insertmacro CheckDirectory "$Root"
  !insertmacro CheckDirectory "$Data"
  ; Refuse an existing directory without the layout marker.
  System::Call 'kernel32::GetFileAttributesW(w "$Root") i .r0'
  StrCmp $0 -1 create_root
  System::Call 'kernel32::GetFileAttributesW(w "$Marker") i .r0'
  StrCmp $0 -1 failed
  IntOp $1 $0 & 0x410
  StrCmp $1 0 +2
    Goto failed
  ClearErrors
  FileOpen $0 "$Marker" r
  IfErrors failed
  FileRead $0 $1
  FileClose $0
  StrCmp $1 "lnwjud-portable-v1" root_ready failed
  create_root:
    ClearErrors
    CreateDirectory "$Root"
    IfErrors failed
    FileOpen $0 "$Marker" w
    IfErrors failed
    FileWrite $0 "lnwjud-portable-v1"
    FileClose $0
    IfErrors failed
  root_ready:
    StrCpy $FailureStep "WebView2 Runtime"
    SetRegView 32
    ReadRegStr $0 HKLM "${WEBVIEW2_KEY}" "pv"
    ${If} $0 == ""
    ${OrIf} $0 == "0.0.0.0"
      ReadRegStr $0 HKCU "${WEBVIEW2_KEY}" "pv"
    ${EndIf}
    ${If} $0 == ""
    ${OrIf} $0 == "0.0.0.0"
      Goto failed
    ${EndIf}

    StrCpy $FailureStep "payload extraction"
    InitPluginsDir
    SetOutPath "$PLUGINSDIR\payload"
    ClearErrors
    File /oname=lnwjud-runtime.exe "${RUNTIME_EXE}"
    File /oname=desktop-manifest.json "${DESKTOP_MANIFEST}"
    SetOutPath "$PLUGINSDIR\payload\desktop"
    File /r "${DESKTOP_PAYLOAD}\*"
    File /oname=lnwjud-build.json "${DESKTOP_BUILD_INFO}"
    IfErrors failed

    ; The runtime installs an already-verified release without stopping the
    ; running app, so a relaunch over a tray-minimized Desktop or a live MCP
    ; adapter succeeds. Only a new release waits for a clean shutdown.
    StrCpy $FailureStep "verified portable release (a new version needs its existing Desktop and MCP closed first)"
    nsExec::ExecToLog '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --install-windows-payload "$PLUGINSDIR\payload" --install-root "$Root" --release-id ${RELEASE_ID} --runtime-sha ${RUNTIME_SHA} --desktop-sha ${DESKTOP_SHA}'
    Pop $0
    StrCmp $0 "0" +2
    Goto failed
    StrCpy $FailureStep "portable MCP launcher"
    nsExec::ExecToLog '"$PLUGINSDIR\payload\lnwjud-runtime.exe" --activate-windows-stdio "$Root" --release-id ${RELEASE_ID}'
    Pop $0
    StrCmp $0 "0" +2
    Goto failed

    StrCpy $FailureStep "licenses and profile directory"
    SetOutPath "$Root\${RELEASE_SUBDIR}"
    ClearErrors
    File /oname=LICENSE-lnwjud.txt "${LNWJUD_LICENSE}"
    File /oname=LICENSE-Prompt.txt "${PROMPT_LICENSE}"
    IfErrors failed
    !insertmacro CheckDirectory "$Data"
    ClearErrors
    CreateDirectory "$Data"
    IfErrors failed
    StrCmp $ExtractOnly 1 success
    StrCpy $FailureStep "start portable Desktop"
    SetOutPath "$Root\${RELEASE_SUBDIR}\desktop"
    ClearErrors
    Exec '"$Root\${RELEASE_SUBDIR}\desktop\lnwjud.exe" --portable-root "$Root" --portable-executable "$EXEPATH"'
    IfErrors failed
  success:
    SetErrorLevel 0
    Goto done
  failed:
    SetErrorLevel 1
    StrCmp $ExtractOnly 1 done
    MessageBox MB_ICONSTOP|MB_OK "lnwjud Portable could not start: $FailureStep.$\r$\nUse a writable local folder and close any running portable instance."
  done:
SectionEnd
