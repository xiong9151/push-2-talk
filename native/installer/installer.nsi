; PushToTalk NSIS 安装/卸载脚本（纯 Rust 重写版）
;
; 用法（需要安装 NSIS 3，提供 makensis.exe）：
;   cargo build --release --bin push-to-talk
;   makensis installer\installer.nsi
; 输出：dist\PushToTalk-${VERSION}-x64-setup.exe
;
; 自动更新器（src/updater.rs）会以以下参数启动新安装包：
;   /S /UPDATE /R /ARGS <当前启动参数...>
; 本脚本支持：
;   /S     静默安装（NSIS 内置）
;   /UPDATE 更新模式（跳过目录页由静默模式自动完成）
;   /R      安装完成后启动应用
;   /ARGS   重启应用时附加的参数
;
; 卸载时只删除安装目录与快捷方式，保留 %APPDATA%\PushToTalk 下的
; config.json / stats.json / history.json / 内置词库缓存。

Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"

!define PRODUCT_NAME "PushToTalk"
!define PRODUCT_VERSION "2.0.0"
!define PRODUCT_PUBLISHER "PushToTalk"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\PushToTalk"

Name "${PRODUCT_NAME}"
OutFile "..\dist\PushToTalk-${PRODUCT_VERSION}-x64-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\PushToTalk"
InstallDirRegKey HKCU "Software\PushToTalk" "InstallDir"
RequestExecutionLevel user

!define MUI_ABORTWARNING
Icon "..\icons\icon.ico"
UninstallIcon "..\icons\icon.ico"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

Var RestartApp
Var AppArgs

Function .onInit
  ; 解析 /R 与 /ARGS（更新器传入）
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/R" $R1
  ${IfNot} ${Errors}
    StrCpy $RestartApp "1"
  ${Else}
    StrCpy $RestartApp "0"
  ${EndIf}

  ClearErrors
  ${GetOptions} $R0 "/ARGS" $R2
  ${If} ${Errors}
    StrCpy $AppArgs ""
  ${Else}
    StrCpy $AppArgs $R2
  ${EndIf}
FunctionEnd

Section "Install"
  SetOutPath "$INSTDIR"
  ; 安装前结束可能仍在运行的旧进程（更新场景）
  nsExec::ExecToLog 'taskkill /F /IM push-to-talk.exe'
  Pop $0

  File "..\target\release\push-to-talk.exe"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateShortCut "$DESKTOP\PushToTalk.lnk" "$INSTDIR\push-to-talk.exe"
  CreateDirectory "$SMPROGRAMS\PushToTalk"
  CreateShortCut "$SMPROGRAMS\PushToTalk\PushToTalk.lnk" "$INSTDIR\push-to-talk.exe"
  CreateShortCut "$SMPROGRAMS\PushToTalk\卸载 PushToTalk.lnk" "$INSTDIR\uninstall.exe"

  WriteRegStr HKCU "Software\PushToTalk" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${PRODUCT_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${PRODUCT_VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\push-to-talk.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "${PRODUCT_PUBLISHER}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1

  ${If} $RestartApp == "1"
    ${If} $AppArgs == ""
      Exec '"$INSTDIR\push-to-talk.exe"'
    ${Else}
      Exec '"$INSTDIR\push-to-talk.exe" $AppArgs'
    ${EndIf}
  ${EndIf}
SectionEnd

Section "Uninstall"
  nsExec::ExecToLog 'taskkill /F /IM push-to-talk.exe'
  Pop $0

  Delete "$DESKTOP\PushToTalk.lnk"
  RMDir /r "$SMPROGRAMS\PushToTalk"
  RMDir /r "$INSTDIR"
  ; 注意：不删除 $APPDATA\PushToTalk，保留用户配置/词库/历史/统计

  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "Software\PushToTalk"
SectionEnd