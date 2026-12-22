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
!ifndef PAYLOAD_EXTERNAL_UPDATE_TEMPORARY_REQUIRED_BYTES
!define PAYLOAD_EXTERNAL_UPDATE_TEMPORARY_REQUIRED_BYTES ${PAYLOAD_TEMPORARY_REQUIRED_BYTES}
!endif
!ifndef PAYLOAD_EXTERNAL_UPDATE_TEMPORARY_REQUIRED_KIB
!define PAYLOAD_EXTERNAL_UPDATE_TEMPORARY_REQUIRED_KIB ${PAYLOAD_TEMPORARY_REQUIRED_KIB}
!endif
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  !if ${PAYLOAD_CPU_DATA} == 1
    !error "Whole-program and legacy CPU payloads cannot be combined."
  !endif
  !define FRESH_DEPENDENCY_PROFILE core_only
  !if ${PAYLOAD_FRESH_ONLY} == 0
    !define INSTALLER_PENDING_RECOVERY
  !endif
!else
  !define FRESH_DEPENDENCY_PROFILE cpu
!endif
!ifndef PAYLOAD_VERSION
!define PAYLOAD_VERSION "0.1.0"
!endif
!ifndef PAYLOAD_REQUIRES_WINDOWS_11
!define PAYLOAD_REQUIRES_WINDOWS_11 1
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
Var BoundUpdateRoot
Var BackupRoot
Var ReceiptPath
Var ResultPath
Var ReceiptExplicit
Var ResultExplicit
Var SilentConfirmed
Var UpdateConfirmed
Var ConfirmedP17WaiverDigest
Var PayloadReady
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
Var ArchiveBootstrapReady
Var QuotedArchiveAssetRoot
Var RepairRadio
!endif
!ifdef INSTALLER_PENDING_RECOVERY
Var RecoveryRadio
!endif
Var PreviewReady
Var PreviewAttempted
Var PreviewInputRoot
Var PreviewNumber
Var PreviewRoot
Var PreviewBackup
Var PreviewBackupFormat
Var PreviewBrowserDataDisposition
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
Var HelperProgressSequence
Var HelperLastPhaseText
Var HelperStartedTick
Var HelperElapsedSeconds
Var HelperLastElapsed
Var HelperPhaseText
Var OperationStartedTick
Var OverallEstimate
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
Var QuotedBoundUpdateRoot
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

!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
!macro AppendInstallerArchiveFlags
  StrCpy $HelperCommand '$HelperCommand --archive-staging-root "$PLUGINSDIR" --archive-asset-root "$QuotedArchiveAssetRoot" --archive-descriptor-sha256 "${PAYLOAD_PROGRAM_DESCRIPTOR_SHA256}"'
!macroend
!endif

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
!if ${PAYLOAD_REQUIRES_WINDOWS_11} != 0
!include "${__FILEDIR__}\windows-test-installer-platform.nsh"
!endif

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
!if ${PAYLOAD_REQUIRES_WINDOWS_11} != 0
  Call RequireWindows11X64
!endif
  StrCpy $InstallMode "fresh"
  StrCpy $BoundUpdateRoot ""
  StrCpy $PayloadReady "0"
  StrCpy $PreviewReady "0"
  StrCpy $PreviewAttempted "0"
  StrCpy $PreviewNumber "0"
  StrCpy $MaintenanceRunning "0"
  StrCpy $OperationStage "execute"
  StrCpy $OperationStarted "0"
  StrCpy $SilentConfirmed "0"
  Call ClearUpdateApproval
  StrCpy $ReceiptExplicit "0"
  StrCpy $ResultExplicit "0"
  StrCpy $ResultExit "2"
  StrCpy $ResultTitle "尚未执行"
  StrCpy $ResultText "没有执行安装、更新或修复。"
  ${GetParameters} $R0
  Call ReadDiagnosticOption
  Call OpenDiagnostic
  !insertmacro DiagnosticEvent "options" "started" "" "" "none"
  ; Do not let a presumed recovery switch fall through to fresh or update.
  ClearErrors
  ${GetOptions} $R0 "/RECOVER" $R1
  IfErrors +2
  Goto invalid_options
  ClearErrors
  ${GetOptions} $R0 "/CONFIRMRECOVER" $R1
  IfErrors +2
  Goto invalid_options
  ClearErrors
  ${GetOptions} $R0 "/UPDATE" $R1
  IfErrors no_update_option
  ; Older Setup versions reject the nonempty /UPDATE suffix. This
  ; interactive-only restriction never supplies update or retention consent.
  StrCmpS $R1 "BOUND" 0 standard_update_option
  IfSilent invalid_options
  StrCpy $BoundUpdateRoot "required"
  Goto select_update_option
standard_update_option:
  StrCmp $R1 "" 0 invalid_options
select_update_option:
  StrCpy $InstallMode "update"
no_update_option:
  ClearErrors
  ${GetOptions} $R0 "/REPAIR" $R1
  IfErrors no_repair_option
  StrCmp $R1 "" 0 invalid_options
  StrCmpS $InstallMode "fresh" 0 invalid_options
  StrCpy $InstallMode "repair"
no_repair_option:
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
  StrCmpS $InstallMode "repair" repair_options
  StrCmp "$UpdateRoot$BackupRoot$ReceiptPath$ResultPath$SilentConfirmed" "0" options_ready invalid_options
repair_options:
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  IfSilent invalid_options
  StrCmp "$BackupRoot$ReceiptPath$ResultPath$SilentConfirmed" "0" options_ready invalid_options
!else
  Goto invalid_options
!endif
update_options:
  StrCmp $BoundUpdateRoot "" normal_update_options
  StrCmp $UpdateRoot "" invalid_options
  StrCmp $ReceiptPath "" invalid_options
  StrCmp $ResultPath "" invalid_options
  StrCmpS $SilentConfirmed "0" 0 invalid_options
  StrCpy $BoundUpdateRoot $UpdateRoot
normal_update_options:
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
  StrCmp $BoundUpdateRoot "" options_done
  !insertmacro DiagnosticEvent "update_scope_bound" "passed" "" "" "none"
options_done:
  Return
invalid_options:
  !insertmacro DiagnosticEvent "options" "failed" "" "installer.invalid_options" "wrapper"
  Call FinalizeDiagnostic
  SetErrorLevel 2
  MessageBox MB_OK|MB_ICONSTOP "安装器参数不完整或相互冲突。静默更新须指定 /UPDATE /TARGET= /RECEIPT= /RESULT= /CONFIRMUPDATE，且不能替换旧备份。交互更新不能指定 /BACKUP=。/REPAIR 仅用于支持修复的整包，不能与 /S 或 /UPDATE 同用。中断恢复请从 Setup 页面选择，不接受命令行授权。$\r$\nInvalid options. Setup recovery can only be chosen interactively." /SD IDOK
  Quit
FunctionEnd

Function ModePage
  StrCmp $BoundUpdateRoot "" +2
  Abort
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 0
!if ${PAYLOAD_FRESH_ONLY} == 1
  StrCpy $InstallMode "fresh"
  Abort
!endif
!endif
  !insertmacro MUI_HEADER_TEXT "选择操作" "新安装、更新、修复和中断恢复互不混用。"
  nsDialogs::Create 1018
  Pop $Dialog
  StrCmp $Dialog "error" 0 +2
  Abort
  ${NSD_CreateRadioButton} 0 3u 100% 15u "新安装"
  Pop $FreshRadio
  ${NSD_CreateLabel} 12u 18u 94% 13u "只安装到不存在的新目录。"
  Pop $0
!if ${PAYLOAD_FRESH_ONLY} == 0
  ${NSD_CreateRadioButton} 0 35u 100% 15u "更新已有安装"
  Pop $UpdateRadio
  ${NSD_CreateLabel} 12u 50u 94% 13u "先预览整包更新和备份范围，再确认。"
  Pop $0
!endif
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  ${NSD_CreateRadioButton} 0 67u 100% 15u "修复此版本 / Repair this version"
  Pop $RepairRadio
  ${NSD_CreateLabel} 12u 82u 94% 13u "同构建框架修复，不升级。"
  Pop $0
!ifdef INSTALLER_PENDING_RECOVERY
  ${NSD_CreateRadioButton} 0 99u 100% 15u "恢复中断更新"
  Pop $RecoveryRadio
  ${NSD_CreateLabel} 12u 114u 94% 13u "只处理本套 Setup 未完成的一次切换。"
  Pop $0
  StrCmpS $InstallMode "recover" mode_recover
!endif
  StrCmpS $InstallMode "repair" mode_repair
!endif
!if ${PAYLOAD_FRESH_ONLY} == 0
  StrCmp $InstallMode "update" mode_update
!endif
  ${NSD_Check} $FreshRadio
  Goto mode_show
!if ${PAYLOAD_FRESH_ONLY} == 0
mode_update:
  ${NSD_Check} $UpdateRadio
  Goto mode_show
!endif
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
mode_repair:
  ${NSD_Check} $RepairRadio
  Goto mode_show
!ifdef INSTALLER_PENDING_RECOVERY
mode_recover:
  ${NSD_Check} $RecoveryRadio
!endif
!endif
mode_show:
  nsDialogs::Show
