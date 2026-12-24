; LDoDNS 每机器管理员安装器；应用内升级使用 /S /D=<安装目录>。
Unicode true
RequestExecutionLevel admin
ManifestDPIAware true
SetCompressor /SOLID lzma
!include "MUI2.nsh"
!include "FileFunc.nsh"

Name "LDoDNS"
OutFile "${OUT_FILE}"
InstallDir "$PROGRAMFILES64\LDoDNS"
InstallDirRegKey HKLM "Software\linuxdo\ldodns" "InstallDir"
Var /GLOBAL WasRunning

Icon "${SOURCE}\ldodns.ico"
UninstallIcon "${SOURCE}\ldodns.ico"
VIProductVersion "${VIVERSION}"
VIAddVersionKey /LANG=1033 "ProductName" "LDoDNS"
VIAddVersionKey /LANG=1033 "FileDescription" "LDoDNS installer"
VIAddVersionKey /LANG=1033 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=1033 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=1033 "LegalCopyright" "Copyright (c) 2026 LDoDNS"

!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\ldodns.exe"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

LangString LdodnsRunning ${LANG_SIMPCHINESE} "LDoDNS 正在运行，正在尝试停止加速并退出所有实例。"
LangString LdodnsRunning ${LANG_ENGLISH} "LDoDNS is running; stopping acceleration and closing all instances."
LangString UninstallData ${LANG_SIMPCHINESE} "将删除 LDoDNS 的配置、证书缓存和更新文件。"
LangString UninstallData ${LANG_ENGLISH} "Configuration, certificate cache and update files will be removed."

; 停止加速并结束同目录的 ldodns.exe（仅限 $INSTDIR 下）。
; 独立脚本先 helper-stop 恢复 hosts，再结束残留进程并等待文件锁释放。
!macro StopLdodns LABEL
  IfFileExists "$INSTDIR\ldodns.exe" 0 ${LABEL}
  InitPluginsDir
  File /oname=$PLUGINSDIR\stop-ldodns.ps1 "${__FILEDIR__}\stop-ldodns.ps1"
  nsExec::ExecToStack 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\stop-ldodns.ps1" -InstallDir "$INSTDIR"'
  Pop $0
  Pop $1
  ; 脚本退出码 0 表示安装前加速服务在运行，安装结束后按原状态恢复加速。
  StrCmp $0 "0" 0 +2
    StrCpy $WasRunning "1"
  ${LABEL}:
!macroend

Function StopLdodnsProc
  !insertmacro StopLdodns install_stopped
FunctionEnd

Function un.StopLdodnsProc
  !insertmacro StopLdodns uninstall_stopped
FunctionEnd

Section "LDoDNS" SEC_MAIN
  SectionIn RO
  SetShellVarContext all
  Call StopLdodnsProc
  SetOutPath "$INSTDIR"
  AllowSkipFiles off
  File "${SOURCE}\ldodns.exe"
  File "${SOURCE}\ldodns.ico"
  File "${SOURCE}\ldodns-installation"
  AllowSkipFiles on
  SetOutPath "$INSTDIR\plugins\github-acceleration"
  File "${SOURCE}\plugins\github-acceleration\plugin.json"
  File "${SOURCE}\plugins\github-acceleration\ldodns_plugin_github.dll"
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; 配置与运行数据目录及受限 ACL。
  CreateDirectory "$APPDATA\LDoDNS"
  CreateDirectory "$APPDATA\LDoDNS\certs"
  CreateDirectory "$APPDATA\LDoDNS\runtime"
  CreateDirectory "$APPDATA\LDoDNS\update"
  nsExec::Exec 'icacls "$APPDATA\LDoDNS" /inheritance:r /grant:r *S-1-5-32-544:(OI)(CI)F *S-1-5-18:(OI)(CI)F'
  Pop $0
  nsExec::Exec 'icacls "$APPDATA\LDoDNS\certs" /inheritance:r /grant:r *S-1-5-32-544:(OI)(CI)F *S-1-5-18:(OI)(CI)F'
  Pop $0
  nsExec::Exec 'icacls "$APPDATA\LDoDNS\runtime" /inheritance:r /grant:r *S-1-5-32-544:(OI)(CI)F *S-1-5-18:(OI)(CI)F'
  Pop $0
  nsExec::Exec 'icacls "$APPDATA\LDoDNS\update" /inheritance:r /grant:r *S-1-5-32-544:(OI)(CI)F *S-1-5-18:(OI)(CI)F *S-1-5-32-545:(OI)(CI)RX'
  Pop $0

  WriteRegStr HKLM "Software\linuxdo\ldodns" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS" "DisplayName" "LDoDNS"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS" "Publisher" "LDoDNS"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS" "DisplayIcon" "$INSTDIR\ldodns.ico"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS" "UninstallString" '$\"$INSTDIR\uninstall.exe$\"'
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS" "QuietUninstallString" '$\"$INSTDIR\uninstall.exe$\" /S'
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS" "NoModify" 1
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS" "NoRepair" 1

  Delete "$SMPROGRAMS\LDoDNS.lnk"
  CreateShortcut "$SMPROGRAMS\LDoDNS.lnk" "$INSTDIR\ldodns.exe" "" "$INSTDIR\ldodns.ico"
  Delete "$DESKTOP\LDoDNS.lnk"
  CreateShortcut "$DESKTOP\LDoDNS.lnk" "$INSTDIR\ldodns.exe" "" "$INSTDIR\ldodns.ico"

  ; 安装前处于加速中则自动恢复加速状态。
  StrCmp $WasRunning "1" 0 +2
    Exec '"$INSTDIR\ldodns.exe" --autostart'
SectionEnd

Function .onInit
  SetShellVarContext all
FunctionEnd

Section "Uninstall"
  SetShellVarContext all
  Call un.StopLdodnsProc
  nsExec::Exec 'schtasks /delete /tn "LDoDNS" /f'
  Pop $0
  IfFileExists "$INSTDIR\ldodns.exe" 0 +2
    nsExec::Exec '"$INSTDIR\ldodns.exe" restore-hosts'
    Pop $0
  nsExec::Exec 'certutil -delstore Root "LDoDNS Root CA"'
  Pop $0
  RMDir /r "$APPDATA\LDoDNS"
  Delete "$SMPROGRAMS\LDoDNS.lnk"
  Delete "$DESKTOP\LDoDNS.lnk"
  Delete "$INSTDIR\ldodns.exe"
  Delete "$INSTDIR\ldodns.ico"
  Delete "$INSTDIR\ldodns-installation"
  Delete "$INSTDIR\plugins\github-acceleration\plugin.json"
  Delete "$INSTDIR\plugins\github-acceleration\ldodns_plugin_github.dll"
  RMDir "$INSTDIR\plugins\github-acceleration"
  RMDir "$INSTDIR\plugins"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS"
  DeleteRegKey HKLM "Software\linuxdo\ldodns"
SectionEnd
