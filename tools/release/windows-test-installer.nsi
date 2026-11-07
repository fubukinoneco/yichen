Unicode true
RequestExecutionLevel user
SetCompressor /FINAL lzma
SetCompressorDictSize 32
CRCCheck force
; Keep the first System invocation independent of all subsequent payload data.
ReserveFile /plugin System.dll
AllowSkipFiles off
ShowInstDetails show
!ifndef PAYLOAD_INTERNAL
!define PAYLOAD_INTERNAL 0
!endif
!ifndef PAYLOAD_FRESH_ONLY
!define PAYLOAD_FRESH_ONLY 0
!endif
!ifndef PAYLOAD_CPU_DATA
!define PAYLOAD_CPU_DATA 0
!endif
!ifndef PAYLOAD_PROGRAM_ARCHIVE
!define PAYLOAD_PROGRAM_ARCHIVE 0
!endif
!ifndef PAYLOAD_TEMPORARY_REQUIRED_BYTES
!define PAYLOAD_TEMPORARY_REQUIRED_BYTES ${PAYLOAD_REQUIRED_BYTES}
!endif
!ifndef PAYLOAD_TEMPORARY_REQUIRED_KIB
!define PAYLOAD_TEMPORARY_REQUIRED_KIB ${PAYLOAD_REQUIRED_KIB}
!endif
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  !if ${PAYLOAD_CPU_DATA} == 1
    !error "Whole-program and legacy CPU payloads cannot be combined."
  !endif
  !define FRESH_DEPENDENCY_PROFILE core_only
!else
  !define FRESH_DEPENDENCY_PROFILE cpu
!endif
!ifndef PAYLOAD_VERSION
!define PAYLOAD_VERSION "0.1.0"
!endif
!ifdef PAYLOAD_FILE_VERSION
VIProductVersion "${PAYLOAD_FILE_VERSION}"
VIAddVersionKey /LANG=2052 "ProductName" "易辰"
VIAddVersionKey /LANG=2052 "ProductVersion" "${PAYLOAD_VERSION}"
VIAddVersionKey /LANG=2052 "FileVersion" "${PAYLOAD_VERSION}"
VIAddVersionKey /LANG=2052 "FileDescription" "易辰本机安装与更新"
!endif
!if ${PAYLOAD_INTERNAL} == 1
Name "易辰 ${PAYLOAD_VERSION} 内部正式版"
InstallDir "$LOCALAPPDATA\YiChen"
BrandingText "易辰内部正式版 · 普通用户本机程序维护 · 未声明发布者签名"
!else
Name "易辰测试安装与更新"
InstallDir "$LOCALAPPDATA\YiChen-Test"
BrandingText "易辰测试包 · 普通用户本机程序维护"
!endif
OutFile "${OUTPUT_EXE}"
InstallButtonText "执行"

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "nsDialogs.nsh"
!define MUI_ABORTWARNING
!define MUI_CUSTOMFUNCTION_ABORT GuardMaintenanceAbort

Var InstallMode
Var UpdateRoot
Var BackupRoot
Var ReceiptPath
Var ResultPath
Var ReceiptExplicit
Var ResultExplicit
Var SilentConfirmed
Var UpdateConfirmed
Var PayloadReady
Var PreviewReady
Var PreviewAttempted
Var PreviewInputRoot
Var PreviewNumber
Var PreviewRoot
Var PreviewBackup
Var PreviewUI
Var ResultUI
Var DataRoot
Var PreviewLayout
Var CurrentVersion
Var CurrentBuild
Var CandidateVersion
Var CandidateBuild
Var MaintenanceRunning
Var OperationStage
Var OperationStarted
Var StageText
Var HelperOutput
Var HelperSequence
Var HelperOutputPath
Var HelperOutputHandle
Var HelperInputHandle
Var HelperProcess
Var HelperProcessInfo
Var HelperStartupInfo
Var HelperSecurity
Var HelperCommandBuffer
Var HelperAttributes
Var HelperAttributesReady
Var HelperHandleList
Var HelperProgressPath
Var HelperProgressStage
Var HelperLastPhaseText
Var HelperStartedTick
Var HelperElapsedSeconds
Var HelperLastElapsed
Var HelperPhaseText
Var HelperExit
Var ResultExit
Var ResultTitle
Var ResultText
Var ResultOutcome
Var ResultPhase
Var ResultError
Var ResultSession
Var ResultJournal
Var ResultActiveBuild
Var Dialog
Var FreshRadio
Var UpdateRadio
Var TargetInput
Var ConfirmInput
Var Summary
Var ResultDetailsButton
Var ResultDetailsVisible
Var HelperCommand
Var HelperExecutable
Var QuotedUpdateRoot
Var QuotedBackupRoot
Var QuotedReceiptPath
Var QuotedResultPath
Var QuotedInstallDir
Var FreshHelperOutput
Var DependencyReportPath
Var CpuDataArchive
Var QuotedCpuDataArchive
Var CpuDataOutput
Var PathHint
Var PathHintFont

CompletedText "$ResultTitle"

!macro QuoteTransportPath VALUE OUTPUT FAILURE
  Push "${VALUE}"
  Call IsTransportPath
  Pop $0
  StrCmpS $0 "true" 0 ${FAILURE}
  Push "${VALUE}"
  Call QuoteWindowsPath
  Pop ${OUTPUT}
!macroend

!if ${NSIS_PTR_SIZE} == 8
!define HELPER_SA_SIZE 24
!define HELPER_SA_INHERIT 16
!define HELPER_STARTUP_SIZE 112
!define HELPER_STARTUP_FLAGS 60
!define HELPER_STARTUP_INPUT 80
!define HELPER_STARTUP_OUTPUT 88
!define HELPER_STARTUP_ERROR 96
!define HELPER_STARTUP_ATTRIBUTES 104
!define HELPER_PROCESS_INFO_SIZE 24
!define HELPER_HANDLE_LIST_SIZE 16
!else
!define HELPER_SA_SIZE 12
!define HELPER_SA_INHERIT 8
!define HELPER_STARTUP_SIZE 72
!define HELPER_STARTUP_FLAGS 44
!define HELPER_STARTUP_INPUT 56
!define HELPER_STARTUP_OUTPUT 60
!define HELPER_STARTUP_ERROR 64
!define HELPER_STARTUP_ATTRIBUTES 68
!define HELPER_PROCESS_INFO_SIZE 16
!define HELPER_HANDLE_LIST_SIZE 8
!endif

!macro HelperStructureField BASE OFFSET TYPE VALUE
  System::Int64Op ${BASE} + ${OFFSET}
  Pop $0
  System::Call '*$0(${TYPE} ${VALUE})'
!macroend

!include "${__FILEDIR__}\windows-test-installer-contract.nsh"

Page custom ModePage ModePageLeave
!define MUI_PAGE_CUSTOMFUNCTION_PRE FreshDirectoryPagePre
!define MUI_PAGE_CUSTOMFUNCTION_SHOW FreshDirectoryPageShow
!define MUI_DIRECTORYPAGE_TEXT_TOP "请选择尚不存在的新目录。所需空间含完整程序及 64 MiB 余量；临时目录另需至少 ${PAYLOAD_TEMPORARY_REQUIRED_KIB} KiB，同盘时须同时满足两处空间。"
!insertmacro MUI_PAGE_DIRECTORY
Page custom UpdateTargetsPage UpdateTargetsPageLeave
!define MUI_PAGE_CUSTOMFUNCTION_PRE PreviewProgressPagePre
!define MUI_PAGE_CUSTOMFUNCTION_SHOW PreviewProgressPageShow
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE ProgressPageLeave
!define MUI_INSTFILESPAGE_FINISHHEADER_TEXT "$ResultTitle"
!define MUI_INSTFILESPAGE_FINISHHEADER_SUBTEXT "$ResultText"
!insertmacro MUI_PAGE_INSTFILES
Page custom UpdateConfirmationPage UpdateConfirmationPageLeave
!define MUI_PAGE_CUSTOMFUNCTION_PRE ExecuteProgressPagePre
!define MUI_PAGE_CUSTOMFUNCTION_SHOW ExecuteProgressPageShow
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE ProgressPageLeave
!define MUI_INSTFILESPAGE_FINISHHEADER_TEXT "$ResultTitle"
!define MUI_INSTFILESPAGE_FINISHHEADER_SUBTEXT "$ResultText"
!insertmacro MUI_PAGE_INSTFILES
Page custom ResultPage
!insertmacro MUI_LANGUAGE "SimpChinese"