FunctionEnd

Function ModePageLeave
  StrCmp $BoundUpdateRoot "" +2
  Return
  StrCpy $1 "fresh"
!ifdef INSTALLER_PENDING_RECOVERY
  ${NSD_GetState} $RecoveryRadio $0
  StrCmp $0 ${BST_CHECKED} 0 +3
  StrCpy $1 "recover"
  Goto selected_mode
!endif
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  ${NSD_GetState} $RepairRadio $0
  StrCmp $0 ${BST_CHECKED} 0 +3
  StrCpy $1 "repair"
  Goto selected_mode
!endif
!if ${PAYLOAD_FRESH_ONLY} == 0
  ${NSD_GetState} $UpdateRadio $0
  StrCmp $0 ${BST_CHECKED} 0 +2
  StrCpy $1 "update"
!endif
selected_mode:
  StrCmpS $InstallMode $1 mode_same
  ; A target picked for another operation is not consent to reuse it here.
  StrCpy $UpdateRoot ""
  StrCpy $PreviewReady "0"
  StrCpy $PreviewAttempted "0"
  StrCpy $InstallMode $1
mode_same:
  Call ClearUpdateApproval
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
!ifdef INSTALLER_PENDING_RECOVERY
  StrCmpS $InstallMode "recover" recovery_target_header
!endif
  StrCmpS $InstallMode "repair" repair_target_header
  StrCmp $InstallMode "update" +2
  Abort
  !insertmacro MUI_HEADER_TEXT "选择已有安装" "原 Data 由安装描述自动推导，不能另选或替换。"
  Goto target_header_ready
repair_target_header:
  !insertmacro MUI_HEADER_TEXT "选择要修复的安装" "仅修复与此安装包完全相同的构建。"
  Goto target_header_ready
!ifdef INSTALLER_PENDING_RECOVERY
recovery_target_header:
  !insertmacro MUI_HEADER_TEXT "选择中断更新的原安装" "请使用启动该次更新的同一套 Setup 和全部分卷。"
!endif
target_header_ready:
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
  StrCmp $BoundUpdateRoot "" target_inputs_ready
  EnableWindow $TargetInput 0
  EnableWindow $0 0
target_inputs_ready:
  StrCmp $PathHintFont "" 0 +2
  CreateFont $PathHintFont "SimSun" 8
  ${NSD_CreateLabel} 0 36u 100% 8u "建议安装路径越短越好，避免路径过长导致部分依赖或组件异常。"
  Pop $PathHint
  SendMessage $PathHint ${WM_SETFONT} $PathHintFont 1
  SetCtlColors $PathHint "C00000" transparent
!ifdef INSTALLER_PENDING_RECOVERY
  StrCmpS $InstallMode "recover" recovery_target_hint
!endif
  StrCmpS $InstallMode "repair" repair_target_hint
  ${NSD_CreateLabel} 0 54u 100% 34u "本次恢复点将保留。处理旧备份或转存旧程序前须另行确认。$\r$\nSetup keeps the new recovery point. Moving old files or replacing a backup requires separate approval."
  Pop $0
  Goto target_cold_hint
repair_target_hint:
  ${NSD_CreateLabel} 0 54u 100% 34u "下一步在维护控制台检查同一构建，确认前不修复。$\r$\nThe repair console checks the exact build and asks for confirmation before repair."
  Pop $0
  Goto target_cold_hint
!ifdef INSTALLER_PENDING_RECOVERY
recovery_target_hint:
  ${NSD_CreateLabel} 0 54u 100% 34u "维护控制台将核对原 Data、切换记录和当前版本，并要求确认。不会重新执行更新或任意降级。"
  Pop $0
!endif
target_cold_hint:
  ${NSD_CreateLabel} 0 98u 100% 34u "请先自行关闭易辰及相关运行任务；安装器不会强杀进程、取消任务、提权或要求易辰密码。"
  Pop $0
  nsDialogs::Show
FunctionEnd

Function BrowseUpdateRoot
  Pop $0
  StrCmp $BoundUpdateRoot "" +2
  Return
  nsDialogs::SelectFolderDialog "选择已有易辰安装目录" "$UpdateRoot"
  Pop $0
  StrCmp $0 "error" +2
  ${NSD_SetText} $TargetInput $0
FunctionEnd

Function UpdateTargetsPageLeave
  ${NSD_GetText} $TargetInput $UpdateRoot
  StrCmp $BoundUpdateRoot "" target_scope_checked
  StrCmpS $UpdateRoot $BoundUpdateRoot target_scope_checked
  StrCpy $UpdateRoot $BoundUpdateRoot
  Call ClearUpdateApproval
  Abort
target_scope_checked:
  StrCmp $UpdateRoot "" missing_target
  StrCmpS $UpdateRoot $PreviewInputRoot 0 changed_target
  Return
changed_target:
  StrCpy $PreviewReady "0"
  StrCpy $PreviewAttempted "0"
  Call ClearUpdateApproval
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
  StrCpy $ResultText "仅准备候选并检查更新范围，尚未更新所选安装。"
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
  System::Call 'kernel32::GetTickCount() i.s'
  Pop $OperationStartedTick
  StrCpy $OverallEstimate "0"
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 0
  StrCmp $InstallMode "update" 0 +3
  StrCmp $PayloadReady "1" 0 +2
  StrCpy $OverallEstimate "49"
!endif
  System::Call 'user32::GetWindowLongW(p $mui.InstFilesPage.ProgressBar, i -16) i.r0'
  IntOp $0 $0 | 0x8
  System::Call 'user32::SetWindowLongW(p $mui.InstFilesPage.ProgressBar, i -16, i r0) i'
  ; Native NSIS instruction counts do not measure helper work. The text below
  ; shows the explicit estimated percentage; the bar is activity only.
  SendMessage $mui.InstFilesPage.ProgressBar 0x40A 1 40
FunctionEnd

Function PreviewProgressPageShow
  !insertmacro MUI_HEADER_TEXT "正在准备更新" "准备候选并校验更新范围；此阶段不修改原安装。"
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
  StrCmp $OperationStage "preview" operation_progress_finished
  StrCmpS $ResultExit "0" 0 operation_progress_finished
  SendMessage $mui.InstFilesPage.Text ${WM_SETTEXT} 0 "STR:100% · $ResultTitle"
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
  StrCpy $HelperProgressStage ""
  StrCpy $HelperProgressSequence ""
  StrCmp $HelperProgressPath "" helper_progress_render
  ; This optional projection is observation only. A partial read keeps the last stage.
  ReadINIStr $0 "$HelperProgressPath" "progress" "schema_version"
  StrCmpS $0 "1" 0 helper_progress_render
  ReadINIStr $HelperProgressSequence "$HelperProgressPath" "progress" "sequence"
  ReadINIStr $HelperProgressStage "$HelperProgressPath" "progress" "stage"
  StrCmp $HelperProgressStage "" helper_progress_incomplete
  StrCmpS $HelperProgressStage "preparing" progress_preparing
  StrCmpS $HelperProgressStage "prepared" progress_preparing
  StrCmpS $HelperProgressStage "checking" progress_checking
  StrCmpS $HelperProgressStage "verifying_volumes" progress_volumes
  StrCmpS $HelperProgressStage "assembling_volumes" progress_assembling
  StrCmpS $HelperProgressStage "verifying_assembly" progress_archive
  StrCmpS $HelperProgressStage "verifying_archive" progress_archive
  StrCmpS $HelperProgressStage "extracting_archive" progress_extract
  StrCmpS $HelperProgressStage "verifying_program" progress_program
  StrCmpS $HelperProgressStage "copying_program" progress_copy
  StrCmpS $HelperProgressStage "verifying_copy" progress_verify_copy
  StrCmpS $HelperProgressStage "verifying_installation" progress_verify_copy
  StrCmpS $HelperProgressStage "checking_shutdown_state" progress_shutdown_check
  StrCmpS $HelperProgressStage "scanning_program_release" progress_scan_program
  StrCmpS $HelperProgressStage "scanning_data_release" progress_scan_data
  StrCmpS $HelperProgressStage "waiting_for_cold_stop" progress_waiting
  StrCmpS $HelperProgressStage "staging" progress_staging
  StrCmpS $HelperProgressStage "data_inspected" progress_inspected
  StrCmpS $HelperProgressStage "backing_up" progress_backup
  StrCmpS $HelperProgressStage "backing_up_program" progress_backup_program
  StrCmpS $HelperProgressStage "backing_up_data" progress_backup_data
  StrCmpS $HelperProgressStage "verifying_backup" progress_verify_backup
  StrCmpS $HelperProgressStage "backup_complete" progress_backup_complete
  StrCmpS $HelperProgressStage "replacing_program" progress_replacing
  StrCmpS $HelperProgressStage "activated_without_data_migration" progress_activated
  StrCmpS $HelperProgressStage "preserving_failed_state" progress_preserving
  StrCmpS $HelperProgressStage "restoring" progress_restoring
  StrCmpS $HelperProgressStage "rolled_back" progress_restored
  StrCmpS $HelperProgressStage "blocked" progress_blocked
  StrCmpS $HelperProgressStage "launching" progress_launching
  StrCmpS $HelperProgressStage "retiring_prior_backup" progress_retiring_prior
  StrCmpS $HelperProgressStage "preserving_prior_backup" progress_preserving_prior
  StrCmpS $HelperProgressStage "completed" progress_completed helper_progress_render
