; Fail before NSIS copies any files or changes DisplayVersion. Silent NSIS
; extraction can otherwise skip a locked executable and still return zero.
; Application updates start just before the old process exits, so give Windows
; a short grace period to release its image and the core.
!macro CW_CHECK_REPLACEABLE NAME
  ${If} ${FileExists} "$INSTDIR\${NAME}"
    StrCpy $1 30
    ${Do}
      ClearErrors
      FileOpen $0 "$INSTDIR\${NAME}" a
      ${IfNot} ${Errors}
        FileClose $0
        ${ExitDo}
      ${EndIf}
      IntOp $1 $1 - 1
      ${If} $1 == 0
        MessageBox MB_ICONSTOP|MB_OK "Cannot replace ${NAME}. Close Clash Way and any programs using its files, then retry." /SD IDOK
        SetErrorLevel 32
        Abort
      ${EndIf}
      Sleep 100
    ${Loop}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  Push $0
  Push $1
  !insertmacro CW_CHECK_REPLACEABLE "${MAINBINARYNAME}.exe"
  !insertmacro CW_CHECK_REPLACEABLE "mihomo.exe"
  !insertmacro CW_CHECK_REPLACEABLE "ClashWayTun.exe"
  !insertmacro CW_CHECK_REPLACEABLE "uninstall.exe"
  Pop $1
  Pop $0
  ClearErrors
!macroend

; Never opt a fresh install into a system service. The helper checks the
; installed build and account before requesting UAC for an actual upgrade.
!macro NSIS_HOOK_POSTINSTALL
  Push $0
  ClearErrors
  ExecWait '"$INSTDIR\ClashWayTun.exe" sync' $0
  ${If} ${Errors}
  ${OrIf} $0 != 0
    MessageBox MB_ICONEXCLAMATION|MB_OK "TUN service upgrade was not completed. Retry in Windows TUN settings." /SD IDOK
  ${EndIf}
  Pop $0
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; A Tauri update keeps the registration until the new helper is installed.
  ${If} $UpdateMode != 1
    Push $0
    ClearErrors
    ExecWait '"$INSTDIR\ClashWayTun.exe" uninstall' $0
    ${If} ${Errors}
    ${OrIf} $0 != 0
      Pop $0
      MessageBox MB_ICONEXCLAMATION|MB_OK "Could not remove the TUN service. Close Clash Way and retry with administrator approval." /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
    Pop $0
  ${EndIf}
!macroend