Function .onInit
  StrCpy $InstallMode "fresh"
  StrCpy $PayloadReady "0"
  StrCpy $PreviewReady "0"
  StrCpy $PreviewAttempted "0"
  StrCpy $PreviewNumber "0"
  StrCpy $MaintenanceRunning "0"
  StrCpy $OperationStage "execute"
  StrCpy $OperationStarted "0"
  StrCpy $SilentConfirmed "0"
  StrCpy $UpdateConfirmed "0"
  StrCpy $ReceiptExplicit "0"
  StrCpy $ResultExplicit "0"
  StrCpy $ResultExit "2"
  StrCpy $ResultTitle "尚未执行"
  StrCpy $ResultText "没有执行安装或更新。"
  ${GetParameters} $R0
  Call ReadDiagnosticOption
  Call OpenDiagnostic
  !insertmacro DiagnosticEvent "options" "started" "" "" "none"
  ClearErrors
  ${GetOptions} $R0 "/UPDATE" $R1
  IfErrors no_update_option
  StrCmp $R1 "" 0 invalid_options
  StrCpy $InstallMode "update"
no_update_option:
  ClearErrors
  ${GetOptions} $R0 "/CONFIRMUPDATE" $R1
  IfErrors no_confirm_option
  StrCmp $R1 "" 0 invalid_options
  StrCpy $SilentConfirmed "1"
no_confirm_option:
  ${GetOptions} $R0 "/TARGET=" $UpdateRoot
  ${GetOptions} $R0 "/BACKUP=" $BackupRoot
  ${GetOptions} $R0 "/RECEIPT=" $ReceiptPath
  ${GetOptions} $R0 "/RESULT=" $ResultPath
  StrCmp $ReceiptPath "" +2
  StrCpy $ReceiptExplicit "1"
  StrCmp $ResultPath "" +2
  StrCpy $ResultExplicit "1"
  StrCmp $InstallMode "update" update_options
  StrCmp "$UpdateRoot$BackupRoot$ReceiptPath$ResultPath$SilentConfirmed" "0" options_ready invalid_options
update_options:
  IfSilent update_silent_options
  ; The interactive flow always uses the helper-owned, installation-local backup.
  StrCmp $BackupRoot "" options_ready invalid_options
update_silent_options:
  StrCmp $UpdateRoot "" invalid_options
  StrCmp $ReceiptPath "" invalid_options
  StrCmp $ResultPath "" invalid_options
  StrCmp $SilentConfirmed "1" 0 invalid_options
options_ready:
!if ${PAYLOAD_FRESH_ONLY} == 1
  StrCmp $InstallMode "update" invalid_options
!endif
  !insertmacro DiagnosticEvent "options" "passed" "" "" "none"
  Return
invalid_options:
  !insertmacro DiagnosticEvent "options" "failed" "" "installer.invalid_options" "wrapper"
  Call FinalizeDiagnostic
  SetErrorLevel 2
  MessageBox MB_OK|MB_ICONSTOP "更新参数不完整或不适用。静默更新必须明确指定 /UPDATE /TARGET= /RECEIPT= /RESULT= /CONFIRMUPDATE；临时备份默认由维护器在安装内管理。交互更新不能指定 /BACKUP=；新安装不能隐式更新已有安装。" /SD IDOK
  Quit
FunctionEnd

Function ModePage
!if ${PAYLOAD_FRESH_ONLY} == 1
  StrCpy $InstallMode "fresh"
  Abort
!endif
  !insertmacro MUI_HEADER_TEXT "选择操作" "新安装与已有安装更新使用不同的受保护入口。"
  nsDialogs::Create 1018
  Pop $Dialog
  StrCmp $Dialog "error" 0 +2
  Abort
  ${NSD_CreateRadioButton} 0 6u 100% 18u "新安装"
  Pop $FreshRadio
  ${NSD_CreateLabel} 12u 27u 94% 28u "只接受尚不存在的新目录；不接管已有安装或个人数据。"
  Pop $0
  ${NSD_CreateRadioButton} 0 66u 100% 18u "更新已有安装"
  Pop $UpdateRadio
  ${NSD_CreateLabel} 12u 87u 94% 45u "选择已有安装。临时备份在该安装内自动管理；仅更新整包程序，保留原 Data 和身份。无法安全维护时停止，不强制结束任务。"
  Pop $0
  StrCmp $InstallMode "update" mode_update
  ${NSD_Check} $FreshRadio
  Goto mode_show
mode_update:
  ${NSD_Check} $UpdateRadio
mode_show:
  nsDialogs::Show
FunctionEnd

Function ModePageLeave
  ${NSD_GetState} $UpdateRadio $0
  StrCmp $0 ${BST_CHECKED} 0 fresh_mode
  StrCpy $InstallMode "update"
  Return
fresh_mode:
  StrCpy $InstallMode "fresh"
  StrCpy $UpdateConfirmed "0"
FunctionEnd

Function FreshDirectoryPagePre
  StrCmp $InstallMode "fresh" +2
  Abort
FunctionEnd

Function FreshDirectoryPageShow
  StrCmp $PathHintFont "" 0 +2
  CreateFont $PathHintFont "SimSun" 8
  ; This is a native MUI page, not an nsDialogs-owned dialog.
  ; Keep the directory group and both disk-space labels at their original positions.
  System::Call '*(i 0, i 106, i 300, i 114) p.r0'
  System::Call 'user32::MapDialogRect(p $mui.DirectoryPage, p r0)'
  System::Call '*$0(i.r1, i.r2, i.r3, i.r4)'
  IntOp $3 $3 - $1
  IntOp $4 $4 - $2
  System::Call 'user32::CreateWindowExW(i 0, w "STATIC", w "建议安装路径越短越好，避免路径过长导致部分依赖或组件异常。", i ${WS_CHILD}|${WS_VISIBLE}, i r1, i r2, i r3, i r4, p $mui.DirectoryPage, p 0, p 0, p 0) p .s'
  Pop $PathHint
  System::Free $0
  SendMessage $PathHint ${WM_SETFONT} $PathHintFont 1
  SetCtlColors $PathHint "C00000" transparent
FunctionEnd

Function UpdateTargetsPage
  StrCmp $InstallMode "update" +2
  Abort
  !insertmacro MUI_HEADER_TEXT "选择已有安装" "原 Data 由安装描述自动推导，不能另选或替换。"
  nsDialogs::Create 1018
  Pop $Dialog
  StrCmp $Dialog "error" 0 +2
  Abort
  ${NSD_CreateLabel} 0 0 100% 12u "已有安装目录"
  Pop $0
  ${NSD_CreateDirRequest} 0 17u 245u 14u "$UpdateRoot"
  Pop $TargetInput
  ${NSD_CreateBrowseButton} 251u 16u 49u 16u "浏览..."
  Pop $0
  ${NSD_OnClick} $0 BrowseUpdateRoot
  StrCmp $PathHintFont "" 0 +2
  CreateFont $PathHintFont "SimSun" 8
  ${NSD_CreateLabel} 0 36u 100% 8u "建议安装路径越短越好，避免路径过长导致部分依赖或组件异常。"
  Pop $PathHint
  SendMessage $PathHint ${WM_SETFONT} $PathHintFont 1
  SetCtlColors $PathHint "C00000" transparent
  ${NSD_CreateLabel} 0 54u 100% 34u "本次临时备份由维护器在所选安装内自动生成；更新成功后自动清理。失败时仅在能够安全恢复的情况下自动回退，实际结果会明确显示。"
  Pop $0
  ${NSD_CreateLabel} 0 98u 100% 34u "请先自行关闭易辰及相关运行任务；安装器不会强杀进程、取消任务、提权或要求易辰密码。"
  Pop $0
  nsDialogs::Show