progress_preparing:
  StrCpy $HelperPhaseText "正在准备维护事务。"
  Goto helper_progress_render
progress_checking:
  StrCpy $HelperPhaseText "正在检查程序、数据与维护条件。"
  Goto helper_progress_render
progress_volumes:
  StrCpy $HelperPhaseText "校验程序分卷"
  Goto helper_progress_render
progress_assembling:
  StrCpy $HelperPhaseText "合并程序分卷"
  Goto helper_progress_render
progress_archive:
  StrCpy $HelperPhaseText "校验完整程序压缩包"
  Goto helper_progress_render
progress_extract:
  StrCpy $HelperPhaseText "展开程序文件"
  Goto helper_progress_render
progress_program:
  StrCpy $HelperPhaseText "校验程序文件"
  Goto helper_progress_render
progress_copy:
  StrCpy $HelperPhaseText "复制程序文件"
  Goto helper_progress_render
progress_verify_copy:
  StrCpy $HelperPhaseText "校验已复制的程序"
  Goto helper_progress_render
progress_shutdown_check:
  StrCpy $HelperPhaseText "正在检查应用和数据库的停止状态。"
  Goto helper_progress_render
progress_scan_program:
  StrCpy $HelperPhaseText "正在检查旧程序文件是否已释放。"
  Goto helper_progress_render
progress_scan_data:
  StrCpy $HelperPhaseText "正在检查现有数据文件是否已释放。"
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
  StrCpy $HelperPhaseText "正在建立恢复点。"
  Goto helper_progress_render
progress_backup_program:
  StrCpy $HelperPhaseText "备份原程序"
  Goto helper_progress_render
progress_backup_data:
  StrCpy $HelperPhaseText "备份原 Data"
  Goto helper_progress_render
progress_verify_backup:
  StrCpy $HelperPhaseText "校验恢复点"
  Goto helper_progress_render
progress_backup_complete:
  StrCpy $HelperPhaseText "恢复点已建立并校验，正在继续维护。"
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
progress_preserving_prior:
  StrCpy $HelperPhaseText "正在核对要保留的旧备份和恢复记录。"
  Goto helper_progress_render
progress_retiring_prior:
  StrCpy $HelperPhaseText "正在替换已确认的旧备份；本次恢复点已保留。"
  Goto helper_progress_render
progress_completed:
  StrCpy $HelperPhaseText "维护器已结束处理，正在核对正式结果。"
helper_progress_render:
  ; A stage-only v1 snapshot has no sequence or metrics.
  StrCmp $HelperProgressSequence "" helper_progress_accept
  ReadINIStr $0 "$HelperProgressPath" "progress" "sequence"
  StrCmp $0 $HelperProgressSequence helper_progress_accept
helper_progress_incomplete:
  StrCpy $HelperPhaseText $HelperLastPhaseText
  StrCpy $HelperProgressStage ""
  StrCpy $HelperProgressSequence ""
helper_progress_accept:
  StrCpy $HelperLastPhaseText $HelperPhaseText
  IfSilent helper_progress_done
  Call RenderHelperMetrics
helper_progress_done:
FunctionEnd

Function RenderHelperMetrics
  Push $1
  Push $2
  Push $3
  Push $4
  Push $5
  Push $6
  System::Call 'kernel32::GetTickCount() i.r0'
  IntOp $0 $0 - $OperationStartedTick
  IntOp $0 $0 / 1000
  StrCpy $5 "预估 $OverallEstimate% · 已用 $0 秒"
  StrCpy $4 "预计本阶段剩余：估算中"
  StrCmpS $HelperProgressStage "checking_shutdown_state" metrics_unmeasured
  StrCmpS $HelperProgressStage "waiting_for_cold_stop" metrics_unmeasured
  StrCmp $HelperProgressPath "" metrics_render
  StrCpy $1 $HelperProgressSequence
  StrCmp $1 "" metrics_render
  ReadINIStr $6 "$HelperProgressPath" "progress" "estimate"
  StrCmp $6 "" metrics_render
  IntCmp $6 99 0 0 metrics_render
  StrCmpS $HelperProgressStage "scanning_program_release" metrics_scan
  StrCmpS $HelperProgressStage "scanning_data_release" metrics_scan
  ReadINIStr $2 "$HelperProgressPath" "progress" "activity"
  StrCmpS $2 "counting" metrics_counting
  StrCmpS $2 "system_copy" metrics_system_copy
  StrCmpS $2 "checking_copy" metrics_checking_copy
  ReadINIStr $3 "$HelperProgressPath" "progress" "files_done"
  StrCmp $3 "" metrics_consistent
  ReadINIStr $2 "$HelperProgressPath" "progress" "elapsed_ms"
  StrCmp $2 "" metrics_consistent
  IntOp $2 $2 / 1000
  IntOp $2 $HelperElapsedSeconds - $2
  IntCmp $2 4 metrics_stale 0 metrics_stale
  ReadINIStr $2 "$HelperProgressPath" "progress" "files_total"
  StrCmp $2 "" metrics_consistent
  StrCpy $4 "文件 $3/$2"
  ReadINIStr $2 "$HelperProgressPath" "progress" "files_left"
  StrCmp $2 "" metrics_consistent
  StrCpy $4 "$4 · 剩 $2"
  ReadINIStr $2 "$HelperProgressPath" "progress" "mib_done"
  ReadINIStr $3 "$HelperProgressPath" "progress" "mib_total"
  StrCmp $3 "" +2
  StrCpy $4 "$4 · $2/$3 MiB"
  ReadINIStr $2 "$HelperProgressPath" "progress" "eta_seconds"
  StrCmp $2 "" 0 +3
  StrCpy $4 "$4 · ETA 估算中"
  Goto metrics_consistent
  StrCpy $4 "$4 · ETA $2 秒"
  Goto metrics_consistent
metrics_stale:
  StrCpy $4 "读数暂未变化 · 预计本阶段剩余：估算中"
  Goto metrics_consistent
metrics_counting:
  StrCpy $4 "正在统计 · 预计本阶段剩余：估算中"
  Goto metrics_consistent
metrics_system_copy:
  StrCpy $4 "系统复制中 · 预计本阶段剩余：估算中"
  Goto metrics_consistent
metrics_checking_copy:
  StrCpy $4 "正在检查复制结果 · 预计本阶段剩余：估算中"
  Goto metrics_consistent
metrics_scan:
  StrCpy $4 "本阶段耗时无法预估"
  ReadINIStr $2 "$HelperProgressPath" "progress" "files_checked"
  StrCmp $2 "" metrics_consistent
  ReadINIStr $3 "$HelperProgressPath" "progress" "directories_checked"
  StrCmp $3 "" metrics_consistent
  StrCpy $4 "已检查 $2 个文件、$3 个目录"
  Goto metrics_consistent
metrics_unmeasured:
  StrCpy $4 "本阶段耗时无法预估"
  Goto metrics_render
metrics_consistent:
  ; Incomplete reads during a stage change must not combine counters.
  ReadINIStr $2 "$HelperProgressPath" "progress" "sequence"
  StrCmp $2 $1 metrics_commit
  StrCpy $4 "预计本阶段剩余：估算中"
  Goto metrics_render
metrics_commit:
  IntCmp $6 $OverallEstimate 0 +2 0
  StrCpy $OverallEstimate $6
  StrCpy $5 "预估 $OverallEstimate% · 已用 $0 秒"
metrics_render:
  SendMessage $mui.InstFilesPage.Text ${WM_SETTEXT} 0 "STR:$HelperPhaseText"
  !insertmacro MUI_HEADER_TEXT "$5" "$4"
  Pop $6
  Pop $5
  Pop $4
  Pop $3
  Pop $2
  Pop $1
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

Function CheckTemporaryPayloadSpace
  StrCpy $StageText "正在检查临时目录可用空间。"
  Call ShowOperationStage
  !insertmacro DiagnosticEvent "temporary_space" "started" "" "" "none"
  InitPluginsDir
  StrCpy $5 "${PAYLOAD_TEMPORARY_REQUIRED_BYTES}"
  StrCpy $6 "${PAYLOAD_TEMPORARY_REQUIRED_KIB}"
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  StrCmp $InstallMode "update" 0 payload_space_budget_ready
  StrCmp $BackupRoot "" payload_space_budget_ready
  StrCpy $5 "${PAYLOAD_EXTERNAL_UPDATE_TEMPORARY_REQUIRED_BYTES}"
  StrCpy $6 "${PAYLOAD_EXTERNAL_UPDATE_TEMPORARY_REQUIRED_KIB}"
payload_space_budget_ready:
!endif
  Push $5
  Push "$PLUGINSDIR\"
  Call CheckDirectorySpace
  Pop $0
  StrCmpS $0 "ready" payload_space_ready
  !insertmacro DiagnosticEvent "temporary_space" "failed" "" "$0" "wrapper"
  StrCpy $ResultExit "2"
  StrCpy $ResultTitle "临时目录空间检查未通过"
  StrCpy $ResultDetailText "$0：临时目录需要至少 $6 KiB，包括安全余量。"
  StrCpy $ResultText "尚未安装、更新或修复。无法确认临时目录空间足够，请查看诊断详情。"
  DetailPrint "$ResultText"
  Push "false"
  Return
