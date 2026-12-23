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
