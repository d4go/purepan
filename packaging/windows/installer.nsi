Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

; Values are provided by the generated wrapper script:
; VERSION / SOURCE_EXE / ICON_FILE / OUT_FILE
!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef SOURCE_EXE
  !define SOURCE_EXE "purepan.exe"
!endif
!ifndef ICON_FILE
  !define ICON_FILE "..\..\desktop\assets\icons\icon.ico"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "PurePan-setup.exe"
!endif

Name "PurePan"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\PurePan"
InstallDirRegKey HKCU "Software\PurePan" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetCompressorDictSize 64
BrandingText "PurePan"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "PurePan"
VIAddVersionKey "FileDescription" "PurePan Installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "PurePan"

Icon "${ICON_FILE}"
UninstallIcon "${ICON_FILE}"

!define MUI_ICON "${ICON_FILE}"
!define MUI_UNICON "${ICON_FILE}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\purepan.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Run PurePan"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

; 应用内更新时由 PurePan 传入 `/S /PUREPANRESTART`,非空即表示需要在安装后自动重启应用。
Var PurePanRestart

Function .onInit
  StrCpy $PurePanRestart ""
  ClearErrors
  ${GetOptions} $CMDLINE "/PUREPANRESTART" $0
  ${IfNot} ${Errors}
    StrCpy $PurePanRestart "1"
  ${EndIf}
FunctionEnd

Section "PurePan" SecMain
  SetOutPath "$INSTDIR"

  ; 运行中的 exe 不能被直接覆盖,先改名让出路径(Windows 允许重命名正在运行的可执行文件)。
  Delete "$INSTDIR\purepan.exe.old"
  ClearErrors
  Rename "$INSTDIR\purepan.exe" "$INSTDIR\purepan.exe.old"

  File "/oname=purepan.exe" "${SOURCE_EXE}"

  CreateShortcut "$DESKTOP\PurePan.lnk" "$INSTDIR\purepan.exe" "" "$INSTDIR\purepan.exe" 0
  CreateDirectory "$SMPROGRAMS\PurePan"
  CreateShortcut "$SMPROGRAMS\PurePan\PurePan.lnk" "$INSTDIR\purepan.exe" "" "$INSTDIR\purepan.exe" 0

  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\PurePan" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\PurePan" "DisplayName" "PurePan"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\PurePan" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\PurePan" "DisplayIcon" "$INSTDIR\purepan.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\PurePan" "Publisher" "PurePan"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\PurePan" "UninstallString" "$INSTDIR\Uninstall.exe"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\PurePan" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\PurePan" "NoRepair" 1

  ; 应用内更新:旧进程仍持有 .old 时删除会失败,轮询等它退出后再拉起新版本(最多 20s)。
  ${If} $PurePanRestart != ""
    StrCpy $0 0
    ${While} $0 < 40
      ClearErrors
      Delete "$INSTDIR\purepan.exe.old"
      ${IfNot} ${Errors}
        StrCpy $0 40
      ${Else}
        Sleep 500
        IntOp $0 $0 + 1
      ${EndIf}
    ${EndWhile}
    ExecShell open "$INSTDIR\purepan.exe"
  ${EndIf}
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\purepan.exe"
  Delete "$INSTDIR\purepan.exe.old"
  Delete "$INSTDIR\Uninstall.exe"
  Delete "$DESKTOP\PurePan.lnk"
  Delete "$SMPROGRAMS\PurePan\PurePan.lnk"
  RMDir "$SMPROGRAMS\PurePan"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\PurePan"
  DeleteRegKey HKCU "Software\PurePan"
SectionEnd