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

!macro DBINE_OPEN_WITH EXT
  WriteRegStr SHCTX "Software\Classes\.${EXT}\OpenWithProgids" "DBine.datafile" ""
!macroend

!macro DBINE_NOT_OPEN_WITH EXT
  DeleteRegValue SHCTX "Software\Classes\.${EXT}\OpenWithProgids" "DBine.datafile"
!macroend

; $0 = the user's PATH (HKCU, per-user install); $4 = 1 when it can't be
; read whole: ReadRegStr gives "" with the error flag for a value longer
; than NSIS_MAX_STRLEN, which must never be written back.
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
!macroend

; $1 = the PATH in $0 without any entry that is $INSTDIR\bin, written any
; way: in another case, with a trailing "\", or with %VARIABLES% such as
; %LOCALAPPDATA%\DBine\bin. $2 = how many entries were left out.
!macro DBINE_PATH_WITHOUT_CLI
  StrCpy $1 ""
  StrCpy $2 0
  StrCpy $5 "$0"
  StrCpy $8 "$INSTDIR\bin"
  ${Do}
    ${If} $5 == ""
      ${ExitDo}
    ${EndIf}
    ; The next entry: up to the first ";".
    StrCpy $6 0
    StrLen $7 $5
    ${Do}
      ${If} $6 >= $7
        ${ExitDo}
      ${EndIf}
      StrCpy $3 $5 1 $6
      ${If} $3 == ";"
        ${ExitDo}
      ${EndIf}
      IntOp $6 $6 + 1
    ${Loop}
    StrCpy $3 $5 $6
    IntOp $6 $6 + 1
    StrCpy $5 $5 "" $6
    ; Normalized: variables expanded, no trailing "\" ("==" ignores case).
    ExpandEnvStrings $9 $3
    ${Do}
      StrCpy $7 $9 1 -1
      ${If} $7 != "\"
        ${ExitDo}
      ${EndIf}
      StrCpy $9 $9 -1
    ${Loop}
    ${If} $9 == $8
      IntOp $2 $2 + 1
    ${ElseIf} $3 != ""
      ${If} $1 == ""
        StrCpy $1 $3
      ${Else}
        StrCpy $1 "$1;$3"
      ${EndIf}
    ${EndIf}
  ${Loop}
!macroend

!macro DBINE_PUSH_REGISTERS
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  Push $5
  Push $6
  Push $7
  Push $8
  Push $9
!macroend

!macro DBINE_POP_REGISTERS
  Pop $9
  Pop $8
  Pop $7
  Pop $6
  Pop $5
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

; Once, however many times the installer runs (an update, a reinstall):
; left as it is when it's there once, added when it isn't, and the
; duplicates removed when it's there more than once.
!macro DBINE_ADD_CLI_PATH
  !insertmacro DBINE_PUSH_REGISTERS
  !insertmacro DBINE_READ_USER_PATH
  ; What adding needs: the PATH, the folder and two ";".
  StrLen $1 $0
  StrLen $2 "$INSTDIR\bin"
  IntOp $1 $1 + $2
  IntOp $1 $1 + 2
  ${If} $4 == 1
  ${OrIf} $1 >= ${NSIS_MAX_STRLEN}
    DetailPrint "The user PATH is too long for the installer: $INSTDIR\bin was not added"
  ${Else}
    !insertmacro DBINE_PATH_WITHOUT_CLI
    ${If} $2 != 1
      ${If} $1 == ""
        StrCpy $1 "$INSTDIR\bin"
      ${Else}
        StrCpy $1 "$1;$INSTDIR\bin"
      ${EndIf}
      WriteRegExpandStr HKCU "Environment" "Path" $1
      SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=5000
    ${EndIf}
  ${EndIf}
  !insertmacro DBINE_POP_REGISTERS
!macroend

; Every entry of it, in any of its forms. Removing never makes the PATH
; longer: only the PATH and two ";" have to fit.
!macro DBINE_REMOVE_CLI_PATH
  !insertmacro DBINE_PUSH_REGISTERS
  !insertmacro DBINE_READ_USER_PATH
  StrLen $1 $0
  IntOp $1 $1 + 2
  ${If} $4 == 1
  ${OrIf} $1 >= ${NSIS_MAX_STRLEN}
    DetailPrint "The user PATH is too long for the installer: $INSTDIR\bin was not removed"
  ${ElseIf} $0 != ""
    !insertmacro DBINE_PATH_WITHOUT_CLI
    ${If} $2 > 0
      ${If} $1 == ""
        DeleteRegValue HKCU "Environment" "Path"
      ${Else}
        WriteRegExpandStr HKCU "Environment" "Path" $1
      ${EndIf}
      SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=5000
    ${EndIf}
  ${EndIf}
  !insertmacro DBINE_POP_REGISTERS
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
