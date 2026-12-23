; TauriCord Windows installer (NSIS).
; The GitHub Actions release workflow uses Tauri's own bundler on a
; Windows runner; this script produces the same kind of installer
; from a cross-compiled binary.
;
; Build:
;   makensis -DEXE_PATH=..\..\target\x86_64-pc-windows-gnu\release\tauricord.exe \
;            -DWEBVIEW2_BOOTSTRAPPER=<path to MicrosoftEdgeWebview2Setup.exe> \
;            installer.nsi

Unicode True
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"

!ifndef EXE_PATH
  !define EXE_PATH "..\..\target\x86_64-pc-windows-gnu\release\tauricord.exe"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "TauriCord-Setup-1.0.0.exe"
!endif

Name "TauriCord 1.0.0"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\TauriCord"
RequestExecutionLevel user
SetCompressor /SOLID lzma
BrandingText "TauriCord — Lightweight Discord @CodeNev"

!define MUI_ICON "src-tauri\icons\icon.ico"
!define MUI_UNICON "src-tauri\icons\icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\tauricord.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Launch TauriCord"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

VIProductVersion "1.0.0.0"
VIAddVersionKey "ProductName" "TauriCord"
VIAddVersionKey "FileDescription" "TauriCord Setup"
VIAddVersionKey "FileVersion" "1.0.0"
VIAddVersionKey "LegalCopyright" "MIT License"

Section "TauriCord" SecMain
  SetOutPath "$INSTDIR"
  File "${EXE_PATH}"
  !ifdef WEBVIEW2_LOADER
    File "${WEBVIEW2_LOADER}"
  !endif

  ; Install the WebView2 runtime only if it is missing.
  ReadRegStr $0 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}" "pv"
  ${If} $0 == ""
    ReadRegStr $0 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}" "pv"
  ${EndIf}
  ${If} $0 == ""
    ReadRegStr $0 HKCU "SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}" "pv"
  ${EndIf}
  ${If} $0 == ""
    !ifdef WEBVIEW2_BOOTSTRAPPER
      DetailPrint "Installing Microsoft WebView2 runtime (one-time)..."
      File "/oname=$TEMP\MicrosoftEdgeWebview2Setup.exe" "${WEBVIEW2_BOOTSTRAPPER}"
      ExecWait '"$TEMP\MicrosoftEdgeWebview2Setup.exe" /silent /install'
      Delete "$TEMP\MicrosoftEdgeWebview2Setup.exe"
    !else
      MessageBox MB_OK|MB_ICONINFORMATION "Microsoft WebView2 runtime was not found. TauriCord needs it; please install it from Microsoft's website, then launch TauriCord."
    !endif
  ${EndIf}

  CreateShortcut "$DESKTOP\TauriCord.lnk" "$INSTDIR\tauricord.exe"
  CreateDirectory "$SMPROGRAMS\TauriCord"
  CreateShortcut "$SMPROGRAMS\TauriCord\TauriCord.lnk" "$INSTDIR\tauricord.exe"
  CreateShortcut "$SMPROGRAMS\TauriCord\Uninstall TauriCord.lnk" "$INSTDIR\Uninstall.exe"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\TauriCord" "DisplayName" "TauriCord"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\TauriCord" "DisplayVersion" "1.0.0"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\TauriCord" "Publisher" "TauriCord Contributors"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\TauriCord" "UninstallString" "$INSTDIR\Uninstall.exe"
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\tauricord.exe"
  Delete "$INSTDIR\WebView2Loader.dll"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$DESKTOP\TauriCord.lnk"
  Delete "$SMPROGRAMS\TauriCord\TauriCord.lnk"
  Delete "$SMPROGRAMS\TauriCord\Uninstall TauriCord.lnk"
  RMDir "$SMPROGRAMS\TauriCord"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\TauriCord"
  ; User data (settings, Discord session/cache) is intentionally kept.
SectionEnd
