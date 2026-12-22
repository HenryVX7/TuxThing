!define TUXTHING_QUIT_EVENT "Local\TuxThing.Quit"
!define TUXTHING_STOP_SCRIPT `$$paths = $$env:TUXTHING_APP, $$env:TUXTHING_SERVICE, $$env:TUXTHING_OLD_SERVICE; \
  $$me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value; \
  $$ours = Get-CimInstance Win32_Process | \
    Where-Object { $$paths -contains $$_.ExecutablePath -and (Invoke-CimMethod -InputObject $$_ -MethodName GetOwnerSid).Sid -eq $$me } | \
    ForEach-Object { Get-Process -Id $$_.ProcessId -ErrorAction Ignore }; \
  if ($$ours) { \
    $$ours | Wait-Process -Timeout 5 -ErrorAction Ignore; \
    $$ours | Where-Object { -not $$_.HasExited } | Stop-Process -Force -PassThru -ErrorAction Ignore | Wait-Process -Timeout 5 -ErrorAction Ignore \
  }`

!macro TUXTHING_STOP
  Push $0
  System::Call 'kernel32::OpenEventW(i 2, i 0, w "${TUXTHING_QUIT_EVENT}") p .r0'
  ${If} $0 <> 0
    System::Call 'kernel32::SetEvent(p r0)'
    System::Call 'kernel32::CloseHandle(p r0)'
  ${EndIf}
  Pop $0
  System::Call 'kernel32::SetEnvironmentVariableW(w "TUXTHING_APP", w "$INSTDIR\${MAINBINARYNAME}.exe")'
  System::Call 'kernel32::SetEnvironmentVariableW(w "TUXTHING_SERVICE", w "$INSTDIR\tuxthing.exe")'
  System::Call 'kernel32::SetEnvironmentVariableW(w "TUXTHING_OLD_SERVICE", w "$INSTDIR\tuxthing-rs.exe")'
  ExecShellWait "" "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" `-NoLogo -NoProfile -NonInteractive -Command "${TUXTHING_STOP_SCRIPT}"` SW_HIDE
!macroend

!macro NSIS_HOOK_PREINSTALL
  ${If} $INSTDIR == "$LOCALAPPDATA\${PRODUCTNAME}"
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\${PRODUCTNAME}"
    SetOutPath $INSTDIR
  ${EndIf}
  !insertmacro TUXTHING_STOP
!macroend

!macro NSIS_HOOK_POSTINSTALL
  Delete "$INSTDIR\tuxthing-rs.exe"
!macroend

!macro TUXTHING_DELETE_DATA
  Push $0
  StrCpy $0 1
  ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --delete-data' $0
  ${If} $0 <> 0
    MessageBox MB_OK|MB_ICONEXCLAMATION "Some of TuxThing's saved data could not be deleted." /SD IDOK
  ${EndIf}
  Pop $0
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro TUXTHING_STOP
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    !insertmacro TUXTHING_DELETE_DATA
  ${EndIf}
  Delete "$INSTDIR\tuxthing-rs.exe"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    ${If} $DeleteAppDataCheckboxState = 1
      DeleteRegKey HKCU "Software\TuxThing"
    ${Else}
      DeleteRegValue HKCU "Software\TuxThing" "StartAtSignInSet"
    ${EndIf}
  ${EndIf}
!macroend
