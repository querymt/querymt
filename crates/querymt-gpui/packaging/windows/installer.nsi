; Per-user NSIS installer for QueryMT Desktop (no administrator rights needed).
;
;   makensis -DVERSION=0.1.0 -DSRC_EXE=<path\querymt-gpui.exe> \
;            -DQMTCODE_EXE=<path\qmtcode.exe> \
;            -DICON=<path\icon.ico> -DOUT_FILE=<path\setup.exe> installer.nsi
;
; QMTCODE_EXE is the qmtcode of the same release; it is installed next to the
; app. Release builds always pass it (scripts/package/windows.sh and CI check
; that). Without it, the installer is built with a warning, for local runs.
;
; Setup flags:
;   /S                 silent install
;   /UPDATE            used by the app's self-update: wait for the running app
;                      to exit, install silently and start the new version.
;                      Each step is logged to %TEMP%\QueryMT-Desktop-update.log;
;                      when the update cannot be installed, the installed
;                      version is started again, so the app always comes back.
;   /D=<dir>           install directory (must be the last argument)

Unicode true

!ifndef VERSION
  !error "VERSION is not defined"
!endif
!ifndef SRC_EXE
  !error "SRC_EXE is not defined"
!endif
!ifndef ICON
  !error "ICON is not defined"
!endif
!ifndef OUT_FILE
  !error "OUT_FILE is not defined"
!endif
!ifndef QMTCODE_EXE
  !warning "QMTCODE_EXE is not defined: the installer has no bundled qmtcode"
!endif

!define APP_NAME "QueryMT Desktop"
!define APP_EXE "querymt-gpui.exe"
; Its process name, for Get-Process.
!define APP_PROCESS "querymt-gpui"
!define QMTCODE_NAME "qmtcode.exe"
; Distinct from the key the Tauri installer uses (product name "QueryMT Desktop"),
; so neither uninstaller removes the other.
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\QueryMTDesktopGpui"
; The earlier "QueryMT GPUI" install, removed silently by this installer.
!define OLD_UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\querymt-gpui"
; In %TEMP%; the app names it when an update did not finish
; (src/update/install/windows.rs, `LOG_FILE`).
!define UPDATE_LOG "QueryMT-Desktop-update.log"
; How long an update waits for the app and qmtcode to let go of their files.
!define WAIT_SECONDS 30
; How long qmtcode may outlive the app before the update ends it; the update
; tries again every AGENT_GRACE_SECONDS while it is still running.
!define AGENT_GRACE_SECONDS 5
; How long one attempt to end it (PowerShell) may take.
!define STOP_TIMEOUT_SECONDS 10

Name "${APP_NAME}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\QueryMT Desktop"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!insertmacro GetParameters
!insertmacro GetOptions
!insertmacro GetTime

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; 1 when started with /UPDATE.
Var IsUpdate
; The native (64-bit on 64-bit Windows) powershell.exe. This installer is
; 32-bit, so $SYSDIR is redirected to SysWOW64, and a 32-bit PowerShell cannot
; read the Path of a 64-bit process: its filters below would never match.
Var PowerShell
; How long the next StopLeftoverAgents may take, in milliseconds.
Var StopTimeoutMs

; Appends the string on the stack, with the time, to %TEMP%\${UPDATE_LOG}.
; Only an update logs.
Function WriteUpdateLog
  Exch $R9
  ${If} $IsUpdate == 1
    Push $0
    Push $1
    Push $2
    Push $3
    Push $4
    Push $5
    Push $6
    Push $R8
    ${GetTime} "" "L" $0 $1 $2 $3 $4 $5 $6
    ClearErrors
    FileOpen $R8 "$TEMP\${UPDATE_LOG}" a
    ${IfNot} ${Errors}
      FileSeek $R8 0 END
      FileWrite $R8 "$2-$1-$0 $4:$5:$6 [${VERSION}] $R9$\r$\n"
      FileClose $R8
    ${EndIf}
    Pop $R8
    Pop $6
    Pop $5
    Pop $4
    Pop $3
    Pop $2
    Pop $1
    Pop $0
  ${EndIf}
  Pop $R9
FunctionEnd

!macro UpdateLog text
  Push "${text}"
  Call WriteUpdateLog
!macroend
!define UpdateLog "!insertmacro UpdateLog"

; Sets $PowerShell: Sysnative is only visible to 32-bit processes on 64-bit
; Windows, and names the real System32 there.
Function FindPowerShell
  StrCpy $PowerShell "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
  ${If} ${FileExists} "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
    StrCpy $PowerShell "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
  ${EndIf}
FunctionEnd

