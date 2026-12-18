; WatchR Windows NSIS installer (per-user HKCU installation, no admin rights required)
Unicode True
RequestExecutionLevel user

!ifndef DIST_DIR
  !define DIST_DIR "..\..\dist\WatchR-rust-windows-x86_64"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "..\..\dist\WatchR-Setup-x86_64.exe"
!endif

Name "WatchR"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\WatchR"
InstallDirRegKey HKCU "Software\WatchR" "InstallDir"
SetCompressor /SOLID lzma

Page directory
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

Section "WatchR" SecMain
  SetOutPath "$INSTDIR"
  File "${DIST_DIR}\watchr-rust.exe"
  File "${DIST_DIR}\libmpv-2.dll"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; Start Menu shortcut
  CreateDirectory "$SMPROGRAMS\WatchR"
  CreateShortcut "$SMPROGRAMS\WatchR\WatchR.lnk" "$INSTDIR\watchr-rust.exe"
  CreateShortcut "$SMPROGRAMS\WatchR\Désinstaller WatchR.lnk" "$INSTDIR\Uninstall.exe"

  ; Register stremio:// deep link in HKCU
  WriteRegStr HKCU "Software\Classes\stremio" "" "URL:Stremio Protocol"
  WriteRegStr HKCU "Software\Classes\stremio" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\stremio\shell\open\command" "" '"$INSTDIR\watchr-rust.exe" "%1"'

  ; Uninstall registry metadata
  WriteRegStr HKCU "Software\WatchR" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\WatchR" "DisplayName" "WatchR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\WatchR" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\WatchR" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\WatchR" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\watchr-rust.exe"
  Delete "$INSTDIR\libmpv-2.dll"
  Delete "$INSTDIR\watchr-rust.exe.old"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\WatchR\WatchR.lnk"
  Delete "$SMPROGRAMS\WatchR\Désinstaller WatchR.lnk"
  RMDir "$SMPROGRAMS\WatchR"

  DeleteRegKey HKCU "Software\Classes\stremio"
  DeleteRegKey HKCU "Software\WatchR"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\WatchR"
SectionEnd