FunctionEnd

Function BrowseUpdateRoot
  Pop $0
  nsDialogs::SelectFolderDialog "选择已有易辰安装目录" "$UpdateRoot"
  Pop $0
  StrCmp $0 "error" +2
  ${NSD_SetText} $TargetInput $0
FunctionEnd

Function UpdateTargetsPageLeave
  ${NSD_GetText} $TargetInput $UpdateRoot
  StrCmp $UpdateRoot "" missing_target
  StrCmpS $UpdateRoot $PreviewInputRoot 0 changed_target
  Return
changed_target:
  StrCpy $PreviewReady "0"
  StrCpy $PreviewAttempted "0"
  StrCpy $UpdateConfirmed "0"
  Return
missing_target:
  MessageBox MB_OK|MB_ICONSTOP "请选择已有安装目录。" /SD IDOK
  Abort
FunctionEnd

Function PreviewProgressPagePre
  ; Even skipped InstFiles pages have an implicit completed page.
  ; Suppress it before any skip branch, not the explicit confirmation page.
  SetAutoClose true
  StrCmp $InstallMode "update" 0 preview_page_skip
  StrCmp $PreviewReady "1" preview_page_skip
  StrCmp $PreviewAttempted "1" preview_page_skip
  StrCpy $PreviewAttempted "1"
  StrCpy $PreviewInputRoot $UpdateRoot
  StrCpy $OperationStage "preview"
  StrCpy $MaintenanceRunning "1"
  StrCpy $ResultTitle "正在准备更新"
  StrCpy $ResultText "仅展开候选程序并检查更新范围，尚未更新所选安装。"
  Return
preview_page_skip:
  Abort
FunctionEnd

Function ExecuteProgressPagePre
  StrCmp $OperationStarted "1" execute_page_skip
  StrCmp $InstallMode "update" 0 execute_page_ready
  StrCmp $PreviewReady "1" 0 execute_page_skip
  StrCmp $UpdateConfirmed "1" 0 execute_page_skip
execute_page_ready:
  ; Go directly to our concise result page, not NSIS's technical completed-log page.
  SetAutoClose true
  StrCpy $OperationStage "execute"
  StrCpy $MaintenanceRunning "1"
  Return
execute_page_skip:
  Abort
FunctionEnd

Function StartOperationProgress
  ; InstFiles starts NSIS's native install_thread after this SHOW callback returns.
  ; Do not run File /r, helpers, or interpreter timer callbacks on the UI thread.
  GetDlgItem $0 $HWNDPARENT 1
  EnableWindow $0 0
  GetDlgItem $0 $HWNDPARENT 3
  EnableWindow $0 0
  GetDlgItem $0 $HWNDPARENT 2
  EnableWindow $0 0
  System::Call 'user32::GetWindowLongW(p $mui.InstFilesPage.ProgressBar, i -16) i.r0'
  IntOp $0 $0 | 0x8
  System::Call 'user32::SetWindowLongW(p $mui.InstFilesPage.ProgressBar, i -16, i r0) i'
  ; PBM_SETMARQUEE: helper work has no trustworthy percentage.
  SendMessage $mui.InstFilesPage.ProgressBar 0x40A 1 40
FunctionEnd

Function PreviewProgressPageShow
  !insertmacro MUI_HEADER_TEXT "正在准备更新" "展开候选并校验更新范围；此阶段不修改原安装。"
  Call StartOperationProgress
FunctionEnd

Function ExecuteProgressPageShow
  !insertmacro MUI_HEADER_TEXT "正在执行本机程序维护" "请等待正式结果；运行期间不能重复执行或中断。"
  Call StartOperationProgress
FunctionEnd

Function ProgressPageLeave
  ; Reject even an unsolicited Next notification until the native worker is done.
  StrCmp $MaintenanceRunning "1" 0 +2
  Abort
FunctionEnd

Function ShowOperationStage
  DetailPrint "$StageText"
  IfSilent operation_stage_done
  SendMessage $mui.InstFilesPage.Text ${WM_SETTEXT} 0 "STR:$StageText"
operation_stage_done:
FunctionEnd

Function FinishOperationProgress
  IfSilent operation_progress_finished
  SendMessage $mui.InstFilesPage.ProgressBar 0x40A 0 0
operation_progress_finished:
  StrCpy $MaintenanceRunning "0"
FunctionEnd

Function ReadHelperOutput
  ; Rust's CLI output is UTF-8. A regular file avoids waiting for descendant pipe EOF.
  StrCpy $HelperOutput ""
  System::Call 'kernel32::CreateFileW(w "$HelperOutputPath", i 0x80000000, i 3, p 0, i 3, i 0x80, p 0) p.r1'
  StrCmp $1 "-1" helper_output_done
  System::Alloc 768
  Pop $2
  StrCmp $2 "0" helper_output_close
  System::Call 'kernel32::ReadFile(p r1, p r2, i 768, *i .r3, p 0) i.r4'
  StrCmp $4 "0" helper_output_free
  StrCmp $3 "0" helper_output_free
  System::Call 'kernel32::MultiByteToWideChar(i 65001, i 0, p r2, i r3, w .r0, i ${NSIS_MAX_STRLEN}) i.r4'
  StrCmp $4 "0" helper_output_free
  StrCpy $HelperOutput $0
helper_output_free:
  System::Free $2
helper_output_close:
  System::Call 'kernel32::CloseHandle(p r1)'
helper_output_done:
FunctionEnd

Function RefreshHelperProgress
  System::Call 'kernel32::GetTickCount() i.r0'
  IntOp $HelperElapsedSeconds $0 - $HelperStartedTick
  IntOp $HelperElapsedSeconds $HelperElapsedSeconds / 1000
  StrCmp $HelperElapsedSeconds $HelperLastElapsed helper_progress_done
  StrCpy $HelperLastElapsed $HelperElapsedSeconds
  StrCpy $HelperPhaseText $HelperLastPhaseText
  StrCmp $HelperProgressPath "" helper_progress_render
  ; This optional projection is observation only. A partial read keeps the last stage.
  ReadINIStr $0 "$HelperProgressPath" "progress" "schema_version"
  StrCmpS $0 "1" 0 helper_progress_render
  ReadINIStr $HelperProgressStage "$HelperProgressPath" "progress" "stage"
  StrCmp $HelperProgressStage "" helper_progress_render
  StrCmpS $HelperProgressStage "preparing" progress_preparing
  StrCmpS $HelperProgressStage "prepared" progress_preparing
  StrCmpS $HelperProgressStage "checking" progress_checking
  StrCmpS $HelperProgressStage "waiting_for_cold_stop" progress_waiting
  StrCmpS $HelperProgressStage "staging" progress_staging
  StrCmpS $HelperProgressStage "data_inspected" progress_inspected
  StrCmpS $HelperProgressStage "backing_up" progress_backup
  StrCmpS $HelperProgressStage "backup_complete" progress_backup_complete
  StrCmpS $HelperProgressStage "replacing_program" progress_replacing
  StrCmpS $HelperProgressStage "activated_without_data_migration" progress_activated
  StrCmpS $HelperProgressStage "preserving_failed_state" progress_preserving
  StrCmpS $HelperProgressStage "restoring" progress_restoring
  StrCmpS $HelperProgressStage "rolled_back" progress_restored
  StrCmpS $HelperProgressStage "blocked" progress_blocked
  StrCmpS $HelperProgressStage "launching" progress_launching
  StrCmpS $HelperProgressStage "cleaning_temporary_backup" progress_cleaning
  StrCmpS $HelperProgressStage "completed" progress_completed helper_progress_render