; Pushes "1" when this install's app is running, "0" when it is not or that
; cannot be told: the app is single-instance (a second start hands over to
; the running one and exits), so starting it then is safe.
Function AppIsRunning
  System::Call 'Kernel32::SetEnvironmentVariable(t "QMT_UPDATE_APP_EXE", t "$INSTDIR\${APP_EXE}")'
  nsExec::ExecToStack /TIMEOUT=${STOP_TIMEOUT_SECONDS}000 '"$PowerShell" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "if (Get-Process -Name ${APP_PROCESS} -ErrorAction SilentlyContinue | Where-Object { $$_.Path -eq $$env:QMT_UPDATE_APP_EXE }) { exit 1 } else { exit 0 }"'
  Pop $R7
  Pop $R8
  ${If} $R7 == 1
    Push 1
  ${Else}
    Push 0
  ${EndIf}
FunctionEnd

; Start the installed app again after an update that did not happen, so the
; user is not left without it. Not when it is still running. Whether it runs
; is asked of Windows, not read from its file being writable: a virus scanner
; holding the file would otherwise leave the user without the app.
Function StartInstalledApp
  ${If} $IsUpdate != 1
    Return
  ${EndIf}
  ${IfNot} ${FileExists} "$INSTDIR\${APP_EXE}"
    Return
  ${EndIf}
  Call AppIsRunning
  Pop $R7
  ${If} $R7 == 1
    ${UpdateLog} "The installed app is still running; not starting it again."
  ${Else}
    ${UpdateLog} "Starting the installed app again."
    Exec '"$INSTDIR\${APP_EXE}"'
  ${EndIf}
FunctionEnd

; End a qmtcode.exe of this install that outlived the app (older app versions
; did not stop it on quit). Only processes running this install's qmtcode.exe
; are touched. The path goes through the environment, so no quoting of it is
; needed. Bounded by $StopTimeoutMs, so a stalled PowerShell cannot hold the
; update; $R7 is "timeout" then.
Function StopLeftoverAgents
  ${UpdateLog} "qmtcode.exe is still running after the app exited; stopping it."
  System::Call 'Kernel32::SetEnvironmentVariable(t "QMT_UPDATE_AGENT_EXE", t "$INSTDIR\${QMTCODE_NAME}")'
  nsExec::ExecToStack /TIMEOUT=$StopTimeoutMs '"$PowerShell" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "Get-Process -Name qmtcode -ErrorAction SilentlyContinue | Where-Object { $$_.Path -eq $$env:QMT_UPDATE_AGENT_EXE } | Stop-Process -Force"'
  Pop $R7
  Pop $R8
  ${UpdateLog} "Stop-Process finished ($R7) $R8"
FunctionEnd

; Pushes "1" when the file does not exist or can be opened for writing, "0"
; when something (the running app or its agent) holds it. Opening for append
; fails while a process has the executable mapped, and does not change it.
Function FileIsFree
  Pop $R1
  IfFileExists "$R1" 0 free
  ClearErrors
  FileOpen $R0 "$R1" a
  IfErrors busy
  FileClose $R0
  free:
    Push 1
    Return
  busy:
    Push 0
FunctionEnd

; Waits up to WAIT_SECONDS for the app and qmtcode to exit, then gives up with
; the old version intact (nothing has been changed at this point) and starts
; it again. A qmtcode.exe still running AGENT_GRACE_SECONDS after the app has
; exited is an orphan, and is stopped (again every AGENT_GRACE_SECONDS while
; it holds on). WAIT_SECONDS is a wall-clock deadline: the checks, the sleeps
; and every stop attempt count against it, and a stop attempt never runs past
; it.
Function WaitUntilFree
  ; $R2: start, $R6: elapsed (GetTickCount, ms; the 32-bit difference is right
  ; across its wrap-around).
  System::Call 'Kernel32::GetTickCount() i .R2'
  StrCpy $R5 0
  retry:
    Push "$INSTDIR\${APP_EXE}"
    Call FileIsFree
    Pop $R3
    Push "$INSTDIR\${QMTCODE_NAME}"
    Call FileIsFree
    Pop $R4
    StrCmp "$R3$R4" "11" done
    System::Call 'Kernel32::GetTickCount() i .R6'
    IntOp $R6 $R6 - $R2
    IntCmp $R6 ${WAIT_SECONDS}000 timeout 0 timeout
    ${If} $R3 == 1
      IntOp $R5 $R5 + 1
      IntOp $StopTimeoutMs ${WAIT_SECONDS}000 - $R6
      ${If} $StopTimeoutMs > ${STOP_TIMEOUT_SECONDS}000
        StrCpy $StopTimeoutMs ${STOP_TIMEOUT_SECONDS}000
      ${EndIf}
      IntOp $R6 $R5 % ${AGENT_GRACE_SECONDS}
      ${If} $R6 == 0
        Call StopLeftoverAgents
      ${EndIf}
    ${EndIf}
    Sleep 1000
    Goto retry
  timeout:
    ${UpdateLog} "Gave up after ${WAIT_SECONDS}s: app free=$R3, qmtcode free=$R4. Nothing was changed."
    Call StartInstalledApp
    MessageBox MB_OK|MB_ICONSTOP "${APP_NAME} is still running. Close it and run the update again." /SD IDOK
    SetErrorLevel 2
    Abort
  done:
    ${UpdateLog} "The app and qmtcode have exited."