payload_space_ready:
  !insertmacro DiagnosticEvent "temporary_space" "passed" "" "" "none"
  Push "true"
FunctionEnd

!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
Function PrepareArchiveBootstrap
  StrCmp $ArchiveBootstrapReady "1" archive_bootstrap_done
  Call CheckTemporaryPayloadSpace
  Pop $0
  StrCmpS $0 "true" 0 archive_bootstrap_done
  !insertmacro DiagnosticEvent "program_bootstrap" "started" "" "" "none"
  SetOutPath "$PLUGINSDIR"
  ClearErrors
  File /oname=yichen-updater.exe "${PAYLOAD_ROOT}\runtime\maintenance\yichen-updater.exe"
  File /oname=installer-program.json "${PAYLOAD_PROGRAM_DESCRIPTOR}"
  IfErrors archive_bootstrap_failed
  !insertmacro QuoteTransportPath $EXEDIR $QuotedArchiveAssetRoot archive_bootstrap_failed
  StrCpy $ArchiveBootstrapReady "1"
  !insertmacro DiagnosticEvent "program_bootstrap" "passed" "" "" "none"
  Return
archive_bootstrap_failed:
  !insertmacro DiagnosticEvent "program_bootstrap" "failed" "" "installer.program_bootstrap_failed" "wrapper"
  StrCpy $ResultTitle "程序包准备未通过"
  StrCpy $ResultText "未能准备安装包维护文件，未执行安装、更新或修复。请重新从同一发行完整解压，或使用更短的路径。"
archive_bootstrap_done:
FunctionEnd
!endif

Function ExtractPayload
  ; Normal archive updates preview metadata. An explicitly selected external backup keeps the legacy full-tree route.
  StrCmp $PayloadReady "1" payload_done
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  Call PrepareArchiveBootstrap
  StrCmp $ArchiveBootstrapReady "1" 0 payload_done
!else
  Call CheckTemporaryPayloadSpace
  Pop $0
  StrCmpS $0 "true" 0 payload_done
!endif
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
  StrCpy $HelperExit "installer.program_archive_command_invalid"
  StrCpy $HelperProgressPath "$PLUGINSDIR\program-progress.ini"
  StrCpy $HelperCommand '"$PLUGINSDIR\yichen-updater.exe" prepare-installer-program --staging-root "$PLUGINSDIR" --asset-root "$QuotedArchiveAssetRoot" --descriptor-sha256 "${PAYLOAD_PROGRAM_DESCRIPTOR_SHA256}" --installer-progress'
  StrCpy $StageText "正在校验并展开外置备份更新所需程序；尚未更新原安装。"
  StrCmp $BackupRoot "" 0 program_prepare_command_ready
  StrCpy $HelperCommand '$HelperCommand --preview-metadata-only'
  StrCpy $StageText "正在校验程序包并读取更新清单；尚未更新原安装。"
program_prepare_command_ready:
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 program_archive_failed
  !insertmacro DiagnosticEvent "program_prepare_helper" "started" "" "" "none"
  Call ShowOperationStage
  StrCpy $HelperExecutable "$PLUGINSDIR\yichen-updater.exe"
  Call RunHelper
  StrCpy $HelperExecutable ""
  !insertmacro DiagnosticHelper "program_prepare_helper" "$HelperOutput"
  StrCmp $HelperExit "0" program_archive_ready
program_archive_failed:
  !insertmacro DiagnosticEvent "payload_extract" "failed" "$HelperExit" "installer.program_archive_not_admitted" "wrapper"
  StrCpy $ResultTitle "程序包校验未通过"
  StrCpy $ResultText "请重新从同一发行的全部下载卷解压，保留安装器旁的 payload 目录。未执行安装或更新。"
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
  DetailPrint "更新候选已准备。"
  Return
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 0
payload_failed:
  !insertmacro DiagnosticEvent "payload_extract" "failed" "" "installer.payload_extract_failed" "wrapper"
  SetDetailsPrint lastused
  StrCpy $ResultTitle "临时程序解压失败"
  StrCpy $ResultText "尚未执行安装或更新；请保留错误记录。"
!endif
payload_done:
FunctionEnd

Function BuildUpdateCommand
  StrCpy $HelperProgressPath "$PLUGINSDIR\update-progress-$PreviewNumber.ini"
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  StrCmp $BackupRoot "" 0 update_full_tree_source
  StrCpy $HelperExecutable "$PLUGINSDIR\yichen-updater.exe"
  StrCpy $HelperCommand '"$PLUGINSDIR\yichen-updater.exe" installer-update --installation-root "$QuotedUpdateRoot" --candidate-root "$PLUGINSDIR\payload" --receipt "$QuotedReceiptPath" --ui-output "$ResultUI" --result "$QuotedResultPath" --progress-output "$HelperProgressPath"'
  !insertmacro AppendInstallerArchiveFlags
  Goto update_source_ready
update_full_tree_source:
!endif
  StrCpy $HelperExecutable ""
  StrCpy $HelperCommand '"$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe" installer-update --installation-root "$QuotedUpdateRoot" --candidate-root "$PLUGINSDIR\payload" --receipt "$QuotedReceiptPath" --ui-output "$ResultUI" --result "$QuotedResultPath" --progress-output "$HelperProgressPath"'
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
update_source_ready:
!endif
  StrCmp $BackupRoot "" update_backup_ready
  StrCpy $HelperCommand '$HelperCommand --backup-root "$QuotedBackupRoot"'
update_backup_ready:
  StrCmp $BoundUpdateRoot "" +2
  StrCpy $HelperCommand '$HelperCommand --bound-installation "$QuotedBoundUpdateRoot"'
FunctionEnd

Function IsPreviewedUpdateCommandBounded
  Push $HelperCommand
  Push $HelperExecutable
  Push $HelperProgressPath
  Call BuildUpdateCommand
  ; Reserve the validated digest width without constructing any consent arguments.
  StrCpy $0 "0"
  StrCmpS $PreviewRetentionRequired "1" 0 preview_suffix_ready
  StrLen $0 "${INSTALLER_REPLACE_RETAINED_BACKUP_ARG}"
  StrLen $1 $PreviewRetentionDigest
  IntOp $0 $0 + $1
  StrCmpS $PreviewP17RecoveryRisk "1" 0 preview_suffix_ready
  StrLen $2 "${INSTALLER_WAIVE_P17_RECOVERY_ARG}"
  IntOp $0 $0 + $2
  IntOp $0 $0 + $1
preview_suffix_ready:
  Push $0
  Call IsBoundedCommandWithSuffix
  Pop $0
  Pop $HelperProgressPath
  Pop $HelperExecutable
  Pop $HelperCommand
  Push $0
FunctionEnd

Function SetUpdateTransportFailure
  StrCpy $ResultExit "2"
  StrCpy $ResultError "installer.maintenance_command_invalid"
  !insertmacro DiagnosticEvent "maintenance_command" "failed" "" "$ResultError" "wrapper"
  StrCpy $ResultTitle "更新未执行 / Update not run"
  StrCpy $ResultText "更新命令路径过长，未更新或替换旧备份。$\r$\n请把完整安装介质放到较短的本机目录，不要移动原安装。"
  StrCpy $ResultDetailText "请使用同一发行的安装器及所有分卷；必要时选用更短且可写的临时目录。$\r$\nUpdate paths are too long. No update or backup replacement. Put Setup and all volumes from the same release in a shorter local folder. Use a shorter writable temporary folder if needed. Leave the existing installation in place."
FunctionEnd

Function PreparePreview
  StrCmp $PreviewReady "1" preview_done
  Call ClearUpdateApproval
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
  StrCmp $BoundUpdateRoot "" preview_scope_ready
  StrCmpS $BoundUpdateRoot $UpdateRoot 0 preview_command_invalid
  !insertmacro QuoteTransportPath $BoundUpdateRoot $QuotedBoundUpdateRoot preview_command_invalid
preview_scope_ready:
  !insertmacro QuoteTransportPath $ReceiptPath $QuotedReceiptPath preview_command_invalid
  !insertmacro QuoteTransportPath $ResultPath $QuotedResultPath preview_command_invalid
  StrCpy $HelperCommand '"$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe" installer-preview --installation-root "$QuotedUpdateRoot" --candidate-root "$PLUGINSDIR\payload" --receipt "$QuotedReceiptPath" --ui-output "$PreviewUI"'
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  StrCmp $BackupRoot "" 0 preview_external_source
  !insertmacro AppendInstallerArchiveFlags
preview_external_source:
!endif
  StrCmp $BackupRoot "" preview_backup_ready
  !insertmacro QuoteTransportPath $BackupRoot $QuotedBackupRoot preview_command_invalid
  StrCpy $HelperCommand '$HelperCommand --backup-root "$QuotedBackupRoot"'