progress_preparing:
  StrCpy $HelperPhaseText "正在准备维护事务。"
  Goto helper_progress_render
progress_checking:
  StrCpy $HelperPhaseText "正在检查程序、数据与维护条件。"
  Goto helper_progress_render
progress_waiting:
  StrCpy $HelperPhaseText "正在等待安全冷停；不会强制结束任务。"
  Goto helper_progress_render
progress_staging:
  StrCpy $HelperPhaseText "正在暂存并校验候选程序。"
  Goto helper_progress_render
progress_inspected:
  StrCpy $HelperPhaseText "原 Data 检查完成，正在继续维护。"
  Goto helper_progress_render
progress_backup:
  StrCpy $HelperPhaseText "正在备份当前程序与原 Data。"
  Goto helper_progress_render
progress_backup_complete:
  StrCpy $HelperPhaseText "完整备份已完成，正在继续维护。"
  Goto helper_progress_render
progress_replacing:
  StrCpy $HelperPhaseText "正在部署并激活候选程序。"
  Goto helper_progress_render
progress_activated:
  StrCpy $HelperPhaseText "程序已激活，正在完成后续检查。"
  Goto helper_progress_render
progress_preserving:
  StrCpy $HelperPhaseText "正在保留失败现场与恢复材料。"
  Goto helper_progress_render
progress_restoring:
  StrCpy $HelperPhaseText "正在自动恢复原程序与 Data。"
  Goto helper_progress_render
progress_restored:
  StrCpy $HelperPhaseText "维护器报告恢复完成，正在等待正式结果。"
  Goto helper_progress_render
progress_blocked:
  StrCpy $HelperPhaseText "维护已停止，正在等待正式结果。"
  Goto helper_progress_render
progress_launching:
  StrCpy $HelperPhaseText "正在交接启动新版本。"
  Goto helper_progress_render
progress_cleaning:
  StrCpy $HelperPhaseText "正在清理本次临时备份与暂存。"
  Goto helper_progress_render
progress_completed:
  StrCpy $HelperPhaseText "维护器已结束处理，正在核对正式结果。"
helper_progress_render:
  StrCpy $HelperLastPhaseText $HelperPhaseText
  IfSilent helper_progress_done
  SendMessage $mui.InstFilesPage.Text ${WM_SETTEXT} 0 "STR:$HelperPhaseText 已用 $HelperElapsedSeconds 秒"
helper_progress_done:
FunctionEnd

Function RunHelper
  ; Only InstFiles's worker calls this function. No NSIS callback runs concurrently.
  StrCmp $HelperProcess "" helper_run_start
  StrCmp $HelperProcess "0" helper_run_start
  StrCpy $HelperExit "installer.helper_already_running"
  StrCpy $HelperOutput "installer.helper_already_running: wait for the owned process."
  Return
helper_run_start:
  StrCpy $HelperExit "installer.helper_launch_failed"
  StrCpy $HelperOutput ""
  StrCpy $HelperProcess "0"
  StrCpy $HelperOutputHandle "-1"
  StrCpy $HelperInputHandle "-1"
  StrCpy $HelperSecurity "0"
  StrCpy $HelperStartupInfo "0"
  StrCpy $HelperProcessInfo "0"
  StrCpy $HelperCommandBuffer "0"
  StrCpy $HelperAttributes "0"
  StrCpy $HelperAttributesReady "0"
  StrCpy $HelperHandleList "0"
  IntOp $HelperSequence $HelperSequence + 1
  StrCpy $HelperOutputPath "$PLUGINSDIR\helper-$HelperSequence.utf8.log"
  System::Call 'kernel32::GlobalAlloc(i 0x40, p ${HELPER_SA_SIZE}) p.s'
  Pop $HelperSecurity
  StrCmp $HelperSecurity "0" helper_launch_failed
  !insertmacro HelperStructureField $HelperSecurity 0 i ${HELPER_SA_SIZE}
  !insertmacro HelperStructureField $HelperSecurity ${HELPER_SA_INHERIT} i 1
  System::Call 'kernel32::CreateFileW(w "$HelperOutputPath", i 0x40000000, i 1, p $HelperSecurity, i 1, i 0x80, p 0) p.s'
  Pop $HelperOutputHandle
  StrCmp $HelperOutputHandle "-1" helper_launch_failed
  System::Call 'kernel32::CreateFileW(w "NUL", i 0x80000000, i 3, p $HelperSecurity, i 3, i 0x80, p 0) p.s'
  Pop $HelperInputHandle
  StrCmp $HelperInputHandle "-1" helper_launch_failed
  System::Call 'kernel32::GlobalAlloc(i 0x40, p ${HELPER_STARTUP_SIZE}) p.s'
  Pop $HelperStartupInfo
  StrCmp $HelperStartupInfo "0" helper_launch_failed
  !insertmacro HelperStructureField $HelperStartupInfo 0 i ${HELPER_STARTUP_SIZE}
  !insertmacro HelperStructureField $HelperStartupInfo ${HELPER_STARTUP_FLAGS} i 0x100
  !insertmacro HelperStructureField $HelperStartupInfo ${HELPER_STARTUP_INPUT} p $HelperInputHandle
  !insertmacro HelperStructureField $HelperStartupInfo ${HELPER_STARTUP_OUTPUT} p $HelperOutputHandle
  !insertmacro HelperStructureField $HelperStartupInfo ${HELPER_STARTUP_ERROR} p $HelperOutputHandle
  ; STARTUPINFOEX's allow-list prevents inheriting unrelated handles from the wrapper.
  System::Call 'kernel32::InitializeProcThreadAttributeList(p 0, i 1, i 0, *p .r1) i'
  System::Alloc $1
  Pop $HelperAttributes
  StrCmp $HelperAttributes "0" helper_launch_failed
  System::Call 'kernel32::InitializeProcThreadAttributeList(p $HelperAttributes, i 1, i 0, *p r1) i.r2'
  StrCmp $2 "0" helper_launch_failed
  StrCpy $HelperAttributesReady "1"
  System::Call '*(p $HelperInputHandle, p $HelperOutputHandle) p.s'
  Pop $HelperHandleList
  StrCmp $HelperHandleList "0" helper_launch_failed
  System::Call 'kernel32::UpdateProcThreadAttribute(p $HelperAttributes, i 0, p 0x20002, p $HelperHandleList, p ${HELPER_HANDLE_LIST_SIZE}, p 0, p 0) i.r1'
  StrCmp $1 "0" helper_launch_failed
  !insertmacro HelperStructureField $HelperStartupInfo ${HELPER_STARTUP_ATTRIBUTES} p $HelperAttributes
  System::Call 'kernel32::GlobalAlloc(i 0x40, p ${HELPER_PROCESS_INFO_SIZE}) p.s'
  Pop $HelperProcessInfo
  StrCmp $HelperProcessInfo "0" helper_launch_failed
  System::StrAlloc ${NSIS_MAX_STRLEN}
  Pop $HelperCommandBuffer
  StrCmp $HelperCommandBuffer "0" helper_launch_failed
  ; The command contains quotes. Pass registers, never splice it into System's grammar.
  StrCpy $1 $HelperCommand
  System::Call 'kernel32::lstrcpynW(p $HelperCommandBuffer, w r1, i ${NSIS_MAX_STRLEN}) p'
  StrCpy $2 "$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe"
  StrCmp $HelperExecutable "" +2
  StrCpy $2 $HelperExecutable
  StrCpy $3 "$PLUGINSDIR"
  System::Call 'kernel32::CreateProcessW(w r2, p $HelperCommandBuffer, p 0, p 0, i 1, i 0x8080000, p 0, w r3, p $HelperStartupInfo, p $HelperProcessInfo) i.r1'
  StrCmp $1 "0" helper_launch_failed
  System::Call '*$HelperProcessInfo(p .s, p .r1)'
  Pop $HelperProcess
  System::Call 'kernel32::CloseHandle(p r1)'
  System::Call 'kernel32::GetTickCount() i.s'
  Pop $HelperStartedTick
  StrCpy $HelperLastElapsed "-1"
  StrCpy $HelperLastPhaseText $StageText
