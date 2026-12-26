; Up to 0.3.4 the program was called rid-app.exe. The installer itself deletes the old file and corrects the
; Start menu and desktop shortcuts; what it does not know about is done here.
!define RID_OLD "$INSTDIR\rid-app.exe"

!macro NSIS_HOOK_PREINSTALL
  ; The installer only looks for the new name. A window of the old one would keep its file from being deleted.
  ${If} ${FileExists} "${RID_OLD}"
    !insertmacro CheckIfAppIsRunning "${RID_OLD}" "${PRODUCTNAME}"
  ${EndIf}
!macroend

; Explorer's menu entries (rid-core, shell.rs) name the program file.
!macro RidMenuEntry class verb argument
  ReadRegStr $0 HKLM "SOFTWARE\Classes\${class}\shell\${verb}\command" ""
  ${If} $0 == '"${RID_OLD}" ${argument} "%1"'
    WriteRegStr HKLM "SOFTWARE\Classes\${class}\shell\${verb}\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" ${argument} "%1"'
    WriteRegStr HKLM "SOFTWARE\Classes\${class}\shell\${verb}" "Icon" '"$INSTDIR\${MAINBINARYNAME}.exe"'
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro RidMenuEntry "exefile" "RidTrace" "--trace"
  !insertmacro RidMenuEntry "Msi.Package" "RidTrace" "--trace"
  !insertmacro RidMenuEntry "lnkfile" "RidUninstall" "--uninstall-shortcut"
!macroend
