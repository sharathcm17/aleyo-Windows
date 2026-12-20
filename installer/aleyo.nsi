; Per-user installer. Build with installer/build.sh.
Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"
!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!define CLIENT "Software\Clients\StartMenuInternet\Aleyo"
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\Aleyo"
!define WEBVIEW "Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

Name "Aleyo"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\Aleyo"
InstallDirRegKey HKCU "${UNINSTALL}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Aleyo"
VIAddVersionKey "FileDescription" "Aleyo installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" ""

!define MUI_ICON "..\assets\aleyo.ico"
!define MUI_UNICON "..\assets\aleyo.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\aleyo.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open Aleyo"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Windows will not replace a program that is open.
!macro WaitUntilClosed PROGRAM NAME
  ${DoWhile} ${FileExists} "${PROGRAM}"
    ClearErrors
    Delete "${PROGRAM}"
    ${IfNot} ${Errors}
      ${ExitDo}
    ${EndIf}
    MessageBox MB_RETRYCANCEL|MB_ICONINFORMATION "Please close ${NAME}, then choose Retry." /SD IDCANCEL IDRETRY +2
    Abort
  ${Loop}
!macroend

Section
  !insertmacro WaitUntilClosed "$INSTDIR\aleyo.exe" "Aleyo"
  ; Aleyo was called Fernway before. Its own uninstaller removes the old app and
  ; leaves bookmarks, logins and settings, which Aleyo goes on using.
  ReadRegStr $1 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Fernway" "InstallLocation"
  ${If} $1 != ""
  ${AndIf} ${FileExists} "$1\uninstall.exe"
    !insertmacro WaitUntilClosed "$1\fernway.exe" "Fernway"
    ExecWait '"$1\uninstall.exe" /S _?=$1'
    Delete "$1\uninstall.exe"
    RMDir "$1"
  ${EndIf}
  SetOutPath "$INSTDIR"
  File "${BIN}\aleyo.exe"
  File "${LOADER}"
  File "..\assets\ghostery.zip"
  File /oname=LICENSE.txt "..\LICENSE"
  File /oname=NOTICE.txt "..\NOTICE.md"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Aleyo.lnk" "$INSTDIR\aleyo.exe"

  ; Lets Windows offer Aleyo as a default browser. The user decides.
  WriteRegStr HKCU "Software\Classes\AleyoHTML" "" "Aleyo Document"
  WriteRegStr HKCU "Software\Classes\AleyoHTML\DefaultIcon" "" "$INSTDIR\aleyo.exe,0"
  WriteRegStr HKCU "Software\Classes\AleyoHTML\shell\open\command" "" '"$INSTDIR\aleyo.exe" --open "%1"'
  WriteRegStr HKCU "${CLIENT}" "" "Aleyo"
  WriteRegStr HKCU "${CLIENT}\DefaultIcon" "" "$INSTDIR\aleyo.exe,0"
  WriteRegStr HKCU "${CLIENT}\shell\open\command" "" '"$INSTDIR\aleyo.exe"'
  WriteRegStr HKCU "${CLIENT}\Capabilities" "ApplicationName" "Aleyo"
  WriteRegStr HKCU "${CLIENT}\Capabilities" "ApplicationDescription" "A small, quiet web browser"
  WriteRegStr HKCU "${CLIENT}\Capabilities" "ApplicationIcon" "$INSTDIR\aleyo.exe,0"
  WriteRegStr HKCU "${CLIENT}\Capabilities\URLAssociations" "http" "AleyoHTML"
  WriteRegStr HKCU "${CLIENT}\Capabilities\URLAssociations" "https" "AleyoHTML"
  WriteRegStr HKCU "${CLIENT}\Capabilities\FileAssociations" ".html" "AleyoHTML"
  WriteRegStr HKCU "${CLIENT}\Capabilities\FileAssociations" ".htm" "AleyoHTML"
  ; Offered for torrents too, again only if the user picks it.
  WriteRegStr HKCU "Software\Classes\AleyoTorrent" "" "Torrent"
  WriteRegStr HKCU "Software\Classes\AleyoTorrent" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\AleyoTorrent\DefaultIcon" "" "$INSTDIR\aleyo.exe,0"
  WriteRegStr HKCU "Software\Classes\AleyoTorrent\shell\open\command" "" '"$INSTDIR\aleyo.exe" --open "%1"'
  WriteRegStr HKCU "${CLIENT}\Capabilities\URLAssociations" "magnet" "AleyoTorrent"
  WriteRegStr HKCU "${CLIENT}\Capabilities\FileAssociations" ".torrent" "AleyoTorrent"
  WriteRegStr HKCU "Software\RegisteredApplications" "Aleyo" "${CLIENT}\Capabilities"

  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "Aleyo"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\aleyo.exe,0"
  WriteRegStr HKCU "${UNINSTALL}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${UNINSTALL}" "EstimatedSize" $0
  ${RefreshShellIcons}

  ; Windows 11 has the WebView2 Runtime. Some Windows 10 PCs do not.
  SetRegView 32
  ReadRegStr $0 HKLM "${WEBVIEW}" "pv"
  ${If} $0 == ""
    ReadRegStr $0 HKCU "${WEBVIEW}" "pv"
  ${EndIf}
  ${If} $0 == ""
    MessageBox MB_YESNO|MB_ICONINFORMATION "Aleyo needs the free Microsoft WebView2 Runtime, which was not found. Open Microsoft's download page?" /SD IDNO IDNO +2
    ExecShell "open" "https://developer.microsoft.com/microsoft-edge/webview2/"
  ${EndIf}
SectionEnd

Section "Uninstall"
  !insertmacro WaitUntilClosed "$INSTDIR\aleyo.exe" "Aleyo"
  Delete "$INSTDIR\WebView2Loader.dll"
  Delete "$INSTDIR\ghostery.zip"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\NOTICE.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Aleyo.lnk"
  DeleteRegKey HKCU "Software\Classes\AleyoHTML"
  DeleteRegKey HKCU "Software\Classes\AleyoTorrent"
  DeleteRegKey HKCU "${CLIENT}"
  DeleteRegValue HKCU "Software\RegisteredApplications" "Aleyo"
  DeleteRegKey HKCU "${UNINSTALL}"
  ${RefreshShellIcons}
  ; Bookmarks and settings stay in %LOCALAPPDATA%\Aleyo, or Fernway if they began there.
SectionEnd