helper_wait:
  Call RefreshHelperProgress
  System::Call 'kernel32::WaitForSingleObject(p $HelperProcess, i 200) i.r0'
  StrCmp $0 "0" helper_exited
  StrCmp $0 "258" helper_wait
  ; An observation error is never permission to kill, detach, or clean live payload.
  StrCpy $StageText "维护进程状态暂时无法读取，继续等待；请勿结束进程。"
  Sleep 200
  Goto helper_wait
helper_exited:
  System::Call 'kernel32::GetExitCodeProcess(p $HelperProcess, *i .r1) i.r0'
  StrCmp $0 "0" 0 +2
  StrCpy $1 "installer.helper_exit_unreadable"
  StrCpy $HelperExit $1
  System::Call 'kernel32::CloseHandle(p $HelperProcess)'
  StrCpy $HelperProcess "0"
  Goto helper_release
helper_launch_failed:
  System::Call 'kernel32::GetLastError() i.r0'
  StrCpy $HelperOutput "installer.helper_launch_failed: Win32=$0"
helper_release:
  StrCmp $HelperAttributesReady "1" 0 +2
  System::Call 'kernel32::DeleteProcThreadAttributeList(p $HelperAttributes)'
  System::Free $HelperAttributes
  System::Free $HelperHandleList
  System::Free $HelperCommandBuffer
  System::Free $HelperProcessInfo
  System::Free $HelperStartupInfo
  System::Free $HelperSecurity
  StrCmp $HelperInputHandle "-1" +2
  System::Call 'kernel32::CloseHandle(p $HelperInputHandle)'
  StrCmp $HelperOutputHandle "-1" +2
  System::Call 'kernel32::CloseHandle(p $HelperOutputHandle)'
  StrCmp $HelperOutput "" 0 helper_run_done
  Call ReadHelperOutput
helper_run_done:
  StrCpy $HelperProgressPath ""
FunctionEnd

Function ExtractPayload
  ; The helper and its candidate remain outside the old installation until it returns.
  StrCmp $PayloadReady "1" payload_done
  StrCpy $StageText "正在检查临时目录可用空间。"
  Call ShowOperationStage
  !insertmacro DiagnosticEvent "temporary_space" "started" "" "" "none"
  InitPluginsDir
  Push "${PAYLOAD_TEMPORARY_REQUIRED_BYTES}"
  Push "$PLUGINSDIR\"
  Call CheckDirectorySpace
  Pop $0
  StrCmpS $0 "ready" payload_space_ready
  !insertmacro DiagnosticEvent "temporary_space" "failed" "" "$0" "wrapper"
  StrCpy $ResultExit "2"
  StrCpy $ResultTitle "临时目录空间检查未通过"
  StrCpy $ResultDetailText "$0：无法确认临时目录可用空间足以组装并展开完整程序及 64 MiB 余量。"
  StrCpy $ResultText "未执行安装或更新。无法确认临时目录空间足够，请查看诊断详情。"
  DetailPrint "$ResultText"
  Return
payload_space_ready:
  !insertmacro DiagnosticEvent "temporary_space" "passed" "" "" "none"
!if ${PAYLOAD_CPU_DATA} == 1
  !insertmacro DiagnosticEvent "cpu_companion_presence" "started" "" "" "none"
  StrCpy $CpuDataArchive "$EXEPATH.cpu-data.zip"
  IfFileExists "$CpuDataArchive" cpu_data_present
  !insertmacro DiagnosticEvent "cpu_companion_presence" "failed" "" "installer.cpu_companion_missing" "wrapper"
  StrCpy $ResultTitle "CPU 伴随数据包缺失"
  StrCpy $ResultText "请将本安装器与同名 .exe.cpu-data.zip 保留在同一目录。未执行安装或更新。"
  Return
cpu_data_present:
  !insertmacro DiagnosticEvent "cpu_companion_presence" "passed" "" "" "none"
!endif
  !insertmacro DiagnosticEvent "payload_extract" "started" "" "" "none"
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  SetOutPath "$PLUGINSDIR"
  ClearErrors
  File /oname=yichen-updater.exe "${PAYLOAD_ROOT}\runtime\maintenance\yichen-updater.exe"
  File /oname=installer-program.json "${PAYLOAD_PROGRAM_DESCRIPTOR}"
  IfErrors payload_failed
  StrCpy $HelperExit "installer.program_archive_command_invalid"
  !insertmacro QuoteTransportPath $EXEDIR $R9 program_archive_failed
  StrCpy $HelperCommand '"$PLUGINSDIR\yichen-updater.exe" prepare-installer-program --staging-root "$PLUGINSDIR" --asset-root "$R9" --descriptor-sha256 "${PAYLOAD_PROGRAM_DESCRIPTOR_SHA256}"'
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 program_archive_failed
  !insertmacro DiagnosticEvent "program_prepare_helper" "started" "" "" "none"
  StrCpy $StageText "正在校验并展开同一发行的完整程序；尚未开始安装或更新。"
  Call ShowOperationStage
  StrCpy $HelperExecutable "$PLUGINSDIR\yichen-updater.exe"
  Call RunHelper
  StrCpy $HelperExecutable ""
  !insertmacro DiagnosticHelper "program_prepare_helper" "$HelperOutput"
  StrCmp $HelperExit "0" program_archive_ready
program_archive_failed:
  !insertmacro DiagnosticEvent "payload_extract" "failed" "$HelperExit" "installer.program_archive_not_admitted" "wrapper"
  StrCpy $ResultTitle "程序包校验未通过"
  StrCpy $ResultText "请将安装器与同一发行的完整 program.zip 或全部分卷放在同一目录。未执行安装或更新。"
  StrCpy $ResultDetailText $HelperOutput 640
  Return
program_archive_ready:
  !insertmacro DiagnosticEvent "payload_extract" "passed" "" "" "none"
!else
  SetOutPath "$PLUGINSDIR\payload"
  StrCpy $StageText "正在展开候选程序文件，完成后继续校验。"
  Call ShowOperationStage
  SetDetailsPrint none
  ClearErrors
!if ${PAYLOAD_CPU_DATA} == 1
  File /r /x "gpt-sovits-minimal" /x "sovits-native" "${PAYLOAD_ROOT}\*"
!else
  File /r "${PAYLOAD_ROOT}\*"
!endif
  IfErrors payload_failed
  !insertmacro DiagnosticEvent "payload_extract" "passed" "" "" "none"
  SetDetailsPrint lastused
  SetOutPath "$PLUGINSDIR"