preview_backup_ready:
  StrCmp $BoundUpdateRoot "" +2
  StrCpy $HelperCommand '$HelperCommand --bound-installation "$QuotedBoundUpdateRoot"'
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 preview_command_invalid
  !insertmacro DiagnosticEvent "update_preview_helper" "started" "" "" "none"
  StrCpy $StageText "正在只读检查已有安装与本次更新范围。"
  Call ShowOperationStage
  Call RunHelper
  StrCpy $R8 $HelperOutput
  !insertmacro DiagnosticHelper "update_preview_helper" "$R8"
  StrCmp $HelperExit "0" 0 preview_helper_failed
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
  ReadINIStr $PreviewBackupFormat "$PreviewUI" "preview" "backup_format"
  StrCmpS $PreviewBackupFormat "full_tree_v1" preview_backup_format_valid
  StrCmpS $PreviewBackupFormat "data_only_v2" 0 preview_invalid
  StrCmpS $PreviewBackupMode "installation_temporary" 0 preview_invalid
preview_backup_format_valid:
  ReadINIStr $PreviewBrowserDataDisposition "$PreviewUI" "preview" "browser_data_disposition"
  StrCmpS $PreviewBrowserDataDisposition "legacy" preview_browser_data_valid
  StrCmpS $PreviewBrowserDataDisposition "first_switch_v2" preview_browser_data_valid
  StrCmpS $PreviewBrowserDataDisposition "first_switch_v2_owner_forward" preview_browser_data_valid
  StrCmpS $PreviewBrowserDataDisposition "retain_v2" 0 preview_invalid
preview_browser_data_valid:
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
  Call ReadRetentionOffer
  Pop $0
  StrCmpS $0 "true" 0 preview_invalid
  IfSilent preview_transport_ready
  Call IsPreviewedUpdateCommandBounded
  Pop $0
  StrCmpS $0 "true" 0 preview_update_command_invalid
preview_transport_ready:
  StrCpy $PreviewReady "1"
  !insertmacro DiagnosticEvent "update_preview_projection" "passed" "" "" "none"
  Return
preview_update_command_invalid:
  Call SetUpdateTransportFailure
  Return
preview_helper_failed:
  StrCmpS $DiagnosticCodeSource "helper" 0 preview_failed
!ifdef INSTALLER_PENDING_RECOVERY
  StrCmpS $DiagnosticCode "maintenance.previous_update_unresolved" preview_unresolved_update
  StrCmpS $DiagnosticCode "maintenance.pending_startup_blocked_use_independent_helper" preview_unresolved_update
!endif
  StrCmpS $DiagnosticCode "maintenance.local_021_to_022_contract_not_reviewed" 0 preview_failed
  DetailPrint "更新预检未通过：$DiagnosticCode"
  StrCpy $ResultTitle "此包不能从 0.2.1 升级"
  StrCpy $ResultText "此包未通过从 0.2.1 升级所需的数据兼容性审核，原安装未进入更新。请保留原安装和数据，使用已通过该审核的更新包。更换目录不能解决此问题。"
  StrCpy $ResultDetailText $R8 640
  Return
!ifdef INSTALLER_PENDING_RECOVERY
preview_unresolved_update:
  StrCpy $ResultTitle "发现未结清的切换"
  StrCpy $ResultText "请保留现有安装和 Data，不要重新执行更新。仅使用开始该次切换的同一套完整 Setup，选择「恢复中断更新」并核实。"
  StrCpy $ResultDetailText $R8 640
  Return
!endif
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
  StrCpy $ResultText "更新范围预检未通过，原安装未进入更新。请查看诊断详情中的具体原因。"
preview_done:
FunctionEnd

Function UpdateConfirmationPage
  StrCmp $InstallMode "update" +2
  Abort
  StrCmp $PreviewReady "1" +2
  Abort
  Call ClearUpdateApproval
  !insertmacro MUI_HEADER_TEXT "确认程序更新" "请核对程序替换范围和恢复点；提交后不提供任意降级。"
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
  StrCmpS $CandidateVersion "0.2.6" 0 notebook_notice_done
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:笔记格式升级：安装时不转换笔记。升级后首次访问旧笔记时，会先备份并核验，再转换格式。旧版无法读取新格式，请保留备份。$\r$\nSetup does not convert notes. When you first access an old notebook, the new app backs it up and verifies the backup before conversion. Keep your backups. Older versions cannot read the new format.$\r$\n$\r$\n"
notebook_notice_done:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:这里先核对版本和更新范围。正式执行更新时，安装器会在易辰停止后检查现有数据能否保留。$\r$\nThis preview confirms the version and update scope. Setup checks the existing data during the update, after YiChen stops.$\r$\n$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:本次升级替换易辰随发行版提供的程序文件，你对这些文件的手动修改不会沿用到新版。$\r$\nThis replaces YiChen's shipped program files. Manual changes to those files will not carry over.$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:通过易辰添加的组件、工具和个人数据不在替换范围。直接放入程序目录的自定义文件不属于受保护的用户数据，请先备份。$\r$\nComponents, tools, and personal data added through YiChen are not replaced. Back up custom files placed directly in the program folder; they are not protected user data.$\r$\n$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:本次更新不执行单独的内置模型修复。$\r$\nThis update does not run the separate built-in model repair.$\r$\n$\r$\n"
  StrCmpS $PreviewRetentionRequired "1" 0 retention_summary_done
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:旧恢复备份（须另行确认） / Prior backup (separate approval)$\r$\n"
  StrCmpS $PreviewPreservesBackup "1" 0 retention_regular_summary
  StrCmpS $PreviewPreservesWarning "1" 0 retention_local_summary
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:上次备份清理未确认完成。保留旧备份、原告警记录和相关文件，不重试旧清理。本次只转存非活动程序。$\r$\nPrior backup cleanup was not confirmed complete. The old backup, warning record and related files will be kept. Setup only archives the inactive program and does not retry cleanup.$\r$\n"
retention_local_summary:
  StrCmpS $PreviewPreservesLocalRecovery "1" 0 retention_preserved_path
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:保留 0.2.3 到 0.2.4 的专项恢复备份及本次恢复点，仅将下方非活动旧程序转存到该备份内。不删除旧数据，不提供直接降级。$\r$\nThe protected 0.2.3 to 0.2.4 recovery backup and the new recovery point are kept. Only the listed inactive program moves into that backup. No old data is deleted. This is not a downgrade option.$\r$\n"
retention_preserved_path:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:转存位置 / Preserved program: $PreviewPreservedProgramPath$\r$\n"
retention_regular_summary:
  StrCmpS $PreviewP17RecoveryRisk "1" 0 +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:替换后，本安装的恢复点不能再回到所列旧版本或旧数据库格式。$\r$\nReplacing this point removes this installation's rollback path to the listed old version and database format.$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:旧备份版本 / Backup version: $PreviewRetentionVersion$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:旧备份构建 / Backup build: $PreviewRetentionBuild$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:旧备份位置 / Backup folder: $PreviewRetentionPath$\r$\n"
  StrCmp $PreviewRetentionSlot "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:关联旧程序 / Old program slot: $PreviewRetentionSlot$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:$\r$\n"
retention_summary_done:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:安装：$PreviewRoot$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:原 Data：$DataRoot$\r$\n"
  StrCmpS $PreviewLayout "flat_default_data" 0 managed_layout_summary
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:布局：首次接纳此安装的默认 Data；不搜索或替换其他外置 Data。$\r$\n"
  Goto layout_summary_done
managed_layout_summary:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:布局：原受管安装；Data 继续取自原激活记录。$\r$\n"
layout_summary_done:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:恢复记录和数据备份根目录 / Recovery and data backup root: $PreviewBackup$\r$\n"
  StrCmpS $PreviewBackupFormat "data_only_v2" 0 full_backup_summary
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:易辰停止后备份受保护数据，保留原程序供恢复，不另复制。$\r$\nWith YiChen closed, Setup backs up protected data and keeps the current program without copying it.$\r$\n"
  StrCmpS $PreviewBrowserDataDisposition "legacy" 0 browser_v2_scope_summary
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:指定浏览器缓存及两类 Network 临时文件原位保留，不备份，回滚不覆盖。$\r$\nThe listed items stay in place. They are not backed up or overwritten by rollback.$\r$\n相对 Data 的位置 / Paths relative to Data: identities/<identity>/browser-profile/EBWebView/Default/$\r$\nCache/Cache_Data, Cache/No_Vary_Search$\r$\nShared Dictionary/cache$\r$\nShared Dictionary/db, Shared Dictionary/db-journal$\r$\nShared Dictionary/db-wal, Shared Dictionary/db-shm$\r$\nNetwork/SCT Auditing Pending Reports<UUID>.tmp$\r$\nNetwork/TransportSecurity<UUID>.tmp$\r$\n"
  Goto backup_format_summary_done
full_backup_summary:
  StrCmpS $PreviewBrowserDataDisposition "legacy" 0 scoped_full_backup_summary
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:本次恢复点包含完整原程序和全部原 Data 的备份。$\r$\nThe recovery point includes a full backup of the current program and existing data.$\r$\n"
  Goto backup_format_summary_done
