; The NSIS installer's hooks (src-tauri/tauri.windows.conf.json):
;
; 1. "Open with DBine" for file types other apps own. Tauri's
;    fileAssociations (same config) make the app the type's default handler
;    (they set the extension's default class), which it does only for
;    database files and Parquet. For CSV, TSV, JSON, Excel and the generic
;    .db that would take them from Excel, an editor or another app, so here
;    DBine only adds itself to the extension's OpenWithProgids: it shows in
;    "Open with", and the default stays as it was.
;
; 2. The `dbine` command line (docs/cli.md): the installer puts
;    $INSTDIR\bin, which holds dbine.cmd, on the user's PATH, and the
;    uninstaller takes it off. A PATH too long for the installer to read
;    whole is left alone: writing back a cut one would lose the user's
;    entries.

!include "LogicLib.nsh"
!include "WinMessages.nsh"
!include "StrFunc.nsh"
${StrStr}
${UnStrRep}

!macro DBINE_OPEN_WITH EXT
  WriteRegStr SHCTX "Software\Classes\.${EXT}\OpenWithProgids" "DBine.datafile" ""
!macroend

!macro DBINE_NOT_OPEN_WITH EXT
  DeleteRegValue SHCTX "Software\Classes\.${EXT}\OpenWithProgids" "DBine.datafile"
!macroend

; $0 = the user's PATH (HKCU, per-user install); $4 = 1 when it can't be
; changed safely: too long for NSIS_MAX_STRLEN (ReadRegStr gives "" with
; the error flag for a value it can't hold), or too long to add to.
!macro DBINE_READ_USER_PATH
  StrCpy $4 0
  ClearErrors
  ReadRegStr $0 HKCU "Environment" "Path"
  ${If} ${Errors}
  ${AndIf} $0 == ""
    ; No value, or one too long to read: only the first may be written.
    StrCpy $1 0
    ${Do}
      ClearErrors
      EnumRegValue $3 HKCU "Environment" $1
      ${If} ${Errors}
      ${OrIf} $3 == ""
        ${ExitDo}
      ${EndIf}
      ${If} $3 == "Path"
        StrCpy $4 1
        ${ExitDo}
      ${EndIf}
      IntOp $1 $1 + 1
    ${Loop}
  ${EndIf}
  StrLen $1 $0
  StrLen $2 "$INSTDIR\bin"
  IntOp $1 $1 + $2
  IntOp $1 $1 + 2
  ${If} $1 >= ${NSIS_MAX_STRLEN}
    StrCpy $4 1
  ${EndIf}
!macroend

!macro DBINE_ADD_CLI_PATH
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  !insertmacro DBINE_READ_USER_PATH
  ${If} $4 == 1
    DetailPrint "The user PATH is too long for the installer: $INSTDIR\bin was not added"
  ${Else}
    ${StrStr} $3 ";$0;" ";$INSTDIR\bin;"
    ${If} $3 == ""
      ${If} $0 == ""
        StrCpy $0 "$INSTDIR\bin"
      ${Else}
        StrCpy $0 "$0;$INSTDIR\bin"
      ${EndIf}
      WriteRegExpandStr HKCU "Environment" "Path" $0
      SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=5000
    ${EndIf}
  ${EndIf}
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

!macro DBINE_REMOVE_CLI_PATH
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  !insertmacro DBINE_READ_USER_PATH
  ${If} $4 == 1
    DetailPrint "The user PATH is too long for the installer: $INSTDIR\bin was not removed"
  ${ElseIf} $0 != ""
    ${UnStrRep} $1 ";$0;" ";$INSTDIR\bin;" ";"
    ; Without the ";" added around it.
    StrCpy $1 $1 "" 1
    StrLen $2 $1
    IntOp $2 $2 - 1
    StrCpy $1 $1 $2
    ${If} $1 S!= $0
      ${If} $1 == ""
        DeleteRegValue HKCU "Environment" "Path"
      ${Else}
        WriteRegExpandStr HKCU "Environment" "Path" $1
      ${EndIf}
      SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=5000
    ${EndIf}
  ${EndIf}
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr SHCTX "Software\Classes\DBine.datafile" "" "DBine"
  WriteRegStr SHCTX "Software\Classes\DBine.datafile\DefaultIcon" "" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr SHCTX "Software\Classes\DBine.datafile\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  !insertmacro DBINE_OPEN_WITH "csv"
  !insertmacro DBINE_OPEN_WITH "tsv"
  !insertmacro DBINE_OPEN_WITH "json"
  !insertmacro DBINE_OPEN_WITH "jsonl"
  !insertmacro DBINE_OPEN_WITH "ndjson"
  !insertmacro DBINE_OPEN_WITH "xlsx"
  !insertmacro DBINE_OPEN_WITH "db"
  System::Call "shell32::SHChangeNotify(i 0x08000000, i 0x1000, p 0, p 0)"
  !insertmacro DBINE_ADD_CLI_PATH
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro DBINE_NOT_OPEN_WITH "csv"
  !insertmacro DBINE_NOT_OPEN_WITH "tsv"
  !insertmacro DBINE_NOT_OPEN_WITH "json"
  !insertmacro DBINE_NOT_OPEN_WITH "jsonl"
  !insertmacro DBINE_NOT_OPEN_WITH "ndjson"
  !insertmacro DBINE_NOT_OPEN_WITH "xlsx"
  !insertmacro DBINE_NOT_OPEN_WITH "db"
  DeleteRegKey SHCTX "Software\Classes\DBine.datafile"
  System::Call "shell32::SHChangeNotify(i 0x08000000, i 0x1000, p 0, p 0)"
  !insertmacro DBINE_REMOVE_CLI_PATH
!macroend