!if ${PAYLOAD_CPU_DATA} == 1
  StrCpy $HelperExit "installer.cpu_data_command_invalid"
  StrCpy $CpuDataOutput ""
  !insertmacro QuoteTransportPath $CpuDataArchive $QuotedCpuDataArchive cpu_data_failed
  StrCpy $DependencyReportPath "$PLUGINSDIR\cpu-candidate-dependencies.txt"
  StrCpy $HelperCommand '"$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe" prepare-installer-cpu-data --candidate-root "$PLUGINSDIR\payload" --archive "$QuotedCpuDataArchive" --sha256 "${PAYLOAD_CPU_DATA_SHA256}" --length "${PAYLOAD_CPU_DATA_LENGTH}" --build-id "${PAYLOAD_BUILD_ID}" --installer-report "$DependencyReportPath"'
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 cpu_data_failed
  !insertmacro DiagnosticEvent "cpu_prepare_helper" "started" "" "" "none"
  StrCpy $StageText "正在校验并展开 CPU 数据包；尚未开始程序维护。"
  Call ShowOperationStage
  Call RunHelper
  StrCpy $CpuDataOutput $HelperOutput
  !insertmacro DiagnosticHelper "cpu_prepare_helper" "$CpuDataOutput"
  StrCmp $HelperExit "0" 0 cpu_data_failed
  !insertmacro DiagnosticEvent "cpu_candidate_report" "started" "" "" "none"
  Call PrintDependencyReport
  Pop $0
  StrCmpS $0 "ready" cpu_data_ready
  !insertmacro DiagnosticEvent "cpu_candidate_report" "failed" "$HelperExit" "installer.cpu_candidate_report_unreadable" "wrapper"
  StrCpy $ResultError "installer.cpu_candidate_report_unreadable"
cpu_data_failed:
  StrCmpS $HelperExit "installer.cpu_data_command_invalid" 0 cpu_data_failure_rendered
  !insertmacro DiagnosticEvent "cpu_prepare_command" "failed" "" "installer.cpu_data_command_invalid" "wrapper"
cpu_data_failure_rendered:
  StrCpy $ResultTitle "CPU 伴随数据包校验未通过"
  StrCpy $CpuDataOutput $CpuDataOutput 640
  StrCpy $ResultDetailText "$ResultError$\r$\nhelper_exit=$HelperExit$\r$\n$CpuDataOutput"
  StrCpy $ResultText "未执行安装或更新。请保留同一发布的安装器与伴随数据包，并查看诊断详情。"
  Return
cpu_data_ready:
  !insertmacro DiagnosticEvent "cpu_candidate_report" "passed" "$HelperExit" "" "none"
  DetailPrint "CPU 必需文件已按封存清单校验；不代表已推理、已选音色或已配置参考。内部本机使用裁定不等于公开再分发许可。"
!endif
!endif
  StrCpy $PayloadReady "1"
  DetailPrint "临时程序展开完成。"
  Return
payload_failed:
  !insertmacro DiagnosticEvent "payload_extract" "failed" "" "installer.payload_extract_failed" "wrapper"
  SetDetailsPrint lastused
  StrCpy $ResultTitle "临时程序解压失败"
  StrCpy $ResultText "尚未执行安装或更新；请保留错误记录。"
payload_done:
FunctionEnd

Function PreparePreview
  StrCmp $PreviewReady "1" preview_done
  StrCpy $UpdateConfirmed "0"
  StrCpy $R8 "临时程序展开失败。"
  ; This function is called only by the native InstFiles worker, never a page callback.
  Call ExtractPayload
  StrCmp $PayloadReady "1" preview_payload_ready
  StrCpy $ResultText "更新准备阶段已停止，原安装未进入更新。$\r$\n$ResultText"
  Return
preview_payload_ready:
  IntOp $PreviewNumber $PreviewNumber + 1
  StrCpy $PreviewUI "$PLUGINSDIR\preview-$PreviewNumber.ini"
  StrCpy $ResultUI "$PLUGINSDIR\result-$PreviewNumber.ini"
  System::Call 'kernel32::GetCurrentProcessId() i.r0'
  System::Call 'kernel32::GetTickCount() i.r1'
  StrCmp $ReceiptExplicit "1" +2
  StrCpy $ReceiptPath "$PLUGINSDIR\installer-preview-$0-$1-$PreviewNumber.json"
  StrCmp $ResultExplicit "1" +2
  StrCpy $ResultPath "$PLUGINSDIR\installer-result-$0-$1-$PreviewNumber.json"
  !insertmacro QuoteTransportPath $UpdateRoot $QuotedUpdateRoot preview_command_invalid
  !insertmacro QuoteTransportPath $ReceiptPath $QuotedReceiptPath preview_command_invalid
  !insertmacro QuoteTransportPath $ResultPath $QuotedResultPath preview_command_invalid
  StrCpy $HelperCommand '"$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe" installer-preview --installation-root "$QuotedUpdateRoot" --candidate-root "$PLUGINSDIR\payload" --receipt "$QuotedReceiptPath" --ui-output "$PreviewUI"'
  StrCmp $BackupRoot "" preview_backup_ready
  !insertmacro QuoteTransportPath $BackupRoot $QuotedBackupRoot preview_command_invalid
  StrCpy $HelperCommand '$HelperCommand --backup-root "$QuotedBackupRoot"'
preview_backup_ready:
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 preview_command_invalid
  !insertmacro DiagnosticEvent "update_preview_helper" "started" "" "" "none"
  StrCpy $StageText "正在只读检查已有安装与本次更新范围。"
  Call ShowOperationStage
  Call RunHelper
  StrCpy $R8 $HelperOutput
  !insertmacro DiagnosticHelper "update_preview_helper" "$R8"
  StrCmp $HelperExit "0" 0 preview_failed
  !insertmacro DiagnosticEvent "update_preview_projection" "started" "" "" "none"
  ReadINIStr $0 "$PreviewUI" "preview" "schema_version"
  StrCmpS $0 "1" 0 preview_invalid
  ReadINIStr $0 "$PreviewUI" "preview" "ready"
  StrCmpS $0 "true" 0 preview_invalid
  ReadINIStr $0 "$PreviewUI" "preview" "scope"
  StrCmpS $0 "whole_release_program_only" 0 preview_invalid
  ReadINIStr $PreviewRoot "$PreviewUI" "preview" "installation_root"
  ReadINIStr $PreviewBackup "$PreviewUI" "preview" "backup_root"
  ReadINIStr $PreviewBackupMode "$PreviewUI" "preview" "backup_mode"
  StrCmp $BackupRoot "" 0 preview_backup_valid
  StrCmpS $PreviewBackupMode "installation_temporary" 0 preview_invalid
preview_backup_valid:
  ReadINIStr $DataRoot "$PreviewUI" "preview" "data_root"
  ReadINIStr $PreviewLayout "$PreviewUI" "preview" "installation_layout"
  StrCmpS $PreviewLayout "managed_activation" preview_layout_valid
  StrCmpS $PreviewLayout "flat_default_data" 0 preview_invalid
preview_layout_valid:
  ReadINIStr $CurrentVersion "$PreviewUI" "preview" "current_version"
  ReadINIStr $CurrentBuild "$PreviewUI" "preview" "current_build_id"
  ReadINIStr $CandidateVersion "$PreviewUI" "preview" "candidate_version"
  ReadINIStr $CandidateBuild "$PreviewUI" "preview" "candidate_build_id"
  StrCmp $PreviewRoot "" preview_invalid
  StrCmp $PreviewBackup "" preview_invalid
  StrCmp $DataRoot "" preview_invalid
  StrCmp $CurrentVersion "" preview_invalid
  StrCmp $CandidateVersion "" preview_invalid
  Push $CurrentBuild
  Call IsDigest
  Pop $0
  StrCmpS $0 "true" 0 preview_invalid
  StrCmpS $CandidateBuild "${PAYLOAD_BUILD_ID}" 0 preview_invalid
  StrCpy $PreviewReady "1"
  !insertmacro DiagnosticEvent "update_preview_projection" "passed" "" "" "none"
  Return
preview_command_invalid:
  !insertmacro DiagnosticEvent "update_preview_command" "failed" "" "installer.preview_command_invalid" "wrapper"
  Goto preview_invalid_message