scoped_full_backup_summary:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:本次恢复点备份完整原程序及受保护的数据。$\r$\nThe recovery point backs up the complete current program and protected data.$\r$\n"
browser_v2_scope_summary:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:每个人物目录下不纳入本次备份的路径 / Paths excluded from this backup under each identity:$\r$\nbrowser-profile, browser-service, .browser-profile-retired-v1, .browser-service-retired-v1, browser-module-v2/profile$\r$\n新版浏览器 profile 原位保留，回滚不覆盖；新版服务数据仍纳入备份。$\r$\nThe new browser profile stays in place and is not overwritten by rollback. The new browser service data is still backed up.$\r$\n"
  StrCmpS $PreviewBrowserDataDisposition "first_switch_v2" browser_v2_first_switch_summary
  StrCmpS $PreviewBrowserDataDisposition "first_switch_v2_owner_forward" 0 retained_browser_v2_summary
browser_v2_first_switch_summary:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:首次切换：先确认旧程序和所带浏览器运行库已停止，再启用新版模块；旧模块不再作为运行入口。旧 profile、登录、历史记录和服务资料全部原位保留，不扫描凭据、不改权限、不自动删除，也不自动迁入新版。新版不恢复旧浏览器实例；旧地址与实例仍以原布局备份为恢复来源。原位保留的资料不在本次备份内，回滚不覆盖，保留不代表新版已能读取。$\r$\nFirst switch: Setup proves the old program and bundled browser runtime are stopped before activating the replacement; the old module is no longer the active entry. Legacy profiles, sign-ins, history and service data stay in place. Setup does not scan credentials, change their permissions, delete or migrate them. Old browser instances are not restored in the new module; original layout backups retain their source addresses and instances. In-place sources are not copied into this backup or overwritten by rollback. Retention does not imply new-module readback.$\r$\n"
  StrCmpS $PreviewBrowserDataDisposition "first_switch_v2_owner_forward" browser_v2_owner_forward_summary
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:安装提交后，首次登录打开已有工作区时，新版先备份数据库并验证可恢复，再分步迁移本机文件（18 到 20）和资源（50 到 51）。失败时前序步骤可能已提交；保留备份与诊断，不会自动回退，不要用旧版打开已升级的数据。$\r$\nAfter installation commits, the first authenticated opening of an existing workspace verifies a database backup and its restore before migrating local files (18 to 20) and resources (50 to 51) in separate steps. Earlier steps can commit before a later failure. Keep backups and diagnostics; there is no automatic downgrade. Do not open migrated data with the old version.$\r$\n"
  Goto browser_v2_appearance_summary
browser_v2_owner_forward_summary:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:安装仅更新程序。提交后，新版首次登录打开已有工作区时验证 PostgreSQL 备份可恢复，再迁移本机文件（18 到 20）、资源（50 到 51）和 ModStore（4 到 6）。后序失败不撤销前序提交。$\r$\nSetup updates the program only. On first authenticated opening, the app verifies a PostgreSQL backup can be restored, then migrates local files (18 to 20), resources (50 to 51), and ModStore (4 to 6). A later failure does not undo already committed steps.$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:北辰运行状态 SQLite（29 到 31）在授予写权限前验证和提交。授予前失败保留旧库，授予后仅向前修复，不撤销 PostgreSQL 已提交步骤。保留备份和诊断，不要用旧程序打开已升级的数据。$\r$\nBeichen validates and commits its SQLite runtime state (29 to 31) before granting business writes. A failure before the grant preserves the old database; a failure after the grant requires forward repair. Neither undoes committed PostgreSQL steps. Keep backups and diagnostics; do not open migrated data with the old app.$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:安装失败且尚未提交时，可恢复原程序并保留原数据。安装一旦提交，不支持仅切回旧程序。新版保存搜索设置后写入 V2 格式，旧版不能读取。$\r$\nBefore commit, a failed upgrade can recover the old program and retain its original data. After commit, switching back to the old program alone is not supported. Saving search settings in the new app writes V2, which the old app cannot read.$\r$\n"
browser_v2_appearance_summary:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:读取旧外观时，全局配色和材质恢复为默认；壁纸、轮播、透明度和减少动态效果保持。$\r$\nLoading old appearance settings resets the global palette and material to the default, preserving wallpaper, slideshow, opacity and reduced motion.$\r$\n"
  Goto backup_format_summary_done
retained_browser_v2_summary:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:本次为新版浏览器模块的后续更新；旧资料继续原位保留，不重放历史清理许可。$\r$\nThis later update keeps legacy data in place and never replays a historical cleanup approval.$\r$\n"
backup_format_summary_done:
  StrCmpS $PreviewBackupMode "installation_temporary" 0 backup_summary_done
  StrCmpS $PreviewPreservesBackup "1" backup_summary_done
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:先建立、校验并保留本次恢复点，再处理获准的旧备份。$\r$\nSetup verifies and keeps the new recovery point before replacing any approved prior backup.$\r$\n"
backup_summary_done:
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:当前版本：$CurrentVersion$\r$\n当前 build：$CurrentBuild$\r$\n候选版本：$CandidateVersion$\r$\n候选 build：$CandidateBuild$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:安装阶段不迁移数据，不重建身份，不启动下载。$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:预览回执：$ReceiptPath$\r$\n"
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:结果回执：$ResultPath"
  SendMessage $Summary ${EM_SETSEL} 0 0
  SendMessage $Summary ${EM_SCROLLCARET} 0 0
  ${NSD_CreateCheckbox} 0 116u 100% 20u "确认以上安装、原 Data、候选及备份范围，并执行更新"
  Pop $ConfirmInput
  nsDialogs::Show
FunctionEnd

Function ClearUpdateApproval
  StrCpy $UpdateConfirmed "0"
  StrCpy $ConfirmedRetentionDigest ""
  StrCpy $ConfirmedP17WaiverDigest ""
FunctionEnd

Function UpdateConfirmationPageLeave
  Call ClearUpdateApproval
  ${NSD_GetState} $ConfirmInput $0
  StrCmp $0 ${BST_CHECKED} confirm_retention_if_needed
  MessageBox MB_OK|MB_ICONEXCLAMATION "尚未确认更新范围，未执行更新。" /SD IDOK
  Abort
confirm_retention_if_needed:
  StrCmpS $PreviewRetentionRequired "0" update_scope_confirmed
  StrCmpS $PreviewRetentionRequired "1" 0 retention_declined
  StrCmpS $PreviewPreservesBackup "0" retention_regular_approval
  StrCmpS $PreviewPreservesBackup "1" 0 retention_declined
  StrCmpS $PreviewPreservesLocalRecovery "1" retention_local_approval
  StrCmpS $PreviewPreservesLocalRecovery "0" 0 retention_declined
  StrCmpS $PreviewPreservesWarning "1" 0 retention_declined
  MessageBox MB_YESNOCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "上次清理结果未确认。本次会保留相关文件和记录，不重试清理。确认当前版本和数据正常，同意只转存预览所列旧程序后升级？$\r$\n选择「否」或「取消」不更新、不转存。$\r$\n$\r$\nPrior cleanup is unconfirmed. Its files and records will remain intact. Confirm the current version and data work and archive only the listed old program before updating? No or Cancel leaves everything unchanged." /SD IDCANCEL IDYES retention_confirmed
  Goto retention_declined
retention_local_approval:
  StrCpy $1 ""
  StrCpy $2 ""
  StrCmpS $PreviewPreservesWarning "0" retention_local_prompt
  StrCmpS $PreviewPreservesWarning "1" 0 retention_declined
  StrCpy $1 "$\r$\n上次备份清理未确认完成。保留原告警记录和相关文件，不重试清理。"
  StrCpy $2 "$\r$\nPrior backup cleanup was not confirmed complete. Its warning record and related files are kept; cleanup is not retried."
retention_local_prompt:
  MessageBox MB_YESNOCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "我已确认当前版本和数据正常，同意只把预览所列非活动旧程序转存到 0.2.3 到 0.2.4 的专项恢复备份。专项备份与本次恢复点均保留，不提供直接降级。$1$\r$\n选择「否」或「取消」不更新、不转存。$\r$\n$\r$\nYes: I verified my current version and data and approve moving only the listed inactive program into the protected 0.2.3 to 0.2.4 recovery backup. Both recovery points are kept. This does not enable a downgrade.$2$\r$\nNo or Cancel leaves the installation and backups unchanged." /SD IDCANCEL IDYES retention_confirmed
  Goto retention_declined
retention_regular_approval:
  MessageBox MB_YESNOCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "选择「是」表示：我已确认当前版本可用、原有数据正常，同意在建立、校验并保留本次恢复点后，仅替换预览所列旧备份与关联旧程序。$\r$\n选择「否」或「取消」不会更新或替换。若当前版本或数据异常，请退出并保留备份。$\r$\n$\r$\nYes means: I verified the current version and my existing data work. I approve replacing only the prior backup and any old program slot listed in the preview, after Setup verifies and keeps the new recovery point.$\r$\nNo or Cancel leaves the installation and backups unchanged. If anything is wrong, exit Setup and keep the backups." /SD IDCANCEL IDYES retention_confirmed
retention_declined:
  ${NSD_Uncheck} $ConfirmInput
  !insertmacro DiagnosticEvent "update_retention_consent" "cancelled" "" "installer.retention_confirmation_declined" "wrapper"
  Abort
