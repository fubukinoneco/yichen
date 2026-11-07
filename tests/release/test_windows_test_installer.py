"""Static boundaries of the NSIS wrapper, complementing native install tests."""
from pathlib import Path
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class InstallerBoundaryTests(unittest.TestCase):
    def setUp(self):
        self.wrapper = (ROOT / "tools/release/windows-test-installer.nsi").read_text(encoding="utf-8")
        self.contract = (ROOT / "tools/release/windows-test-installer-contract.nsh").read_text(encoding="utf-8")
        self.script = self.wrapper + "\n" + self.contract
        self.builder = (ROOT / "tools/release/build-windows-test-installer.ps1").read_text(encoding="utf-8")

    def function(self, name):
        match = re.search(rf"^Function {re.escape(name)}\n(.*?)^FunctionEnd$", self.script, re.M | re.S)
        self.assertIsNotNone(match, name)
        return match.group(1)

    def test_wrapper_is_per_user_and_extracts_only_to_private_temp(self):
        self.assertIn("RequestExecutionLevel user", self.script)
        self.assertIn('SetOutPath "$PLUGINSDIR\\payload"', self.script)
        self.assertNotIn('SetOutPath "$INSTDIR', self.script)
        self.assertNotIn("WriteReg", self.script)
        self.assertNotIn("WriteUninstaller", self.script)

    def test_actual_publication_uses_guarded_first_party_helper(self):
        self.assertIn('install-fresh --source-root "$PLUGINSDIR\\payload" --target-root "$QuotedInstallDir"', self.script)
        self.assertLess(self.script.index("install-fresh"), self.script.index("check-dependencies"))
        self.assertIn('StrCmp $HelperExit "0" installed', self.script)
        self.assertIn('StrCpy $ResultExit "3"', self.script)
        self.assertIn("SetErrorLevel $ResultExit", self.script)

    def test_existing_fresh_target_is_only_an_early_negative_check(self):
        section = self.wrapper.split('Section "', 1)[1]
        preflight = section.split("prepare_operation_payload:\n", 1)[0]
        self.assertIn('StrCmp $InstallMode "update" prepare_operation_payload', preflight)
        self.assertIn('StrCmpS $0 "exists" 0 prepare_operation_payload', preflight)
        self.assertIn('StrCpy $ResultError "installer.target_exists"', preflight)
        self.assertIn("Goto operation_done", preflight)
        self.assertNotIn("Call ExtractPayload", preflight)
        self.assertLess(section.index("Call ProbeFreshTargetExists"), section.index("Call ExtractPayload"))
        probe = self.function("ProbeFreshTargetExists")
        self.assertIn("GetFileAttributesW", probe)
        self.assertIn('StrCpy $0 "unproved"', probe)
        for mutation in ("CreateDirectory", "Delete", "RMDir", "FileOpen"):
            self.assertNotIn(mutation, probe)
        self.assertIn('install-fresh --source-root', section)

    def test_compiler_launch_is_checked_before_inventory_and_compression(self):
        probe = self.builder.index("Invoke-PackagingProcess 'compiler-version'")
        self.assertEqual(self.builder.count("Invoke-PackagingProcess 'compiler-version'"), 1)
        self.assertLess(probe, self.builder.index("Invoke-PackagingProcess 'candidate-verify'"))
        self.assertLess(probe, self.builder.index("Invoke-PackagingProcess 'cpu-companion'"))

    def test_system_plugin_is_reserved_before_any_payload(self):
        self.assertLess(self.wrapper.index("ReserveFile /plugin System.dll"), self.wrapper.index("File /r"))
        fixture = (ROOT / "tests/release/fixtures/windows-installer-contract.nsi").read_text(encoding="utf-8")
        self.assertLess(fixture.index("ReserveFile /plugin System.dll"), fixture.index("File /oname="))
        self.assertLess(fixture.index("File /oname="), fixture.index('!include "${CONTRACT_INCLUDE}"'))
        section = fixture.split("Section\n", 1)[1]
        self.assertLess(section.index("Call ProbeFreshTargetExists"), section.index("Call OpenDiagnostic"))

    def test_diagnostics_are_optional_create_new_single_handle_side_evidence(self):
        self.assertIn("Call ReadDiagnosticOption", self.wrapper)
        reading = self.function("ReadDiagnosticOption")
        self.assertIn("shell32::CommandLineToArgvW", reading)
        self.assertIn("kernel32::LocalFree", reading)
        self.assertLess(reading.index("kernel32::lstrlenW"), reading.index("kernel32::lstrcpynW"))
        self.assertIn('StrCmpS $0 "/D=" diagnostic_option_free', reading)
        self.assertIn("installer_diagnostic_schema_version = 1", self.builder)
        opening = self.function("OpenDiagnostic")
        self.assertIn('StrCmp $DiagnosticPath "" diagnostic_open_done', opening)
        self.assertIn("i 1, i 0x00200080", opening)  # CREATE_NEW + OPEN_REPARSE_POINT.
        self.assertIn("i 3, i 0x02200000", opening)  # Existing pinned directory, never a reparse target.
        self.assertIn("IntOp $1 $1 & 0x410", opening)
        for instruction in ("FileOpen", "WriteINIStr", "Delete", "CreateDirectory", "SetErrorLevel"):
            self.assertNotIn(instruction, opening)
        self.assertIn("kernel32::WriteFile(p $DiagnosticHandle", self.function("WriteDiagnosticText"))
        self.assertIn("kernel32::FlushFileBuffers", self.function("WriteDiagnosticText"))
        self.assertIn("IntCmp $3 131072", self.function("WriteDiagnosticText"))
        self.assertIn("Call FinalizeDiagnostic\n  SetErrorLevel $ResultExit", self.wrapper)

    def test_diagnostics_classify_independent_failure_stages_without_free_text(self):
        for stage in ("cpu_prepare_helper", "cpu_candidate_report", "fresh_install_helper",
                      "fresh_dependency_report", "update_preview_helper", "update_result_projection"):
            self.assertIn(f'"{stage}"', self.wrapper)
        recording = self.function("RecordHelperDiagnostic")
        self.assertIn('StrCpy $DiagnosticOutput $DiagnosticOutput 768', recording)
        self.assertIn('StrCpy $DiagnosticCode "unclassified"', recording)
        self.assertIn("diagnostic_helper_key", recording)
        writer = self.function("WriteDiagnosticText")
        self.assertNotIn("$DiagnosticOutput", writer)
        self.assertNotIn("SetErrorLevel", writer)

    def test_fresh_failure_shows_bounded_helper_output_without_guessing_the_cause(self):
        fresh = self.wrapper.split('Section "', 1)[1].split("installed:\n", 1)[0]
        self.assertIn("Call RunHelper", fresh)
        self.assertIn("StrCpy $FreshHelperOutput $HelperOutput", fresh)
        self.assertIn("Call RenderFreshFailure", fresh)
        failure = self.function("RenderFreshFailure")
        self.assertIn('StrCpy $FreshHelperOutput $FreshHelperOutput 768', failure)
        self.assertIn("$HelperExit", failure)
        self.assertIn("$FreshHelperOutput", failure)
        self.assertNotIn('StrCpy $ResultText "新安装不接管已有目录', failure)

    def test_complete_payload_space_is_reported_and_checked_before_extraction(self):
        section = self.wrapper.split('Section "', 1)[1]
        self.assertIn("AddSize ${PAYLOAD_REQUIRED_KIB}", section)
        extract = self.function("ExtractPayload")
        self.assertLess(extract.index("Call CheckDirectorySpace"), extract.index('SetOutPath "$PLUGINSDIR\\payload"'))
        self.assertIn('Push "${PAYLOAD_TEMPORARY_REQUIRED_BYTES}"', extract)
        self.assertIn('Push "$PLUGINSDIR\\"', extract)
        self.assertNotIn("IfSilent", extract)
        self.assertIn("GetDiskFreeSpaceExW(w r0, *l .r2, p 0, p 0) i.r3", self.function("CheckDirectorySpace"))
        self.assertIn("System::Int64Op $1 < $0", self.function("HasRequiredSpace"))
        self.assertIn('"installer.temporary_space_unproved"', self.script)
        self.assertIn('"installer.insufficient_temporary_space"', self.script)
        for value in ("payload_uncompressed_bytes", "payload_file_count", "space_headroom_bytes_per_copy",
                      "temporary_payload_required_bytes", "target_program_required_kib", "space_check_is_reservation"):
            self.assertIn(value, self.builder)
        self.assertIn('"/DPAYLOAD_REQUIRED_BYTES=$($payloadSize.required_bytes)"', self.builder)
        self.assertIn('"/DPAYLOAD_REQUIRED_KIB=$($payloadSize.required_kib)"', self.builder)

    def test_payload_extraction_suppresses_details_and_restores_both_exit_paths(self):
        extract = self.function("ExtractPayload")
        self.assertLess(extract.index("SetDetailsPrint none"), extract.index("File /r"))
        success, failed = extract.split("payload_failed:\n", 1)
        self.assertIn("SetDetailsPrint lastused", success)
        self.assertIn("SetDetailsPrint lastused", failed)
        self.assertIn("IfErrors payload_failed", success)

    def test_dependency_display_uses_explicit_unicode_file_not_stdout_codepage(self):
        section = self.wrapper.split("installed:\n", 1)[1].split("fresh_complete:\n", 1)[0]
        self.assertIn('--installer-report "$DependencyReportPath"', section)
        self.assertIn("Call RunHelper", section)
        self.assertNotIn("ExecToLog", section)
        self.assertIn("Call PrintDependencyReport", section)
        self.assertIn('StrCmpS $0 "ready" 0 dependency_report_failed', section)
        self.assertIn('StrCmp $HelperExit "0" fresh_complete', section)
        self.assertIn('StrCpy $ResultExit "3"', section)
        report = self.function("PrintDependencyReport")
        self.assertIn("FileReadUTF16LE", report)
        self.assertIn('StrCmp $R2 "255"', report)
        self.assertIn('StrCmp $R2 "254"', report)
        self.assertIn("IntCmp $R1 524288", report)
        self.assertIn("IntCmp $R3 1024", report)
        self.assertNotIn("/OEM", self.script)
        self.assertNotIn("/MBCS", self.script)

    def test_layout_fixture_exercises_directory_size_and_extraction_without_installation(self):
        fixture = (ROOT / "tests/release/fixtures/windows-installer-layout.nsi").read_text(encoding="utf-8")
        self.assertIn("!insertmacro MUI_PAGE_DIRECTORY", fixture)
        self.assertIn("AddSize ${PAYLOAD_REQUIRED_KIB}", fixture)
        self.assertIn("SectionGetSize 0 $RequiredSize", fixture)
        self.assertIn("GetCurrentDirectoryW", fixture)
        self.assertIn('SetOutPath "$PLUGINSDIR"', fixture)
        self.assertNotIn('SetOutPath "$INSTDIR', fixture)
        for forbidden in ("nsExec::", "ExecWait", "ExecShell", "install-fresh", "installer-update"):
            self.assertNotIn(forbidden, fixture)

    def test_new_and_update_paths_are_explicit_and_do_not_fall_through(self):
        self.assertIn('StrCpy $InstallMode "fresh"', self.function(".onInit"))
        self.assertIn('"/UPDATE"', self.function(".onInit"))
        self.assertIn('StrCmp $InstallMode "update" update_existing', self.script)
        update = self.script.split("update_existing:", 1)[1]
        self.assertNotIn("install-fresh", update)
        self.assertNotIn("CopyFiles", self.script)
        self.assertNotIn("--data-root", self.script)
        self.assertNotIn("--session-id", self.script)
        self.assertNotIn("--person", self.script)

    def test_update_uses_only_the_independent_candidate_helper(self):
        for command in ("installer-preview", "installer-update"):
            self.assertIn(f'yichen-updater.exe" {command} --installation-root "$QuotedUpdateRoot"', self.script)
        update_calls = [line for line in self.wrapper.splitlines() if '--installation-root "$QuotedUpdateRoot"' in line
                        and '--candidate-root "$PLUGINSDIR\\payload"' in line]
        self.assertEqual(len(update_calls), 2)
        self.assertEqual(self.function("ExtractPayload").count('--candidate-root "$PLUGINSDIR\\payload"'), 1)
        self.assertNotIn('$UpdateRoot\\runtime', self.script)
        self.assertNotIn('$INSTDIR\\runtime', self.script)
        self.assertNotIn("/TIMEOUT", self.script)
        self.assertNotIn("TerminateProcess", self.script)
        self.assertNotIn("taskkill", self.script.lower())
        self.assertIn('StrCpy $MaintenanceRunning "1"', self.script)
        self.assertIn("EnableWindow $0 0", self.script)
        self.assertIn("Abort", self.function("GuardMaintenanceAbort"))

    def test_silent_update_requires_complete_explicit_intent(self):
        init = self.function(".onInit")
        silent = init.split("update_silent_options:", 1)[1].split("options_ready:", 1)[0]
        for variable in ("UpdateRoot", "ReceiptPath", "ResultPath"):
            self.assertIn(f'StrCmp ${variable} "" invalid_options', silent)
        self.assertNotIn('StrCmp $BackupRoot "" invalid_options', silent)
        self.assertIn('StrCmp $SilentConfirmed "1" 0 invalid_options', silent)
        for option in ("/UPDATE", "/TARGET=", "/BACKUP=", "/RECEIPT=", "/RESULT=", "/CONFIRMUPDATE"):
            self.assertIn(f'"{option}"', init)
        section = self.script.split("update_existing:", 1)[1]
        self.assertIn("Call PreparePreview", section)
        self.assertIn('StrCmp $PreviewReady "1" 0 operation_done', section)
        self.assertIn('StrCmp $UpdateConfirmed "1" 0 operation_done', section)
        self.assertNotIn("$SilentConfirmed", self.function("UpdateConfirmationPageLeave"))

    def test_long_work_runs_only_from_native_instfiles_sections(self):
        self.assertEqual(self.wrapper.count("!insertmacro MUI_PAGE_INSTFILES"), 2)
        self.assertNotIn("Banner::", self.wrapper)
        for name in ("UpdateTargetsPage", "UpdateTargetsPageLeave", "UpdateConfirmationPage",
                     "UpdateConfirmationPageLeave", "PreviewProgressPagePre", "PreviewProgressPageShow",
                     "ExecuteProgressPagePre", "ExecuteProgressPageShow", "ProgressPageLeave"):
            callback = self.function(name)
            for forbidden in ("Call ExtractPayload", "Call PreparePreview", "nsExec::", "File /r"):
                self.assertNotIn(forbidden, callback, name)
        section = self.wrapper.split('Section "', 1)[1]
        self.assertIn('StrCmp $OperationStage "preview" prepare_update_preview', section)
        self.assertIn('StrCmp $OperationStarted "1" section_return', section)
        self.assertIn('StrCpy $OperationStarted "1"', section)
        preparing = section.split("prepare_update_preview:\n", 1)[1]
        self.assertIn("Call PreparePreview", preparing)
        self.assertNotIn("installer-update", preparing)
        self.assertNotIn('StrCpy $ResultExit "0"', preparing)
        self.assertNotIn("SetErrorLevel 0", preparing)

    def test_preparation_is_single_attempt_and_failure_cannot_enter_maintenance(self):
        preparation = self.function("PreviewProgressPagePre")
        self.assertIn('StrCmp $PreviewReady "1" preview_page_skip', preparation)
        self.assertIn('StrCmp $PreviewAttempted "1" preview_page_skip', preparation)
        self.assertIn('StrCpy $PreviewInputRoot $UpdateRoot', preparation)
        self.assertLess(preparation.index('SetAutoClose true'), preparation.index('StrCmp $InstallMode'))
        target = self.function("UpdateTargetsPageLeave")
        self.assertIn('StrCmpS $UpdateRoot $PreviewInputRoot 0 changed_target', target)
        self.assertIn('StrCpy $PreviewAttempted "0"', target)
        execution = self.function("ExecuteProgressPagePre")
        self.assertIn('StrCmp $PreviewReady "1" 0 execute_page_skip', execution)
        self.assertIn('StrCmp $UpdateConfirmed "1" 0 execute_page_skip', execution)
        self.assertIn('StrCmp $OperationStarted "1" execute_page_skip', execution)
        self.assertIn('SetAutoClose true', execution)
        self.assertIn('StrCmp $MaintenanceRunning "1" 0 +2\n  Abort', self.function("ProgressPageLeave"))

    def test_progress_is_native_marquee_without_reentrant_interpreter_timers(self):
        progress = self.function("StartOperationProgress")
        self.assertIn("IntOp $0 $0 | 0x8", progress)
        self.assertIn("SendMessage $mui.InstFilesPage.ProgressBar 0x40A 1 40", progress)
        for identifier in (1, 2, 3):
            self.assertIn(f"GetDlgItem $0 $HWNDPARENT {identifier}\n  EnableWindow $0 0", progress)
        self.assertIn("Call ShowOperationStage", self.function("ExtractPayload"))
        self.assertIn("Call ShowOperationStage", self.function("PreparePreview"))
        self.assertNotIn("CreateTimer", self.wrapper)
        self.assertNotIn("CreateThread", self.wrapper)
        self.assertIn("0x40A 0 0", self.function("FinishOperationProgress"))

    def test_owned_process_wait_is_bounded_polling_without_termination_or_pipe_eof(self):
        runner = self.function("RunHelper")
        self.assertIn('StrCpy $2 "$PLUGINSDIR\\payload\\runtime\\maintenance\\yichen-updater.exe"', runner)
        self.assertIn("CreateProcessW(w r2, p $HelperCommandBuffer", runner)
        self.assertIn("lstrcpynW(p $HelperCommandBuffer, w r1", runner)
        self.assertNotIn('w "$HelperCommand"', runner)
        self.assertIn('CreateFileW(w "NUL"', runner)
        self.assertIn("InitializeProcThreadAttributeList", runner)
        self.assertIn("UpdateProcThreadAttribute", runner)
        self.assertIn("p 0x20002", runner)  # PROC_THREAD_ATTRIBUTE_HANDLE_LIST.
        self.assertIn("WaitForSingleObject(p $HelperProcess, i 200)", runner)
        self.assertLess(runner.index("helper_exited:"), runner.index("GetExitCodeProcess"))
        self.assertIn("installer.helper_already_running", runner)
        self.assertNotIn("nsExec::", self.wrapper)
        self.assertNotIn("CreatePipe", runner)
        self.assertIn("MultiByteToWideChar(i 65001", self.function("ReadHelperOutput"))
        progress = self.function("RefreshHelperProgress")
        self.assertIn('$HelperLastPhaseText', progress)
        self.assertNotIn("$ResultExit", progress)
        self.assertNotIn("$ResultOutcome", progress)

    def test_gui_fixture_has_no_active_desktop_fallback(self):
        fixture = (ROOT / "tests/release/run_windows_installer_ui_fixture.ps1").read_text(encoding="utf-8")
        self.assertIn('[switch]$RunIsolated', fixture)
        self.assertIn('if (-not $RunIsolated)', fixture)
        self.assertIn('compiled_not_runtime_verified', fixture)
        self.assertIn('CreateDesktop(', fixture)
        self.assertIn('EnumDesktopWindows', fixture)
        self.assertNotIn('SwitchDesktop', fixture)
        self.assertNotIn('EnumWindows(', fixture)
        self.assertNotIn('$info.WindowStyle', fixture)
        self.assertIn('no visible fallback is allowed', fixture)

    def test_preparation_errors_keep_the_real_stage_without_empty_transaction_fields(self):
        preview = self.function("PreparePreview")
        self.assertIn('StrCmp $PayloadReady "1" preview_payload_ready', preview)
        early = preview.split("preview_payload_ready:", 1)[0]
        self.assertIn('原安装未进入更新', early)
        self.assertIn('Return', early)
        page = self.function("ResultPage")
        for variable in ("ResultPhase", "ResultError", "ResultSession", "ResultJournal",
                         "ResultBackupCleanup", "ResultRecoveryStatus", "ResultActiveBuild"):
            self.assertIn(f'StrCmp ${variable} "" +2', page)
        self.assertIn('IfFileExists "$ResultPath" 0 +2', page)
        self.assertIn('IfFileExists "$ReceiptPath" 0 +2', page)

    def test_success_page_is_concise_and_diagnostics_are_opt_in(self):
        page = self.function("ResultPage")
        self.assertIn('"STR:完成"', page)
        self.assertIn('"诊断详情"', page)
        self.assertIn('ShowWindow $Summary 0', page)
        self.assertIn('StrCpy $ResultDetailsVisible "0"', page)
        self.assertIn('${NSD_OnClick} $ResultDetailsButton ToggleResultDetails', page)
        toggle = self.function("ToggleResultDetails")
        self.assertIn('ShowWindow $Summary 5', toggle)
        self.assertIn('ShowWindow $Summary 0', toggle)
        result = self.function("ReadUpdateResult")
        self.assertIn('StrCpy $ResultTitle "更新成功"', result)
        self.assertIn('StrCpy $ResultText "已保留原有数据。"', result)
        self.assertIn('StrCpy $ResultTitle "安装成功"', self.wrapper)

    def test_interactive_backup_is_helper_owned_without_a_directory_picker(self):
        self.assertNotIn("BackupInput", self.wrapper)
        self.assertNotIn("BrowseBackupRoot", self.wrapper)
        self.assertNotIn("独立备份", self.function("UpdateTargetsPage"))
        preview = self.function("PreparePreview")
        self.assertIn('StrCmp $BackupRoot "" preview_backup_ready', preview)
        self.assertIn('StrCmpS $PreviewBackupMode "installation_temporary" 0 preview_invalid', preview)
        self.assertIn('$PLUGINSDIR\\installer-preview-', preview)
        self.assertIn('$PLUGINSDIR\\installer-result-', preview)
        self.assertNotIn('CreateDirectory "$UpdateRoot', self.wrapper)
        self.assertNotIn(".yu", self.wrapper)

    def test_automatic_cleanup_and_recovery_are_fail_closed_result_fields(self):
        result = self.function("ReadUpdateResult")
        for field in ("backup_cleanup", "recovery_status", "application_started", "retained_result_path"):
            self.assertIn(f'"result" "{field}"', result)
        committed = result.split("result_committed:\n", 1)[1].split("result_committed_warning:\n", 1)[0]
        self.assertIn('StrCmpS $ResultBackupCleanup "cleaned" 0 result_done', committed)
        self.assertIn('StrCmpS $ResultRecoveryStatus "committed" 0 result_done', committed)
        self.assertIn('StrCmpS $ResultApplicationStarted "true" 0 result_done', committed)
        self.assertIn('StrCmpS $ResultError "maintenance.committed_launch_failed" 0 result_done', result)
        self.assertIn('StrCmpS $ResultRecoveryStatus "rolled_back" 0 result_done', result)
        fixture = (ROOT / "tests/release/fixtures/windows-installer-contract.nsi").read_text(encoding="utf-8")
        for case in ("automatic_cleaned", "automatic_missing_cleanup", "automatic_still_retained",
                     "automatic_cleanup_failed", "automatic_launch_failed", "automatic_pending_failed",
                     "automatic_rollback", "automatic_rollback_unproved", "automatic_recovery_incomplete",
                     "automatic_bad_cleanup", "automatic_rejected"):
            self.assertIn(f"!insertmacro ResultFixture {case} ", fixture)

    def test_preview_is_bound_to_the_sealed_candidate_and_displays_derived_data(self):
        preview = self.function("PreparePreview")
        self.assertIn('"preview" "ready"', preview)
        self.assertIn('StrCmpS $0 "whole_release_program_only" 0 preview_invalid', preview)
        self.assertIn('StrCmpS $CandidateBuild "${PAYLOAD_BUILD_ID}" 0 preview_invalid', preview)
        self.assertIn('"preview" "data_root"', preview)
        self.assertIn('"preview" "installation_layout"', preview)
        self.assertIn('StrCmpS $PreviewLayout "managed_activation" preview_layout_valid', preview)
        self.assertIn('StrCmpS $PreviewLayout "flat_default_data" 0 preview_invalid', preview)
        self.assertIn('$PLUGINSDIR\\preview-$PreviewNumber.ini', preview)
        self.assertIn('$PLUGINSDIR\\result-$PreviewNumber.ini', preview)
        self.assertIn("${ES_READONLY}", self.function("UpdateConfirmationPage"))
        self.assertIn("$DataRoot", self.function("UpdateConfirmationPage"))
        self.assertIn("$PreviewLayout", self.function("UpdateConfirmationPage"))
        self.assertIn("${NSD_CreateCheckbox}", self.function("UpdateConfirmationPage"))
        self.assertIn("Abort", self.function("UpdateConfirmationPageLeave"))
        self.assertNotIn("WriteINIStr", self.script)

    def test_committed_result_requires_phase_active_build_session_and_exit(self):
        result = self.function("ReadUpdateResult")
        prefix, committed = result.split("result_committed:\n", 1)
        self.assertIn('StrCpy $ResultExit "30"', prefix)
        self.assertIn('"result" "schema_version"', prefix)
        self.assertIn('StrCmpS $0 $CandidateBuild 0 result_done', prefix)
        self.assertIn('StrCmpS $0 $CurrentBuild 0 result_done', prefix)
        committed = committed.split("result_committed_warning:\n", 1)[0]
        self.assertIn('StrCmpS $ResultPhase "activated_without_data_migration" 0 result_done', committed)
        self.assertIn('StrCmpS $ResultActiveBuild $CandidateBuild 0 result_done', committed)
        self.assertIn('StrCmp $ResultJournal "" result_done', committed)
        self.assertIn("Push $ResultSession", committed)
        self.assertIn("Call IsDigest", committed)
        self.assertIn('StrCmpS $HelperExit "0" 0 result_done', committed)
        self.assertIn('StrCmp $ResultError "" 0 result_done', committed)
        self.assertIn('StrCpy $ResultExit "0"', committed)

    def test_warning_and_rollback_are_not_plain_success(self):
        result = self.function("ReadUpdateResult")
        warning = result.split("result_committed_warning:\n", 1)[1].split("result_rolled_back:\n", 1)[0]
        rollback = result.split("result_rolled_back:\n", 1)[1].split("result_blocked:\n", 1)[0]
        self.assertIn('StrCmpS $HelperExit "10" 0 result_done', warning)
        self.assertIn('StrCpy $ResultExit "10"', warning)
        self.assertIn('StrCmpS $HelperExit "20" 0 result_done', rollback)
        self.assertIn('StrCmpS $ResultPhase "rolled_back" 0 result_done', rollback)
        self.assertIn('StrCmpS $ResultActiveBuild $CurrentBuild 0 result_done', rollback)
        self.assertIn('StrCpy $ResultExit "20"', rollback)
        for branch in (warning, rollback):
            self.assertNotIn('StrCpy $ResultExit "0"', branch)
        self.assertNotIn("rollback ", self.script)

    def test_transport_rejects_quotes_newlines_and_silent_command_truncation(self):
        path_check = self.function("IsTransportPath")
        for character in (r'$\"', r'$\r', r'$\n'):
            self.assertIn(character, path_check)
        bound = self.function("IsBoundedCommand")
        self.assertIn("StrLen $R0 $HelperCommand", bound)
        self.assertIn("${NSIS_MAX_STRLEN} - 1", bound)
        self.assertIn("command_invalid command_valid command_invalid", bound)
        self.assertEqual(self.script.count("Call IsBoundedCommand"), 6)
        extract = self.function("ExtractPayload")
        self.assertLess(extract.index("prepare-installer-program"), extract.index("Call IsBoundedCommand"))
        self.assertEqual(extract.count("Call IsBoundedCommand"), 2)

    def test_windows_argv_quotes_preserve_directory_trailing_backslashes(self):
        quote = self.function("QuoteWindowsPath")
        self.assertIn("StrLen $R1 $R0", quote)
        self.assertIn('StrCmp $R1 "0" quote_path_done', quote)
        self.assertIn('StrCmpS $R2 "\\" 0 quote_path_done', quote)
        self.assertIn('StrCpy $R3 "$R3\\"', quote)
        self.assertIn('Push "$R0$R3"', quote)
        for value in ("UpdateRoot", "BackupRoot", "ReceiptPath", "ResultPath", "InstallDir"):
            source = "INSTDIR" if value == "InstallDir" else value
            self.assertIn(f"!insertmacro QuoteTransportPath ${source} $Quoted{value}", self.script)
        self.assertNotIn('StrCpy $R0 "$R0\\."', self.script)

    def test_synthetic_runtime_fixture_shares_production_contract_without_payload(self):
        fixture = (ROOT / "tests/release/fixtures/windows-installer-contract.nsi").read_text(encoding="utf-8")
        self.assertIn('!include "${__FILEDIR__}\\windows-test-installer-contract.nsh"', self.wrapper)
        self.assertIn('!include "${CONTRACT_INCLUDE}"', fixture)
        self.assertIn("shell32::CommandLineToArgvW", fixture)
        self.assertIn("drive_root", fixture)
        self.assertIn("trailing_backslash", fixture)
        for forbidden in ("File /r", "nsExec::", "ExecWait", "ExecShell", "install-fresh", "installer-update"):
            self.assertNotIn(forbidden, fixture)
        for case in ("committed", "committed_warning", "rolled_back", "blocked", "uncertain", "bad_session", "wrong_active", "wrong_exit"):
            self.assertIn(f"!insertmacro ResultFixture {case} ", fixture)

    def test_no_application_or_dependency_install_is_started(self):
        self.assertNotIn("ExecShell", self.script)
        self.assertNotIn("ExecWait", self.script)
        self.assertNotIn("inetc::", self.script)
        self.assertNotIn("RMDir", self.script)
        self.assertIn('check-dependencies "$QuotedInstallDir" ${FRESH_DEPENDENCY_PROFILE}', self.script)
        self.assertIn('!define FRESH_DEPENDENCY_PROFILE core_only', self.script)
        self.assertIn('!define FRESH_DEPENDENCY_PROFILE cpu', self.script)

    def test_builder_requires_new_output_and_sealed_normal_auth_source(self):
        self.assertIn("Invoke-PackagingProcess 'candidate-verify' $helper @('verify', $candidate)", self.builder)
        self.assertIn("$manifest.schema_version -ne 2", self.builder)
        self.assertIn("$manifest.temporary_auth_bypass_capable", self.builder)
        self.assertIn("Test-Path -LiteralPath $output", self.builder)
        self.assertIn("ReparsePoint", self.builder)
        self.assertIn("compiled_not_runtime_accepted", self.builder)
        self.assertIn("Invoke-PackagingProcess 'installer-interface' $helper @('installer-interface')", self.builder)
        self.assertIn("$interface.schema_version -ne 1", self.builder)
        self.assertIn("$interface.scope -ne 'whole_release_program_only'", self.builder)
        self.assertIn("$interface.PSObject.Properties.Name -notcontains 'dependency_report_utf16le'", self.builder)
        self.assertIn("$interface.dependency_report_utf16le -isnot [bool]", self.builder)
        self.assertIn('"/DPAYLOAD_BUILD_ID=$($manifest.build_id)"', self.builder)
        self.assertIn('"$version" -cne \'v3.13\'', self.builder)
        self.assertLess(self.builder.index("Invoke-PackagingProcess 'installer-interface'"),
                        self.builder.index("Invoke-PackagingProcess 'nsis-compile'"))
        self.assertIn("update_committed_warning = 10", self.builder)
        self.assertIn("update_rolled_back = 20", self.builder)
        self.assertIn("update_uncertain = 30", self.builder)
        self.assertIn("update_existing_flat_default_installation = -not $freshOnly", self.builder)
        self.assertIn("update_unmapped_external_data = $false", self.builder)

    def test_catalog_is_generated_before_seal(self):
        builder = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(encoding="utf-8")
        self.assertLess(builder.index('"generate-dependency-catalog.py"'), builder.index("& $maintenanceExecutable seal"))

    def test_candidate_build_and_verification_share_explicit_v2_selection(self):
        for name, suffix in (("build", ""), ("verify", " --check")):
            script = (ROOT / f"tools/release/{name}-windows-test-candidate.ps1").read_text(encoding="utf-8")
            self.assertIn("[ValidateSet('1', '2')][string]$DependencyCatalogSchemaVersion = $(if ($PackageProfile -eq 'internal') { '2' } else { '1' })", script)
            self.assertIn('"generate-dependency-catalog.py") --resource-root $candidateRoot '
                          f'--schema-version $DependencyCatalogSchemaVersion{suffix}\n', script)
            self.assertLess(script.index("Dependency catalog v2 requires a sealed normal-auth candidate."),
                            script.index("$projectRoot ="))
        self.assertIn("[ValidateSet('1', '2')][string]$DependencyCatalogSchemaVersion = $(if ($PackageProfile -eq 'internal') { '2' } else { '1' })", self.builder)
        self.assertLess(self.builder.index("Invoke-PackagingProcess 'candidate-verify'"),
                        self.builder.index("Invoke-PackagingProcess 'catalog-v2-verify'"))
        self.assertLess(self.builder.index("Invoke-PackagingProcess 'catalog-v2-layout'"),
                        self.builder.index("Invoke-PackagingProcess 'nsis-compile'"))


