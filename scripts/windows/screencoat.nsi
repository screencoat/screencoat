; Screencoat installer, all users (Program Files). Compiled by
; scripts/bundle-windows.sh:
;   makensis -DVERSION=.. -DVERSIONQUAD=.. -DBIN=.. -DICON=.. -DOUT=.. screencoat.nsi

Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef VERSIONQUAD
  !define VERSIONQUAD "0.0.0.0"
!endif
!ifndef BIN
  !error "BIN is required"
!endif
!ifndef ICON
  !define ICON "..\..\assets\screencoat.ico"
!endif
!ifndef OUT
  !define OUT "Screencoat-setup.exe"
!endif

Name "Screencoat"
OutFile "${OUT}"
InstallDir "$PROGRAMFILES64\Screencoat"
RequestExecutionLevel admin
SetCompressor /SOLID lzma
BrandingText "Screencoat"

VIProductVersion "${VERSIONQUAD}"
VIAddVersionKey "ProductName" "Screencoat"
VIAddVersionKey "FileDescription" "Screencoat setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Apache-2.0"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

LangString DESC_Main ${LANG_ENGLISH} "Screencoat application (required)."
LangString DESC_Desktop ${LANG_ENGLISH} "Create a desktop shortcut."

; `tasklist /FO CSV` prints one quoted record per match. The "no tasks" notice is a
; localized INFO line that never starts with a quote, so check the first character.
!macro EnsureClosed IMAGE
  nsExec::ExecToStack '"$SYSDIR\tasklist.exe" /FI "IMAGENAME eq ${IMAGE}" /NH /FO CSV'
  Pop $0
  Pop $1
  StrCpy $2 $1 1
  ${If} $2 == '"'
    MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "${IMAGE} is running. Setup must close it to continue. Close it and continue?" /SD IDOK IDOK +2
    Abort
    nsExec::Exec '"$SYSDIR\taskkill.exe" /IM ${IMAGE} /F'
    Pop $0
    Sleep 800
  ${EndIf}
!macroend

Function .onInit
  SetRegView 64
  ; Remember the directory picked last time; an untouched default stays as-is.
  ReadRegStr $0 HKLM "Software\Screencoat" "InstallDir"
  ${If} $0 != ""
    StrCpy $INSTDIR $0
  ${EndIf}
  !insertmacro EnsureClosed "SnapIt.exe"
  !insertmacro EnsureClosed "Screencoat.exe"
FunctionEnd

Function un.onInit
  SetRegView 64
  !insertmacro EnsureClosed "Screencoat.exe"
FunctionEnd

Section "Screencoat" SecMain
  SectionIn RO
  SetShellVarContext all
  SetRegView 64

  ; Replace an installed SnapIt, the previous name of the app. This comes before
  ; any file is copied: both apps have an uninstall.exe, and the user can pick
  ; the old directory. Settings and history are per user; Screencoat moves them
  ; on its first launch.
  StrCpy $4 ""
  StrCpy $5 ""
  ReadRegStr $3 HKLM "Software\SnapIt" "InstallDir"
  ${If} $3 != ""
  ${AndIf} ${FileExists} "$3\uninstall.exe"
    ${If} ${FileExists} "$DESKTOP\SnapIt.lnk"
      StrCpy $4 "desktop"
    ${EndIf}
    ; `_?=` makes the uninstaller run in place, so ExecWait really waits. It
    ; then cannot delete itself.
    ExecWait '"$3\uninstall.exe" /S _?=$3' $5
    ${If} $5 == 0
      Delete "$3\uninstall.exe"
      RMDir "$3"
    ${EndIf}
  ${EndIf}

  SetOutPath "$INSTDIR"
  File "/oname=Screencoat.exe" "${BIN}"
  File "/oname=Screencoat.ico" "${ICON}"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateDirectory "$SMPROGRAMS\Screencoat"
  CreateShortcut "$SMPROGRAMS\Screencoat\Screencoat.lnk" "$INSTDIR\Screencoat.exe" "" "$INSTDIR\Screencoat.exe" 0
  CreateShortcut "$SMPROGRAMS\Screencoat\Uninstall Screencoat.lnk" "$INSTDIR\uninstall.exe"

  WriteRegStr HKLM "Software\Screencoat" "InstallDir" "$INSTDIR"
  !define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Screencoat"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayName" "Screencoat"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "Publisher" "Screencoat"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\Screencoat.ico"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "EstimatedSize" $0

  ${If} $5 == 0
    ${If} $4 == "desktop"
      CreateShortcut "$DESKTOP\Screencoat.lnk" "$INSTDIR\Screencoat.exe" "" "$INSTDIR\Screencoat.exe" 0
    ${EndIf}
    ; A silent run is the in-app update of SnapIt, which then restarts the
    ; SnapIt.exe that is gone. Explorer starts Screencoat without elevation.
    ${If} ${Silent}
      Exec '"$WINDIR\explorer.exe" "$INSTDIR\Screencoat.exe"'
    ${EndIf}
  ${EndIf}
SectionEnd

Section "Desktop shortcut" SecDesktop
  ; Silent runs are in-app updates; do not recreate a shortcut the user deleted.
  IfSilent desktop_done
  SetShellVarContext all
  CreateShortcut "$DESKTOP\Screencoat.lnk" "$INSTDIR\Screencoat.exe" "" "$INSTDIR\Screencoat.exe" 0
  desktop_done:
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecMain} $(DESC_Main)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} $(DESC_Desktop)
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  SetShellVarContext all
  SetRegView 64
  Delete "$INSTDIR\Screencoat.exe"
  Delete "$INSTDIR\Screencoat.ico"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$DESKTOP\Screencoat.lnk"
  Delete "$SMPROGRAMS\Screencoat\Screencoat.lnk"
  Delete "$SMPROGRAMS\Screencoat\Uninstall Screencoat.lnk"
  RMDir "$SMPROGRAMS\Screencoat"
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Screencoat"
  DeleteRegKey HKLM "Software\Screencoat"
  ; Launch at login is per user; remove it when the uninstaller ran as that user.
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Screencoat"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "Screencoat"
SectionEnd