retention_confirmed:
  StrCmpS $PreviewP17RecoveryRisk "0" retention_apply_approved
  StrCmpS $PreviewP17RecoveryRisk "1" 0 retention_declined
  MessageBox MB_YESNOCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "替换后，本次新恢复点只能回到当前版本及其数据，不能再用本安装的恢复点退回所列旧版本或旧数据库格式。$\r$\n选择「是」表示：我已在当前版本登录并确认旧记忆和原有数据可读；我理解以上限制，同意替换所列旧恢复点与旧程序（如有）。$\r$\n选择「否」或「取消」保留原安装与全部备份。$\r$\n$\r$\nThe new recovery point is for the current version only. Replacing this point removes this installation's rollback path to the listed old version and database format.$\r$\nYes means I signed in to the current version, verified my old memories and data are readable, and accept replacing the listed prior recovery point and any listed program slot. No or Cancel keeps the installation and backups unchanged." /SD IDCANCEL IDYES retention_p17_confirmed
  Goto retention_declined
retention_p17_confirmed:
  StrCpy $ConfirmedP17WaiverDigest $PreviewRetentionDigest
retention_apply_approved:
  StrCpy $ConfirmedRetentionDigest $PreviewRetentionDigest
  !insertmacro DiagnosticEvent "update_retention_consent" "passed" "" "" "none"
update_scope_confirmed:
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
  StrCmp $ResultBackupCleanupError "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:备份清理错误：$ResultBackupCleanupError$\r$\n"
  StrCmp $ResultPriorBackupRetirementError "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:旧备份替换警告 / Prior backup warning: $ResultPriorBackupRetirementError$\r$\n"
  StrCmp $ResultRetirementDiagnosticPhase "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:旧备份处理阶段 / Backup phase: $ResultRetirementDiagnosticPhase$\r$\n"
  StrCmp $ResultRetirementDiagnosticCode "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:旧备份诊断码 / Backup diagnostic code: $ResultRetirementDiagnosticCode$\r$\n"
  StrCmp $ResultRetirementDiagnosticOsError "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:系统错误码 / OS error: $ResultRetirementDiagnosticOsError$\r$\n"
  StrCmp $ResultPreservationError "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:结果保存错误：$ResultPreservationError$\r$\n"
  StrCmp $ResultSession "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:session：$ResultSession$\r$\n"
  StrCmp $ResultJournal "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:journal：$ResultJournal$\r$\n"
  StrCmp $ResultBackupCleanup "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:本次恢复点状态 / New recovery point status: $ResultBackupCleanup$\r$\n"
  StrCmp $ResultPriorBackupRetirement "" +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:旧备份处理 / Prior backup status: $ResultPriorBackupRetirement$\r$\n"
  StrCmpS $ResultPriorBackupRetirement "retained_protected" 0 +2
  SendMessage $Summary ${EM_REPLACESEL} 0 "STR:旧程序转存位置 / Preserved program: $PreviewPreservedProgramPath$\r$\n"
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

!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
Function RepairExisting
  IfSilent repair_silent_rejected
  Call PrepareArchiveBootstrap
  StrCmp $ArchiveBootstrapReady "1" 0 repair_done
  !insertmacro QuoteTransportPath $UpdateRoot $QuotedUpdateRoot repair_command_invalid
  StrCpy $HelperCommand '"$PLUGINSDIR\yichen-updater.exe" repair-installer --staging-root "$PLUGINSDIR" --asset-root "$QuotedArchiveAssetRoot" --descriptor-sha256 "${PAYLOAD_PROGRAM_DESCRIPTOR_SHA256}" --target-root "$QuotedUpdateRoot"'
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 repair_command_invalid
  StrCpy $StageText "正在等待同版本修复控制台。请在控制台确认或取消。"
  Call ShowOperationStage
  !insertmacro DiagnosticEvent "repair_helper" "started" "" "" "none"
  ; This explicit interactive operation needs a visible console and keyboard input.
  ClearErrors
  ExecWait "$HelperCommand" $HelperExit
  IfErrors repair_launch_failed
  !insertmacro DiagnosticEvent "repair_helper" "observed" "$HelperExit" "" "none"
  StrCpy $ResultDetailText "repair_helper_exit=$HelperExit"
  StrCmpS $HelperExit "0" repair_complete
  StrCmpS $HelperExit "3" repair_cancelled
  StrCmpS $HelperExit "2" repair_failed
  StrCpy $ResultExit "30"
  StrCpy $ResultTitle "修复结果待确认 / Repair outcome unknown"
  StrCpy $ResultText "未能确认修复结果。请保留安装目录与数据，不要覆盖或反复执行。$\r$\nRepair outcome unknown. Keep the installation and data. Do not overwrite or retry."
  Return
repair_complete:
  StrCpy $ResultExit "0"
  StrCpy $ResultTitle "同版本框架校验完成 / Framework verified"
  StrCpy $ResultText "框架程序已按需修复。内置模型结果以维护控制台为准。未升级或启动易辰，未改动用户数据或外部依赖。$\r$\nFramework files were repaired as needed. See the maintenance console for built-in model results. No upgrade, launch, or changes to user data or external dependencies."
  Return
repair_cancelled:
  StrCpy $ResultExit "3"
  StrCpy $ResultTitle "已取消修复 / Repair cancelled"
  StrCpy $ResultText "未改动所选安装的程序。$\r$\nNo changes were made to the selected program."
  Return
repair_failed:
  StrCpy $ResultExit "2"
  StrCpy $ResultTitle "部分或全部修复未完成 / Repair did not fully complete"
  StrCpy $ResultText "请保留现有目录与数据，按维护控制台的结果处理，不要覆盖或重跑。$\r$\nKeep the installation and data. Follow the console result; do not overwrite or retry."
  Return
repair_launch_failed:
  !insertmacro DiagnosticEvent "repair_helper" "failed" "" "installer.repair_launch_failed" "wrapper"
  StrCpy $ResultTitle "修复未执行 / Repair not run"
  StrCpy $ResultText "未能打开修复控制台。未修复或升级程序。$\r$\nCould not open the repair console. No repair or upgrade was run."
  Return
repair_command_invalid:
  !insertmacro DiagnosticEvent "repair_command" "failed" "" "installer.maintenance_command_invalid" "wrapper"
  StrCpy $ResultTitle "修复未执行 / Repair not run"
  StrCpy $ResultText "路径参数无效。未修复程序，请选用更短的明确路径。$\r$\nInvalid path arguments. No repair was run; use shorter paths."
  Return
repair_silent_rejected:
  !insertmacro DiagnosticEvent "repair_command" "blocked" "" "installer.repair_interactive_required" "wrapper"
  StrCpy $ResultTitle "修复需要交互确认 / Repair requires confirmation"
  StrCpy $ResultText "未执行修复，请不要使用 /S。$\r$\nNo repair was run. Run without /S."
repair_done:
FunctionEnd
!endif

!ifdef INSTALLER_PENDING_RECOVERY
Function RecoverInterruptedSetup
  IfSilent recovery_no_console
  StrCmp $BoundUpdateRoot "" 0 recovery_no_console
  Call CheckTemporaryPayloadSpace
  Pop $0
  StrCmpS $0 "true" 0 recovery_setup_done
  ; Keep the resume volumes independent of any previous normal-update preview.
  SetOutPath "$PLUGINSDIR\setup-recovery"
  ClearErrors
  File /oname=yichen-updater.exe "${PAYLOAD_ROOT}\runtime\maintenance\yichen-updater.exe"
  File /oname=installer-program.json "${PAYLOAD_PROGRAM_DESCRIPTOR}"
  IfErrors recovery_transport_failed
  SetOutPath "$PLUGINSDIR"
  !insertmacro QuoteTransportPath $EXEDIR $QuotedArchiveAssetRoot recovery_transport_failed
  !insertmacro QuoteTransportPath $UpdateRoot $QuotedUpdateRoot recovery_transport_failed
  StrCpy $HelperCommand '"$PLUGINSDIR\setup-recovery\yichen-updater.exe" installer-recover --staging-root "$PLUGINSDIR\setup-recovery" --asset-root "$QuotedArchiveAssetRoot" --descriptor-sha256 "${PAYLOAD_PROGRAM_DESCRIPTOR_SHA256}" --target-root "$QuotedUpdateRoot"'
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 recovery_transport_failed
  StrCpy $StageText "正在等待中断恢复控制台。请核对显示的事务并确认或取消。"
  Call ShowOperationStage
  !insertmacro DiagnosticEvent "setup_recovery_helper" "started" "" "" "none"
  ClearErrors
  ExecWait "$HelperCommand" $HelperExit
  IfErrors recovery_launch_failed
  !insertmacro DiagnosticEvent "setup_recovery_helper" "observed" "$HelperExit" "" "none"
  StrCpy $ResultDetailText "setup_recovery_helper_exit=$HelperExit"
  Call RenderSetupRecoveryResult
  Return
recovery_transport_failed:
  SetOutPath "$PLUGINSDIR"
  !insertmacro DiagnosticEvent "setup_recovery_command" "failed" "" "installer.recovery_media_or_command_invalid" "wrapper"
  Goto recovery_not_run