@unittest.skipUnless(shutil.which("pwsh"), "PowerShell 7 is required to exercise the release recipe guards")
class InstallerCatalogRecipeTests(unittest.TestCase):
    def test_candidate_entry_rejects_unknown_catalog_version_before_running(self):
        for name in ("build", "verify"):
            script = ROOT / f"tools/release/{name}-windows-test-candidate.ps1"
            result = subprocess.run([shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-File", str(script),
                                     "-PackageProfile", "official", "-DependencyCatalogSchemaVersion", "3"],
                                    text=True, encoding="utf-8", capture_output=True, check=False)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("DependencyCatalogSchemaVersion", result.stderr)
            self.assertNotIn("The pinned media runtime is internal-development-only", result.stderr)

    def test_whole_archive_and_cpu_companion_are_mutually_exclusive(self):
        command = r"""
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$ast = [Management.Automation.Language.Parser]::ParseFile($env:YICHEN_INSTALLER_BUILDER, [ref]$null, [ref]$null)
$archiveGuard = $ast.Find({ param($node)
    $node -is [Management.Automation.Language.IfStatementAst] -and $node.Extent.Text.Contains('cannot use the legacy CPU companion')
}, $true)
$rootGuard = $ast.Find({ param($node)
    $node -is [Management.Automation.Language.IfStatementAst] -and $node.Extent.Text.Contains('Specify ProgramArchiveRoot for v2 only')
}, $true)
$legacyGuard = $ast.Find({ param($node)
    $node -is [Management.Automation.Language.IfStatementAst] -and $node.Extent.Text.Contains('CPU companion requires explicit internal profile')
}, $true)
$archive = [scriptblock]::Create($archiveGuard.Extent.Text)
$root = [scriptblock]::Create($rootGuard.Extent.Text)
$preflight = [scriptblock]::Create($legacyGuard.Extent.Text)
function Test-Recipe([string]$DependencyCatalogSchemaVersion, [bool]$CpuDataCompanion, [string]$PackageProfile,
    [string]$ProgramArchiveRoot, [string]$expectedError) {
    $programArchive = $DependencyCatalogSchemaVersion -eq '2'
    $SoVitsNativeAssetsLocalOnly = $true
    $message = ''
    try { . $archive; . $root; . $preflight } catch { $message = $_.Exception.Message }
    if (-not $message.StartsWith($expectedError) -or ([bool]$expectedError -ne [bool]$message)) {
        throw "Wrong recipe result: $DependencyCatalogSchemaVersion / $CpuDataCompanion / $ProgramArchiveRoot ($message)"
    }
}
Test-Recipe '1' $false 'internal' '' 'CPU companion requires explicit internal profile'
Test-Recipe '1' $true  'internal' '' ''
Test-Recipe '1' $true  'internal' 'archive' 'Specify ProgramArchiveRoot for v2 only'
Test-Recipe '2' $true  'internal' 'archive' 'The v2 whole-program archive cannot use'
Test-Recipe '2' $false 'internal' '' 'Specify ProgramArchiveRoot for v2 only'
Test-Recipe '2' $false 'internal' 'archive' ''
"""
        result = subprocess.run([shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-Command", command],
                                env={**os.environ, "YICHEN_INSTALLER_BUILDER": str(ROOT / "tools/release/build-windows-test-installer.ps1")},
                                text=True, encoding="utf-8", capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_internal_candidate_default_is_v2_and_explicit_v1_reaches_legacy_version_gate(self):
        command = [shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-File",
                   str(ROOT / "tools/release/build-windows-test-candidate.ps1"), "-PackageProfile", "internal",
                   "-ReleaseVersion", "not-a-version"]
        for args, expected in [([], "explicit native SoVITS program and bundled model sources"),
                               (["-DependencyCatalogSchemaVersion", "1"], "valid explicit product release version")]:
            result = subprocess.run([*command, *args], cwd=ROOT, text=True, encoding="utf-8", capture_output=True, check=False)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(expected, result.stderr.replace("\x1b[0m", ""))


@unittest.skipUnless(shutil.which("pwsh"), "PowerShell 7 is required for the actual builder size function")
class InstallerPayloadSizeTests(unittest.TestCase):
    def test_actual_builder_guard_rejects_missing_report_capability(self):
        command = r"""
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$ast = [Management.Automation.Language.Parser]::ParseFile($env:YICHEN_INSTALLER_BUILDER, [ref]$null, [ref]$null)
$guard = $ast.Find({ param($node)
    $node -is [Management.Automation.Language.IfStatementAst] -and $node.Extent.Text.Contains('dependency_report_utf16le')
}, $true)
if (-not $guard) { throw 'Missing production installer capability guard.' }
$check = [scriptblock]::Create($guard.Extent.Text)
$manifest = [pscustomobject]@{ build_id = ('a' * 64) }
$valid = @{
    schema_version = 1
    scope = 'whole_release_program_only'
    commands = @('installer-preview', 'installer-update')
    dependency_report_utf16le = $true
    automatic_installation_backup_v1 = $true
    installer_cleanup_recovery_result_v1 = $true
    installer_stage_progress_v1 = $true
}
foreach ($capability in @('dependency_report_utf16le', 'automatic_installation_backup_v1', 'installer_cleanup_recovery_result_v1', 'installer_stage_progress_v1')) {
    foreach ($case in @('missing', 'null', 'false', 'number', 'string')) {
        $interface = [pscustomobject]($valid.Clone())
        switch ($case) {
            'missing' { $interface.PSObject.Properties.Remove($capability) }
            'null' { $interface.PSObject.Properties[$capability].Value = $null }
            'false' { $interface.PSObject.Properties[$capability].Value = $false }
            'number' { $interface.PSObject.Properties[$capability].Value = 1 }
            'string' { $interface.PSObject.Properties[$capability].Value = 'true' }
        }
        $rejected = $false
        try { . $check } catch {
            if ($_.Exception.Message -ne 'Installer helper interface or sealed build binding is unsupported.') { throw }
            $rejected = $true
        }
        if (-not $rejected) { throw "Invalid capability was accepted: $capability / $case" }
    }
}
$interface = [pscustomobject]($valid.Clone())
. $check
"""
        result = subprocess.run([shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-Command", command],
                                env={**os.environ, "YICHEN_INSTALLER_BUILDER": str(ROOT / "tools/release/build-windows-test-installer.ps1")},
                                text=True, encoding="utf-8", capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)

    def measure(self, root):
        command = r"""
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$OutputEncoding = [Console]::OutputEncoding
Set-StrictMode -Version Latest
$ast = [Management.Automation.Language.Parser]::ParseFile($env:YICHEN_INSTALLER_BUILDER, [ref]$null, [ref]$null)
$function = $ast.Find({ param($node)
    $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Get-InstallerPayloadSize'
}, $false)
if (-not $function) { throw 'Missing production payload size function.' }
. ([scriptblock]::Create($function.Extent.Text))
Get-InstallerPayloadSize $env:YICHEN_INSTALLER_PAYLOAD_FIXTURE | ConvertTo-Json -Compress
"""
        return subprocess.run([shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-Command", command],
                              env={**os.environ,
                                   "YICHEN_INSTALLER_BUILDER": str(ROOT / "tools/release/build-windows-test-installer.ps1"),
                                   "YICHEN_INSTALLER_PAYLOAD_FIXTURE": str(root)},
                              text=True, encoding="utf-8", capture_output=True, check=False)

    def test_actual_function_counts_manifest_hidden_nested_and_zero_byte_files(self):
        with tempfile.TemporaryDirectory(prefix="yichen-installer-size-") as temporary:
            root = Path(temporary)
            (root / "runtime").mkdir()
            files = {"runtime/program.bin": b"a" * 1024, "runtime/empty.bin": b"",
                     "yichen-release-manifest.json": b"manifest-not-just-program-files",
                     "SHA256SUMS.txt": b"checksums", ".hidden-payload": b"h"}
            for name, content in files.items():
                (root / name).write_bytes(content)
            if os.name == "nt":
                import ctypes
                self.assertTrue(ctypes.windll.kernel32.SetFileAttributesW(str(root / ".hidden-payload"), 2))
            result = self.measure(root)
            self.assertEqual(result.returncode, 0, result.stderr)
            size = json.loads(result.stdout)
            expected = sum(map(len, files.values()))
            self.assertEqual(size["bytes"], expected)
            self.assertEqual(size["files"], len(files))
            self.assertEqual(size["kib"], (expected + 1023) // 1024)
            self.assertEqual(size["headroom_bytes"], 64 * 1024 * 1024)
            self.assertEqual(size["required_bytes"], expected + 64 * 1024 * 1024)
            self.assertEqual(size["required_kib"], (expected + 1023) // 1024 + 65536)

    def test_actual_function_rejects_an_empty_payload(self):
        with tempfile.TemporaryDirectory(prefix="yichen-installer-empty-") as temporary:
            result = self.measure(temporary)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Installer payload must not be empty", result.stderr)

    def test_actual_function_does_not_round_an_exact_kib_up(self):
        with tempfile.TemporaryDirectory(prefix="yichen-installer-exact-") as temporary:
            (Path(temporary) / "program.bin").write_bytes(b"x" * 1024)
            result = self.measure(temporary)
            self.assertEqual(result.returncode, 0, result.stderr)
            size = json.loads(result.stdout)
            self.assertEqual(size["kib"], 1)
            self.assertEqual(size["required_kib"], 65537)

    @unittest.skipUnless(os.name == "nt", "Windows reparse-point boundary")
    def test_actual_function_rejects_a_reparse_member_without_traversing_it(self):
        with tempfile.TemporaryDirectory(prefix="yichen-installer-reparse-") as temporary:
            root = Path(temporary)
            (root / "real").mkdir()
            (root / "real/program.bin").write_bytes(b"program")
            junction = subprocess.run([shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-Command",
                "$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); "
                "$OutputEncoding=[Console]::OutputEncoding; New-Item -ItemType Junction -Path "
                "(Join-Path $env:YICHEN_INSTALLER_REPARSE_FIXTURE 'linked') -Target "
                "(Join-Path $env:YICHEN_INSTALLER_REPARSE_FIXTURE 'real') | Out-Null"],
                env={**os.environ, "YICHEN_INSTALLER_REPARSE_FIXTURE": str(root)},
                text=True, encoding="utf-8", capture_output=True, check=False)
            self.assertEqual(junction.returncode, 0, junction.stderr)
            result = self.measure(root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Installer payload must not contain reparse points", result.stderr)


if __name__ == "__main__":
    unittest.main()
