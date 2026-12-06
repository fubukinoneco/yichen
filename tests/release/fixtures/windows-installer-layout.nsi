; Synthetic NSIS directory/size/CWD evidence. No helper or target publication.
Unicode true
RequestExecutionLevel user
Name "YiChen installer layout fixture only"
OutFile "${OUTPUT_EXE}"
InstallDir "${EVIDENCE_ROOT}\uncreated-installation"
AutoCloseWindow true
ShowInstDetails nevershow

!include "MUI2.nsh"
Var Evidence
Var Failure
Var RequiredText
Var RequiredSize
Var ObservedCwd
!define MUI_PAGE_CUSTOMFUNCTION_SHOW DirectoryShown
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE DirectoryLeaving
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  StrCpy $Evidence "${EVIDENCE_ROOT}\layout-results.ini"
  IfFileExists "$Evidence" 0 +3
  SetErrorLevel 90
  Quit
  IfFileExists "$INSTDIR" 0 +3
  SetErrorLevel 90
  Quit
  FileOpen $0 "$Evidence" w
  FileWriteUTF16LE /BOM $0 "[fixture]$\r$\nkind=synthetic_directory_size_cwd_only$\r$\n"
  FileClose $0
  StrCpy $Failure ""
FunctionEnd

Function DirectoryShown
  SectionGetSize 0 $RequiredSize
  WriteINIStr "$Evidence" "directory" "required_kib" "$RequiredSize"
  StrCmpS $RequiredSize "${PAYLOAD_REQUIRED_KIB}" 0 directory_failed
  IfFileExists "$INSTDIR" directory_failed
  System::Call 'user32::PostMessageW(p $HWNDPARENT, i ${WM_COMMAND}, p 1, p 0)'
  Return
directory_failed:
  StrCpy $Failure "Directory page changed target or lost declared payload size."
  WriteINIStr "$Evidence" "fixture" "status" "failed"
  WriteINIStr "$Evidence" "fixture" "failure" "$Failure"
  SetErrorLevel 91
  Quit
FunctionEnd

Function DirectoryLeaving
  System::Call 'user32::GetWindowTextW(p $mui.DirectoryPage.SpaceRequired, w .r0, i ${NSIS_MAX_STRLEN}) i.r1'
  StrCpy $RequiredText $0
  WriteINIStr "$Evidence" "directory" "required_text" "$RequiredText"
  StrCmp $RequiredText "" 0 +5
  WriteINIStr "$Evidence" "fixture" "status" "failed"
  WriteINIStr "$Evidence" "fixture" "failure" "Directory page did not display required space."
  SetErrorLevel 91
  Quit
  IfFileExists "$INSTDIR" 0 directory_leave_ready
  WriteINIStr "$Evidence" "fixture" "status" "failed"
  WriteINIStr "$Evidence" "fixture" "failure" "Directory page created installation target."
  SetErrorLevel 91
  Quit
directory_leave_ready:
FunctionEnd

Function ExtractSyntheticPayload
  InitPluginsDir
  SetOutPath "$PLUGINSDIR\payload"
  File /r "${PAYLOAD_ROOT}\*"
  SetOutPath "$PLUGINSDIR"
FunctionEnd

Section
  AddSize ${PAYLOAD_REQUIRED_KIB}
  IfFileExists "$INSTDIR" fixture_failed
  Call ExtractSyntheticPayload
  IfFileExists "$INSTDIR" fixture_failed
  System::Call 'kernel32::GetCurrentDirectoryW(i ${NSIS_MAX_STRLEN}, w .r0) i.r1'
  StrCpy $ObservedCwd $0
  WriteINIStr "$Evidence" "extraction" "outdir" "$OUTDIR"
  WriteINIStr "$Evidence" "extraction" "cwd" "$ObservedCwd"
  StrCmpS $OUTDIR $PLUGINSDIR 0 fixture_failed
  StrCmpS $ObservedCwd $PLUGINSDIR 0 fixture_failed
  WriteINIStr "$Evidence" "fixture" "status" "passed"
  WriteINIStr "$Evidence" "fixture" "target_created" "false"
  SetErrorLevel 0
  Goto fixture_done
fixture_failed:
  WriteINIStr "$Evidence" "fixture" "status" "failed"
  WriteINIStr "$Evidence" "fixture" "failure" "Target appeared or extraction left the private temp CWD."
  SetErrorLevel 91
fixture_done:
SectionEnd