recovery_launch_failed:
  !insertmacro DiagnosticEvent "setup_recovery_helper" "failed" "" "installer.recovery_launch_failed" "wrapper"
  Goto recovery_not_run
recovery_no_console:
  !insertmacro DiagnosticEvent "setup_recovery_command" "blocked" "" "installer.recovery_interactive_console_required" "wrapper"
recovery_not_run:
  StrCpy $ResultExit "2"
  StrCpy $ResultTitle "未执行恢复"
  StrCpy $ResultText "恢复需要交互控制台及本次切换所用的完整 Setup。请保留安装、数据与恢复材料。"
recovery_setup_done:
FunctionEnd
!endif

Section "安装或维护本机程序"
  ; File /r lives in a function, so NSIS does not infer this section's footprint.
  AddSize ${PAYLOAD_REQUIRED_KIB}
  StrCmp $BoundUpdateRoot "" maintenance_scope_ready
  StrCmpS $InstallMode "update" 0 update_transport_failed
  StrCmpS $UpdateRoot $BoundUpdateRoot 0 update_transport_failed
maintenance_scope_ready:
  ; Each InstFiles page starts this section once on NSIS's native worker thread.
  StrCmp $OperationStage "preview" prepare_update_preview
  StrCmp $OperationStarted "1" section_return
  StrCpy $OperationStarted "1"
  StrCpy $MaintenanceRunning "1"
!ifdef INSTALLER_PENDING_RECOVERY
  StrCmpS $InstallMode "recover" recover_existing
!endif
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  StrCmpS $InstallMode "repair" repair_existing
!endif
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
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  StrCmpS $InstallMode "fresh" fresh_archive_source
!endif
  Call ExtractPayload
  StrCmp $PayloadReady "1" 0 operation_done
  StrCmp $InstallMode "update" update_existing
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  Goto operation_done
fresh_archive_source:
  Call PrepareArchiveBootstrap
  StrCmp $ArchiveBootstrapReady "1" 0 operation_done
!endif
  StrCpy $StageText "正在校验程序并安装到新目录；不会启动程序或创建身份。"
  Call ShowOperationStage
  !insertmacro QuoteTransportPath $INSTDIR $QuotedInstallDir fresh_transport_failed
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  StrCpy $HelperExecutable "$PLUGINSDIR\yichen-updater.exe"
  StrCpy $HelperProgressPath "$PLUGINSDIR\install-progress.ini"
  StrCpy $HelperCommand '"$PLUGINSDIR\yichen-updater.exe" install-fresh --staging-root "$PLUGINSDIR" --asset-root "$QuotedArchiveAssetRoot" --descriptor-sha256 "${PAYLOAD_PROGRAM_DESCRIPTOR_SHA256}" --target-root "$QuotedInstallDir" --installer-progress'
!else
  StrCpy $HelperCommand '"$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe" install-fresh --source-root "$PLUGINSDIR\payload" --target-root "$QuotedInstallDir"'
!endif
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
  StrCpy $OverallEstimate "96"
  StrCpy $StageText "程序已安装，正在检查离线依赖；不会下载或安装任何内容。"
  Call ShowOperationStage
  StrCpy $DependencyReportPath "$PLUGINSDIR\dependency-report.txt"
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
  StrCpy $HelperCommand '"$PLUGINSDIR\yichen-updater.exe" check-dependencies "$QuotedInstallDir" ${FRESH_DEPENDENCY_PROFILE} --installer-report "$DependencyReportPath"'
!else
  StrCpy $HelperCommand '"$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe" check-dependencies "$QuotedInstallDir" ${FRESH_DEPENDENCY_PROFILE} --installer-report "$DependencyReportPath"'
!endif
  Call IsBoundedCommand
  Pop $0
  StrCpy $HelperExit "installer.dependency_command_invalid"
  StrCmpS $0 "true" 0 dependency_report_failed
  !insertmacro DiagnosticEvent "fresh_dependency_helper" "started" "" "" "none"
  ; Dependency text is the explicit Unicode report, never stdout code-page guesses.
  Call RunHelper
  !insertmacro DiagnosticHelper "fresh_dependency_helper" "$HelperOutput"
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
  StrCpy $ResultText "程序已安装完成。"
  Goto operation_done
!if ${PAYLOAD_PROGRAM_ARCHIVE} == 1
repair_existing:
  Call RepairExisting
  Goto operation_done
!endif
update_existing:
  IfSilent 0 update_confirm_check
  Call PreparePreview
  StrCmp $PreviewReady "1" 0 operation_done
  StrCmpS $PreviewRetentionRequired "0" 0 update_retention_unconfirmed
  StrCmp $SilentConfirmed "1" 0 operation_done
  StrCpy $UpdateConfirmed "1"
update_confirm_check:
  StrCmp $PreviewReady "1" 0 operation_done
  StrCmp $UpdateConfirmed "1" 0 operation_done
  Call BuildUpdateCommand
  StrCmpS $PreviewRetentionRequired "0" update_no_retirement
  StrCmpS $PreviewRetentionRequired "1" 0 update_retention_unconfirmed
  StrCmp $ConfirmedRetentionDigest "" update_retention_unconfirmed
  StrCmpS $ConfirmedRetentionDigest $PreviewRetentionDigest 0 update_retention_unconfirmed
  StrCpy $HelperCommand '$HelperCommand${INSTALLER_REPLACE_RETAINED_BACKUP_ARG}$ConfirmedRetentionDigest'
  StrCmpS $PreviewP17RecoveryRisk "0" update_no_p17_waiver
  StrCmpS $PreviewP17RecoveryRisk "1" 0 update_retention_unconfirmed
  StrCmpS $ConfirmedP17WaiverDigest $ConfirmedRetentionDigest 0 update_retention_unconfirmed
  StrCpy $HelperCommand '$HelperCommand${INSTALLER_WAIVE_P17_RECOVERY_ARG}$ConfirmedP17WaiverDigest'
  Goto update_command_ready
update_no_retirement:
  StrCmp $ConfirmedRetentionDigest "" 0 update_retention_unconfirmed
update_no_p17_waiver:
  StrCmp $ConfirmedP17WaiverDigest "" 0 update_retention_unconfirmed
update_command_ready:
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 update_transport_failed
  StrCpy $StageText "正在执行受保护的程序更新；请等待正式维护结果。"
  Call ShowOperationStage
  DetailPrint "按已确认的范围检查冷停、恢复点与整包激活；不会结束未知任务。"
  !insertmacro DiagnosticEvent "update_helper" "started" "" "" "none"
  Call RunHelper
  StrCpy $HelperExecutable ""
  !insertmacro DiagnosticHelper "update_helper" ""
  !insertmacro DiagnosticEvent "update_result_projection" "started" "" "" "none"
  StrCpy $ResultDetailText $HelperOutput
  Call ReadUpdateResult
  StrCmpS $ResultExit "0" 0 +2
  StrCpy $ResultText "$ResultText$\r$\n内置模型如需核对，请在新版设置的「版本管理」中发起同版本修复。"
  !insertmacro DiagnosticEvent "update_result_projection" "observed" "$HelperExit" "$ResultError" "helper"
  DetailPrint "更新 outcome=$ResultOutcome phase=$ResultPhase error_code=$ResultError session=$ResultSession"
  StrCmp $ResultBackupCleanupError "" +2
  DetailPrint "backup_cleanup_error_code=$ResultBackupCleanupError"
  StrCmp $ResultPriorBackupRetirement "" +2
  DetailPrint "prior_backup_retirement=$ResultPriorBackupRetirement"
  StrCmp $ResultPriorBackupRetirementError "" +2
  DetailPrint "prior_backup_retirement_error_code=$ResultPriorBackupRetirementError"
  StrCmp $ResultRetirementDiagnosticPhase "" +2
  DetailPrint "retirement_diagnostic_phase=$ResultRetirementDiagnosticPhase"
  StrCmp $ResultRetirementDiagnosticCode "" +2
  DetailPrint "retirement_diagnostic_code=$ResultRetirementDiagnosticCode"
  StrCmp $ResultRetirementDiagnosticOsError "" +2
  DetailPrint "retirement_diagnostic_os_error=$ResultRetirementDiagnosticOsError"
  StrCmp $ResultPreservationError "" +2
  DetailPrint "result_preservation_error_code=$ResultPreservationError"
  DetailPrint "journal=$ResultJournal result=$ResultPath"
  Goto operation_done
update_transport_failed:
  Call SetUpdateTransportFailure
  Goto operation_done
update_retention_unconfirmed:
  StrCpy $ResultExit "2"
  StrCpy $ResultError "installer.retention_interactive_required"
  !insertmacro DiagnosticEvent "update_retention_consent" "blocked" "" "$ResultError" "wrapper"
  StrCpy $ResultTitle "旧备份需要交互确认 / Backup approval required"
  StrCpy $ResultText "未更新，未替换旧备份。请交互打开安装器，检查当前版本和数据后再确认。$\r$\nNo update or replacement. Open Setup interactively to review and approve."
  Goto operation_done
!ifdef INSTALLER_PENDING_RECOVERY
recover_existing:
  Call RecoverInterruptedSetup
  Goto operation_done
!endif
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
