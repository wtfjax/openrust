!include LogicLib.nsh

!define OPENRUST_LINK_COMMAND '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\"'

!macro OpenRustRegisterLink SCHEME
  Push $0
  Push $1
  ; HKCR also sees machine-wide associations. Leave another handler in place.
  ReadRegStr $0 HKCR "${SCHEME}\shell\open\command" ""
  EnumRegKey $1 HKCR "${SCHEME}" 0
  ${If} $1 == ""
    ClearErrors
    EnumRegValue $1 HKCR "${SCHEME}" 0
  ${Else}
    ClearErrors
  ${EndIf}
  ${If} $0 == "${OPENRUST_LINK_COMMAND}"
  ${OrIf} ${Errors}
    WriteRegStr HKCU "Software\Classes\${SCHEME}" "" "URL:OpenRust"
    WriteRegStr HKCU "Software\Classes\${SCHEME}" "URL Protocol" ""
    WriteRegStr HKCU "Software\Classes\${SCHEME}\DefaultIcon" "" '"$INSTDIR\${MAINBINARYNAME}.exe",0'
    WriteRegStr HKCU "Software\Classes\${SCHEME}\shell\open\command" "" "${OPENRUST_LINK_COMMAND}"
  ${EndIf}
  Pop $1
  Pop $0
!macroend

!macro OpenRustUnregisterLink SCHEME
  Push $0
  ReadRegStr $0 HKCU "Software\Classes\${SCHEME}\shell\open\command" ""
  ${If} $0 == "${OPENRUST_LINK_COMMAND}"
    DeleteRegKey HKCU "Software\Classes\${SCHEME}"
  ${EndIf}
  Pop $0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro OpenRustRegisterLink "openrust"
  !insertmacro OpenRustRegisterLink "openbot"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro OpenRustUnregisterLink "openrust"
  !insertmacro OpenRustUnregisterLink "openbot"
!macroend