preview_invalid:
  !insertmacro DiagnosticEvent "update_preview_projection" "failed" "" "installer.preview_transport_or_projection_invalid" "wrapper"
preview_invalid_message:
  StrCpy $R8 "安装器预览回执缺失或协议不匹配；未进入更新。"
preview_failed:
  DetailPrint "更新预检未通过：$R8"
  StrCpy $ResultTitle "更新未执行"
  StrCpy $R8 $R8 640
  StrCpy $ResultDetailText $R8
  StrCpy $ResultText "更新范围预检未通过，原安装未进入更新。请核对所选目录并查看诊断详情。"
preview_done:
FunctionEnd

Function UpdateConfirmationPage
  StrCmp $InstallMode "update" +2
  Abort
  StrCmp $PreviewReady "1" +2
  Abort
  !insertmacro MUI_HEADER_TEXT "确认程序更新范围" "Data 与身份保持原位；提交后不提供任意降级。"
  nsDialogs::Create 1018
  Pop $Dialog
  StrCmp $Dialog "error" 0 +2
  Abort
  ; NSIS normally disables Back after an InstFiles page; preview did not mutate installation.
  GetDlgItem $0 $HWNDPARENT 3
  EnableWindow $0 1
  nsDialogs::CreateControl EDIT ${DEFAULT_STYLES}|${WS_VSCROLL}|${ES_MULTILINE}|${ES_READONLY}|${ES_AUTOVSCROLL} ${WS_EX_CLIENTEDGE} 0 0 100% 108u ""
  Pop $Summary
  SendMessage $Summary ${EM_SETLIMITTEXT} 16384 0
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:安装：$PreviewRoot$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:原 Data：$DataRoot$\r$\n"
  StrCmpS $PreviewLayout "flat_default_data" 0 managed_layout_summary
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:布局：首次接纳此安装的默认 Data；不搜索或替换其他外置 Data。$\r$\n"
  Goto layout_summary_done
managed_layout_summary:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:布局：原受管安装；Data 继续取自原激活记录。$\r$\n"
layout_summary_done:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:本次备份：$PreviewBackup$\r$\n"
  StrCmpS $PreviewBackupMode "installation_temporary" 0 backup_summary_done
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:临时备份自动生成；更新成功后自动清理。失败时按实际安全恢复结果报告。$\r$\n"
backup_summary_done:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:当前版本：$CurrentVersion$\r$\n当前 build：$CurrentBuild$\r$\n候选版本：$CandidateVersion$\r$\n候选 build：$CandidateBuild$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:范围：整包程序更新；备份完整当前 active 程序和全部原 Data。不迁移数据，不重建身份，不启动下载。$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:预览回执：$ReceiptPath$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:结果回执：$ResultPath"
  SendMessage $Summary ${EM_SETSEL} 0 0
  ${NSD_CreateCheckbox} 0 116u 100% 20u "确认以上安装、原 Data、候选及备份范围，并执行更新"
  Pop $ConfirmInput
  nsDialogs::Show
FunctionEnd

Function UpdateConfirmationPageLeave
  ${NSD_GetState} $ConfirmInput $0
  StrCmp $0 ${BST_CHECKED} confirmed
  MessageBox MB_OK|MB_ICONEXCLAMATION "尚未确认更新范围，未执行更新。" /SD IDOK
  Abort
confirmed:
  StrCpy $UpdateConfirmed "1"
FunctionEnd

Function GuardMaintenanceAbort
  StrCmp $MaintenanceRunning "1" maintenance_busy maintenance_idle
maintenance_busy:
  MessageBox MB_OK|MB_ICONEXCLAMATION "维护事务正在执行，不能中断。请等待正式结果，不要结束维护进程。" /SD IDOK
  Abort
maintenance_idle:
FunctionEnd

Function .onInstSuccess
  SetErrorLevel $ResultExit
FunctionEnd

Function .onInstFailed
  !insertmacro DiagnosticEvent "nsis_install" "failed" "" "installer.nsis_install_failed" "wrapper"
  Call CloseDiagnostic
FunctionEnd

Function .onGUIEnd
  Call CloseDiagnostic
  StrCmp $PathHintFont "" +2
  System::Call 'gdi32::DeleteObject(p $PathHintFont)'
FunctionEnd

Function ResultPage
  !insertmacro MUI_HEADER_TEXT "$ResultTitle" ""
  nsDialogs::Create 1018
  Pop $Dialog
  StrCmp $Dialog "error" 0 +2
  Abort
  ; A finished or failed transaction must not become executable again via Back.
  GetDlgItem $0 $HWNDPARENT 3
  EnableWindow $0 0
  GetDlgItem $0 $HWNDPARENT 1
  SendMessage $0 ${WM_SETTEXT} 0 "STR:完成"
  ${NSD_CreateLabel} 0 6u 100% 32u "$ResultText"
  Pop $0
  ${NSD_CreateButton} 0 43u 80u 18u "诊断详情"
  Pop $ResultDetailsButton
  ${NSD_OnClick} $ResultDetailsButton ToggleResultDetails
  nsDialogs::CreateControl EDIT ${DEFAULT_STYLES}|${WS_VSCROLL}|${ES_MULTILINE}|${ES_READONLY}|${ES_AUTOVSCROLL} ${WS_EX_CLIENTEDGE} 0 68u 100% 68u ""
  Pop $Summary
  SendMessage $Summary ${EM_SETLIMITTEXT} 16384 0
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:$ResultText$\r$\n退出码：$ResultExit$\r$\n"
  StrCmp $ResultDetailText "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:$ResultDetailText$\r$\n"
  StrCmp $InstallMode "update" 0 result_page_show
  StrCmp $ResultPhase "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:phase：$ResultPhase$\r$\n"
  StrCmp $ResultError "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:error_code：$ResultError$\r$\n"
  StrCmp $ResultSession "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:session：$ResultSession$\r$\n"
  StrCmp $ResultJournal "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:journal：$ResultJournal$\r$\n"
  StrCmp $ResultBackupCleanup "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:备份清理：$ResultBackupCleanup$\r$\n"
  StrCmp $ResultRecoveryStatus "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:恢复状态：$ResultRecoveryStatus$\r$\n"
  StrCmp $ResultRetainedPath "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:持久结果记录：$ResultRetainedPath$\r$\n"
  IfFileExists "$ResultPath" 0 +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:结果回执：$ResultPath$\r$\n"
  IfFileExists "$ReceiptPath" 0 +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:预览回执：$ReceiptPath$\r$\n"
  StrCmp $ResultActiveBuild "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:active build：$ResultActiveBuild"
result_page_show:
  SendMessage $Summary ${EM_SETSEL} 0 0
  ShowWindow $Summary 0
  StrCpy $ResultDetailsVisible "0"
  nsDialogs::Show
FunctionEnd

Function ToggleResultDetails
  Pop $0
  StrCmp $ResultDetailsVisible "1" result_details_hide
  StrCpy $ResultDetailsVisible "1"
  IfFileExists "$DependencyReportPath" 0 result_details_show
  StrCpy $DependencyReportSummary $Summary
  SendMessage $Summary ${EM_SETSEL} -1 -1
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:$\r$\n离线依赖检查：$\r$\n"
  Call PrintDependencyReport
  Pop $0
  StrCpy $DependencyReportSummary ""
  ; Do not duplicate the report when details are opened again.
  StrCpy $DependencyReportPath ""
result_details_show:
  SendMessage $Summary ${EM_SETSEL} 0 0
  ShowWindow $Summary 5
  ${NSD_SetText} $ResultDetailsButton "收起详情"
  Return
result_details_hide:
  ShowWindow $Summary 0
  StrCpy $ResultDetailsVisible "0"
  ${NSD_SetText} $ResultDetailsButton "诊断详情"
FunctionEnd

