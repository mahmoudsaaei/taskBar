!ifndef MUELLE_PRIVACY_PREFERENCES_INCLUDED
!define MUELLE_PRIVACY_PREFERENCES_INCLUDED

Var MuellePrivacyOffline

; Stack argument: the config directory. CREATE_NEW preserves any existing
; configuration, including one written after the installer page was shown.
Function MuelleApplyPrivacyPreferences
  Exch $0
  Push $1
  Push $2
  Push $3
  Push $4
  Push $5
  ClearErrors
  CreateDirectory "$0"
  IfErrors privacy_save_failed
  System::Call 'kernel32::CreateFileW(w "$0\config.json", i 0x40000000, i 0, p 0, i 1, i 0, p 0) p.r1'
  ${If} $1 = -1
    System::Call 'kernel32::GetLastError() i.r2'
    ${If} $2 = 80
    ${OrIf} $2 = 183
      Goto privacy_save_done
    ${EndIf}
    Goto privacy_save_failed
  ${EndIf}
  ; ASCII is also UTF-8. All other fields retain Config's normal defaults.
  StrCpy $3 '{"checkUpdates":false,"aiUsage":false,"weather":false}'
  StrLen $4 $3
  System::Call 'kernel32::WriteFile(p r1, m r3, i r4, *i .r2, p 0) i.r5'
  ${If} $5 <> 0
  ${AndIf} $2 = $4
    System::Call 'kernel32::FlushFileBuffers(p r1) i.r5'
  ${Else}
    StrCpy $5 0
  ${EndIf}
  System::Call 'kernel32::CloseHandle(p r1)'
  ${If} $5 = 0
    ; Only the file successfully created by this function is removed.
    Delete "$0\config.json"
    Goto privacy_save_failed
  ${EndIf}
privacy_save_done:
  ClearErrors
  Goto privacy_save_return
privacy_save_failed:
  SetErrors
privacy_save_return:
  Pop $5
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
FunctionEnd
!endif