FunctionEnd

; Write one file of the install, retrying while something holds the target
; (a virus scanner, a process that just exited). `try`: a locked file is
; reported here instead of with a prompt, which a silent update would answer
; with "Ignore" and leave the old file in place.
!macro InstallFile SRC NAME
  StrCpy $R6 0
  ${Do}
    Push "$INSTDIR\${NAME}"
    Call FileIsFree
    Pop $R7
    ${If} $R7 == 1
      ClearErrors
      File "/oname=${NAME}" "${SRC}"
      ${IfNot} ${Errors}
        ${Break}
      ${EndIf}
    ${EndIf}
    IntOp $R6 $R6 + 1
    ${If} $R6 >= 10
      ${UpdateLog} "Could not write $INSTDIR\${NAME}."
      Call StartInstalledApp
      MessageBox MB_OK|MB_ICONSTOP "Could not write $INSTDIR\${NAME}. Close ${APP_NAME} and try again." /SD IDOK
      SetErrorLevel 3
      Abort
    ${EndIf}
    Sleep 1000
  ${Loop}
!macroend

Function .onInit
  Call FindPowerShell
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/UPDATE" $1
  ${If} ${Errors}
    StrCpy $IsUpdate 0
  ${Else}
    StrCpy $IsUpdate 1
    ${UpdateLog} "Update started, installing into $INSTDIR."
    Call WaitUntilFree
  ${EndIf}
FunctionEnd

Section "Install"
  ; Remove an earlier "QueryMT GPUI" install: its own uninstaller, silently
  ; (`_?=` runs it in place and waits), then what it leaves behind.
  ReadRegStr $0 HKCU "${OLD_UNINSTALL_KEY}" "UninstallString"
  ReadRegStr $1 HKCU "${OLD_UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 != ""
    ClearErrors
    ExecWait '$0 /S _?=$1' $2
    ; Only a clean removal lets go of the old registration. If it could not
    ; run, or failed, its uninstaller and entry stay, so the old app can still
    ; be removed from Windows' Apps list; this install goes on beside it.
    ${If} ${Errors}
    ${OrIf} $2 != 0
      DetailPrint "The earlier QueryMT GPUI could not be removed (exit code $2); it is left in place."
    ${Else}
      ${If} $1 != ""
        Delete "$1\uninstall.exe"
        RMDir "$1"
      ${EndIf}
      DeleteRegKey HKCU "${OLD_UNINSTALL_KEY}"
    ${EndIf}
  ${EndIf}

  SetOutPath "$INSTDIR"
  SetOverwrite try
  ; qmtcode first: if it cannot be written, the app is still the old one and
  ; matches the qmtcode beside it.
  ; Known limitation: the replacement is not transactional. If qmtcode is
  ; written but the app then stays locked (both were free after
  ; WaitUntilFree, so only something like a virus scanner holding it for
  ; InstallFile's 10 tries), the update aborts with the new qmtcode beside
  ; the old app, and that old app is started again. Running the update again
  ; completes it.
!ifdef QMTCODE_EXE
  !insertmacro InstallFile "${QMTCODE_EXE}" "${QMTCODE_NAME}"
!endif
  !insertmacro InstallFile "${SRC_EXE}" "${APP_EXE}"
  SetOverwrite on
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"

  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "QueryMT"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1

  ; qmt:// invite links open the app (per user, for this scheme only).
  ; `--` ends the options: a link with a stray quote cannot add any.
  WriteRegStr HKCU "Software\Classes\qmt" "" "URL:QueryMT invite link"
  WriteRegStr HKCU "Software\Classes\qmt" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\qmt\DefaultIcon" "" "$INSTDIR\${APP_EXE},0"
  WriteRegStr HKCU "Software\Classes\qmt\shell\open\command" "" '"$INSTDIR\${APP_EXE}" -- "%1"'

  ; Self-update: start the new version.
  ${If} $IsUpdate == 1
    ${UpdateLog} "Installed; starting the new version."
    Exec '"$INSTDIR\${APP_EXE}"'
  ${EndIf}
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\${QMTCODE_NAME}"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP_NAME}.lnk"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "Software\Classes\qmt"
SectionEnd