Section "安装或本机程序更新"
  ; File /r lives in a function, so NSIS does not infer this section's footprint.
  AddSize ${PAYLOAD_REQUIRED_KIB}
  ; Each InstFiles page starts this section once on NSIS's native worker thread.
  StrCmp $OperationStage "preview" prepare_update_preview
  StrCmp $OperationStarted "1" section_return
  StrCpy $OperationStarted "1"
  StrCpy $MaintenanceRunning "1"
  StrCmp $InstallMode "update" prepare_operation_payload
  !insertmacro DiagnosticEvent "fresh_target_probe" "started" "" "" "none"
  Push $INSTDIR
  Call ProbeFreshTargetExists
  Pop $0
  !insertmacro DiagnosticEvent "fresh_target_probe" "$0" "" "" "none"
  StrCmpS $0 "exists" 0 prepare_operation_payload
  StrCpy $ResultExit "2"
  StrCpy $ResultError "installer.target_exists"
  !insertmacro DiagnosticEvent "fresh_target_probe" "failed" "" "$ResultError" "wrapper"
  StrCpy $ResultTitle "目标已存在"
  StrCpy $ResultText "新安装不能覆盖已有目标。请选择尚不存在的目录，或使用更新现有安装；尚未解包或修改目标。"
  DetailPrint "新安装前置检查：installer.target_exists"
  Goto operation_done
prepare_operation_payload:
  Call ExtractPayload
  StrCmp $PayloadReady "1" 0 operation_done
  StrCmp $InstallMode "update" update_existing
  StrCpy $StageText "正在校验程序并安装到新目录；不会启动程序或创建身份。"
  Call ShowOperationStage
  !insertmacro QuoteTransportPath $INSTDIR $QuotedInstallDir fresh_transport_failed
  StrCpy $HelperCommand '"$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe" install-fresh --source-root "$PLUGINSDIR\payload" --target-root "$QuotedInstallDir"'
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 fresh_transport_failed
  !insertmacro DiagnosticEvent "fresh_install_helper" "started" "" "" "none"
  Call RunHelper
  StrCpy $FreshHelperOutput $HelperOutput
  !insertmacro DiagnosticHelper "fresh_install_helper" "$FreshHelperOutput"
  StrCmp $HelperExit "0" installed
  DetailPrint "$FreshHelperOutput"
  Call RenderFreshFailure
  Goto operation_done
fresh_transport_failed:
  !insertmacro DiagnosticEvent "maintenance_command" "failed" "" "installer.maintenance_command_invalid" "wrapper"
  StrCpy $ResultTitle "路径参数已拒绝"
  StrCpy $ResultText "路径含无效引用字符或超出安装器命令长度限制。尚未执行安装，请使用较短的明确路径。"
  Goto operation_done
installed:
  StrCpy $StageText "程序已安装，正在检查离线依赖；不会下载或安装任何内容。"
  Call ShowOperationStage
  StrCpy $DependencyReportPath "$PLUGINSDIR\dependency-report.txt"
  StrCpy $HelperCommand '"$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe" check-dependencies "$QuotedInstallDir" ${FRESH_DEPENDENCY_PROFILE} --installer-report "$DependencyReportPath"'
  Call IsBoundedCommand
  Pop $0
  StrCpy $HelperExit "installer.dependency_command_invalid"
  StrCmpS $0 "true" 0 dependency_report_failed
  !insertmacro DiagnosticEvent "fresh_dependency_helper" "started" "" "" "none"
  ; Dependency text is the explicit Unicode report, never stdout code-page guesses.
  Call RunHelper
  !insertmacro DiagnosticHelper "fresh_dependency_helper" ""
  !insertmacro DiagnosticEvent "fresh_dependency_report" "started" "" "" "none"
  Call PrintDependencyReport
  Pop $0
  StrCmpS $0 "ready" 0 dependency_report_failed
  !insertmacro DiagnosticEvent "fresh_dependency_report" "passed" "$HelperExit" "" "none"
  StrCmp $HelperExit "0" fresh_complete
  StrCpy $ResultExit "3"
  StrCpy $ResultTitle "安装成功，依赖尚未就绪"
  StrCpy $ResultText "程序已安装。请在诊断详情中查看缺失项与处理建议。"
  Goto operation_done
dependency_report_failed:
  StrCmpS $HelperExit "installer.dependency_command_invalid" 0 dependency_report_unreadable
  !insertmacro DiagnosticEvent "fresh_dependency_command" "failed" "" "installer.dependency_command_invalid" "wrapper"
  Goto dependency_report_failure_rendered
dependency_report_unreadable:
  !insertmacro DiagnosticEvent "fresh_dependency_report" "failed" "" "installer.dependency_report_unreadable" "wrapper"
dependency_report_failure_rendered:
  StrCpy $ResultExit "3"
  StrCpy $ResultTitle "安装成功，依赖检查未完成"
  StrCpy $ResultDetailText "installer.dependency_report_unreadable: helper_exit=$HelperExit"
  StrCpy $ResultText "程序已安装，但无法确认依赖是否就绪。请查看诊断详情，不要重复安装。"
  Goto operation_done
fresh_complete:
  StrCpy $ResultExit "0"
  StrCpy $ResultTitle "安装成功"
  StrCpy $ResultText "程序已安装，尚未启动。"
  Goto operation_done
update_existing:
  IfSilent 0 update_confirm_check
  Call PreparePreview
  StrCmp $SilentConfirmed "1" 0 operation_done
  StrCpy $UpdateConfirmed "1"
update_confirm_check:
  StrCmp $PreviewReady "1" 0 operation_done
  StrCmp $UpdateConfirmed "1" 0 operation_done
  StrCpy $HelperProgressPath "$PLUGINSDIR\update-progress-$PreviewNumber.ini"
  StrCpy $HelperCommand '"$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe" installer-update --installation-root "$QuotedUpdateRoot" --candidate-root "$PLUGINSDIR\payload" --receipt "$QuotedReceiptPath" --ui-output "$ResultUI" --result "$QuotedResultPath" --progress-output "$HelperProgressPath"'
  StrCmp $BackupRoot "" update_backup_ready
  StrCpy $HelperCommand '$HelperCommand --backup-root "$QuotedBackupRoot"'
update_backup_ready:
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 fresh_transport_failed
  StrCpy $StageText "正在执行受保护的程序更新；请等待正式维护结果。"
  Call ShowOperationStage
  DetailPrint "按已确认的范围检查冷停、完整备份与整包激活；不会结束未知任务。"
  !insertmacro DiagnosticEvent "update_helper" "started" "" "" "none"
  Call RunHelper
  !insertmacro DiagnosticHelper "update_helper" ""
  !insertmacro DiagnosticEvent "update_result_projection" "started" "" "" "none"
  StrCpy $ResultDetailText $HelperOutput
  Call ReadUpdateResult
  !insertmacro DiagnosticEvent "update_result_projection" "observed" "$HelperExit" "$ResultError" "helper"
  DetailPrint "更新 outcome=$ResultOutcome phase=$ResultPhase error_code=$ResultError session=$ResultSession"
  DetailPrint "journal=$ResultJournal result=$ResultPath"
operation_done:
  DetailPrint "$ResultTitle：$ResultText"
  Call FinishOperationProgress
  Call FinalizeDiagnostic
  SetErrorLevel $ResultExit
  Goto section_return
prepare_update_preview:
  Call PreparePreview
  StrCmp $PreviewReady "1" preview_prepared
  Call FinalizeDiagnostic
  Goto preview_preparation_finished
preview_prepared:
  StrCpy $ResultTitle "更新预检完成"
  StrCpy $ResultText "尚未更新所选安装。请继续核对实际范围并明确确认。"
preview_preparation_finished:
  DetailPrint "$ResultTitle：$ResultText"
  Call FinishOperationProgress
section_return:
SectionEnd
