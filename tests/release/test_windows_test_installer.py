"""Static boundaries of the NSIS wrapper, complementing native install tests."""
from pathlib import Path
import json
import os
import re
import runpy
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

    def test_platform_gate_precedes_every_installer_mode_and_is_source_bound(self):
        self.assertTrue(self.function(".onInit").startswith(
            '!if ${PAYLOAD_REQUIRES_WINDOWS_11} != 0\n  Call RequireWindows11X64\n!endif\n'
        ))
        self.assertIn('!if ${PAYLOAD_REQUIRES_WINDOWS_11} != 0\n!include "${__FILEDIR__}\\windows-test-installer-platform.nsh"\n!endif',
                      self.wrapper)
        self.assertIn('!define PAYLOAD_REQUIRES_WINDOWS_11 1', self.wrapper)
        selection = runpy.run_path(str(ROOT / "tools/release/release_source_inputs.py"))
        self.assertTrue(selection["selected"]("tools/release/windows-test-installer-platform.nsh"))

    def test_platform_gate_does_not_extract_plugins_or_write_before_rejection(self):
        platform = (ROOT / "tools/release/windows-test-installer-platform.nsh").read_text(encoding="utf-8")
        self.assertNotIn("ReadEnvStr", platform)
        self.assertNotIn("ProductName", platform)
        commands = {line.split()[0] for line in platform.splitlines() if line.startswith("  ") and not line.lstrip().startswith(";")}
        self.assertEqual(commands, {
            "GetWinVer", "ReadRegStr", "Push", "Call", "StrCmpS", "IntCmp", "IntOp", "Pop",
            "Return", "IfSilent", "MessageBox", "SetErrorLevel", "Quit",
        })
        self.assertEqual(re.findall(r"^  Call (\S+)", platform, re.M), ["ReadSetupHostIdentity"])
        self.assertIn('IfSilent unsupported_exit\n  MessageBox MB_OK|MB_ICONSTOP "易辰 ${PAYLOAD_VERSION} 仅支持 Windows 11（x64）', platform)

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
        self.assertLess(section.index("Call ProbeFreshTargetExists"), section.index("Call PrepareArchiveBootstrap"))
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

    def test_payload_space_is_reported_and_checked_before_any_extraction(self):
        section = self.wrapper.split('Section "', 1)[1]
        self.assertIn("AddSize ${PAYLOAD_REQUIRED_KIB}", section)
        extract = self.function("ExtractPayload")
        self.assertLess(extract.index("Call CheckTemporaryPayloadSpace"), extract.index('SetOutPath "$PLUGINSDIR\\payload"'))
        bootstrap = self.function("PrepareArchiveBootstrap")
        self.assertLess(bootstrap.index("Call CheckTemporaryPayloadSpace"), bootstrap.index("File /oname="))
        space = self.function("CheckTemporaryPayloadSpace")
        self.assertIn('StrCpy $5 "${PAYLOAD_TEMPORARY_REQUIRED_BYTES}"', space)
        self.assertIn("Push $5", space)
        self.assertIn('Push "$PLUGINSDIR\\"', space)
        self.assertNotIn("IfSilent", space)
        self.assertIn("GetDiskFreeSpaceExW(w r0, *l .r2, p 0, p 0) i.r3", self.function("CheckDirectorySpace"))
        self.assertIn("System::Int64Op $1 < $0", self.function("HasRequiredSpace"))
        self.assertIn('"installer.temporary_space_unproved"', self.script)
        self.assertIn('"installer.insufficient_temporary_space"', self.script)
        for value in ("payload_uncompressed_bytes", "payload_file_count", "space_headroom_bytes_per_copy",
                      "temporary_payload_required_bytes", "target_program_required_kib", "space_check_is_reservation"):
            self.assertIn(value, self.builder)
        self.assertIn('"/DPAYLOAD_REQUIRED_BYTES=$($payloadSize.required_bytes)"', self.builder)
        self.assertIn('"/DPAYLOAD_REQUIRED_KIB=$($payloadSize.required_kib)"', self.builder)

    def test_archive_fresh_extracts_once_in_native_target_stage_without_full_temp_tree(self):
        section = self.wrapper.split('Section "', 1)[1]
        flow = section.split("prepare_operation_payload:\n", 1)[1].split("installed:\n", 1)[0]
        self.assertLess(flow.index('StrCmpS $InstallMode "fresh" fresh_archive_source'), flow.index("Call ExtractPayload"))
        fast = flow.split("fresh_archive_source:\n", 1)[1].split("!else\n", 1)[0]
        self.assertIn("Call PrepareArchiveBootstrap", fast)
        self.assertNotIn("Call ExtractPayload", fast)
        self.assertIn(r'"$PLUGINSDIR\yichen-updater.exe" install-fresh --staging-root "$PLUGINSDIR"', fast)
        self.assertIn('--asset-root "$QuotedArchiveAssetRoot"', fast)
        self.assertIn('--descriptor-sha256 "${PAYLOAD_PROGRAM_DESCRIPTOR_SHA256}"', fast)
        self.assertIn('--target-root "$QuotedInstallDir" --installer-progress', fast)
        self.assertNotIn("--source-root", fast)
        installed = section.split("installed:\n", 1)[1].split("dependency_report_failed:\n", 1)[0]
        self.assertIn(r'"$PLUGINSDIR\yichen-updater.exe" check-dependencies', installed)
        self.assertIn("$temporaryBytes = $assemblyBytes + $payloadSize.headroom_bytes + (2L * $helperBytes)", self.builder)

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

    def test_fresh_result_reports_installation_not_live_window_state(self):
        result = self.wrapper.split("fresh_complete:\n", 1)[1].split("Goto operation_done", 1)[0]
        self.assertIn('StrCpy $ResultText "程序已安装完成。"', result)
        self.assertNotIn("启动", result)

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
        self.assertEqual(len(update_calls), 3)
        self.assertEqual(self.function("ExtractPayload").count('--candidate-root "$PLUGINSDIR\\payload"'), 1)
        self.assertNotIn('$UpdateRoot\\runtime', self.script)
        self.assertNotIn('$INSTDIR\\runtime', self.script)
        self.assertNotIn("/TIMEOUT", self.script)
        self.assertNotIn("TerminateProcess", self.script)
        self.assertNotIn("taskkill", self.script.lower())
        self.assertIn('StrCpy $MaintenanceRunning "1"', self.script)
        self.assertIn("EnableWindow $0 0", self.script)
        self.assertIn("Abort", self.function("GuardMaintenanceAbort"))

    def test_archive_update_reopens_archive_with_embedded_helper_instead_of_trusting_preview_tree(self):
        extract = self.function("ExtractPayload")
        self.assertIn('--preview-metadata-only', extract)
        self.assertIn("!insertmacro AppendInstallerArchiveFlags", self.function("PreparePreview"))
        builder = self.function("BuildUpdateCommand")
        archive = builder.split("update_full_tree_source:\n", 1)[0]
        self.assertIn(r'"$PLUGINSDIR\yichen-updater.exe" installer-update', archive)
        self.assertIn(r'StrCpy $HelperExecutable "$PLUGINSDIR\yichen-updater.exe"', archive)
        self.assertIn("!insertmacro AppendInstallerArchiveFlags\n  Goto update_source_ready", archive)
        update = self.wrapper.split("update_confirm_check:\n", 1)[1].split("operation_done:\n", 1)[0]
        self.assertLess(update.index("Call BuildUpdateCommand"), update.index("Call IsBoundedCommand"))
        self.assertLess(update.index("Call IsBoundedCommand"), update.index("Call RunHelper"))
        macro = self.wrapper.split("!macro AppendInstallerArchiveFlags\n", 1)[1].split("!macroend", 1)[0]
        self.assertIn('--archive-staging-root "$PLUGINSDIR"', macro)
        self.assertIn('--archive-asset-root "$QuotedArchiveAssetRoot"', macro)
        self.assertIn('--archive-descriptor-sha256 "${PAYLOAD_PROGRAM_DESCRIPTOR_SHA256}"', macro)

    def test_explicit_external_backup_selects_verified_full_tree_not_a_trust_failure_fallback(self):
        extract = self.function("ExtractPayload")
        check = extract.index('StrCmp $BackupRoot "" 0 program_prepare_command_ready')
        self.assertLess(check, extract.index("--preview-metadata-only"))
        self.assertLess(check, extract.index("Call RunHelper"))
        preview = self.function("PreparePreview")
        self.assertIn('StrCmp $BackupRoot "" 0 preview_external_source\n  !insertmacro AppendInstallerArchiveFlags', preview)
        builder = self.function("BuildUpdateCommand")
        self.assertIn('StrCmp $BackupRoot "" 0 update_full_tree_source', builder)
        full_tree = builder.split("update_full_tree_source:\n", 1)[1]
        self.assertIn('StrCpy $HelperExecutable ""', full_tree)
        self.assertIn(r'"$PLUGINSDIR\payload\runtime\maintenance\yichen-updater.exe" installer-update', full_tree)
        self.assertNotIn("AppendInstallerArchiveFlags", full_tree)
        self.assertIn('StrCmp $BackupRoot "" update_backup_ready', full_tree)
        self.assertIn('--backup-root "$QuotedBackupRoot"', full_tree)
        self.assertIn('StrCpy $5 "${PAYLOAD_EXTERNAL_UPDATE_TEMPORARY_REQUIRED_BYTES}"',
                      self.function("CheckTemporaryPayloadSpace"))
        self.assertIn("$externalUpdateTemporaryBytes = $payloadSize.required_bytes + $assemblyBytes + $helperBytes + $descriptorBytes", self.builder)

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

    def test_rehearsal_locks_mode_target_and_both_helper_calls_without_supplying_consent(self):
        init = self.function(".onInit")
        bound = init.split('StrCmpS $R1 "BOUND"', 1)[1].split("standard_update_option:", 1)[0]
        self.assertIn("IfSilent invalid_options", bound)
        self.assertIn('StrCpy $BoundUpdateRoot $UpdateRoot', init)
        self.assertIn('DiagnosticEvent "update_scope_bound" "passed"', init)
        for page in ("ModePage", "ModePageLeave"):
            self.assertIn('StrCmp $BoundUpdateRoot "" +2', self.function(page))
        self.assertIn("EnableWindow $TargetInput 0", self.function("UpdateTargetsPage"))
        self.assertIn('StrCmp $BoundUpdateRoot "" +2', self.function("BrowseUpdateRoot"))
        self.assertIn("StrCmpS $UpdateRoot $BoundUpdateRoot", self.function("UpdateTargetsPageLeave"))
        for helper in ("PreparePreview", "BuildUpdateCommand"):
            self.assertIn('--bound-installation "$QuotedBoundUpdateRoot"', self.function(helper))
        self.assertIn("StrCmpS $UpdateRoot $BoundUpdateRoot 0 update_transport_failed", self.wrapper)
        self.assertEqual(len(re.findall(r"^  StrCpy \$BoundUpdateRoot ", self.wrapper, re.M)), 3)

    def test_silent_scope_confirmation_cannot_replace_a_prior_backup(self):
        section = self.wrapper.split("update_existing:\n", 1)[1]
        silent = section.split("update_confirm_check:\n", 1)[0]
        check = silent.index('StrCmpS $PreviewRetentionRequired "0" 0 update_retention_unconfirmed')
        self.assertLess(silent.index("Call PreparePreview"), check)
        self.assertLess(check, silent.index('StrCpy $UpdateConfirmed "1"'))
        self.assertNotIn("$ConfirmedRetentionDigest", silent)
        self.assertNotIn("$ConfirmedP17WaiverDigest", silent)
        blocked = section.split("update_retention_unconfirmed:\n", 1)[1].split("operation_done:\n", 1)[0]
        self.assertIn('StrCpy $ResultExit "2"', blocked)
        self.assertIn("installer.retention_interactive_required", blocked)
        self.assertNotIn("Call RunHelper", blocked)
        self.assertNotIn("/REPLACERETAINEDBACKUP", self.wrapper.upper())

    def test_prior_backup_replacement_is_bound_to_separate_default_no_review(self):
        page = self.function("UpdateConfirmationPage")
        for field in ("Version", "Build", "Path", "Slot"):
            self.assertIn(f"$PreviewRetention{field}", page)
        self.assertNotIn("$PreviewRetentionDigest", page)
        log = "\n".join(line for line in self.wrapper.splitlines() if "DetailPrint" in line or "DiagnosticEvent" in line)
        for field in ("$ConfirmedRetentionDigest", "$PreviewRetentionPath", "$PreviewRetentionSlot"):
            self.assertNotIn(field, log)
        leave = self.function("UpdateConfirmationPageLeave")
        declined = leave.split("retention_declined:\n", 1)[1].split("retention_confirmed:\n", 1)[0]
        self.assertIn("MB_YESNOCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2", leave)
        self.assertIn("/SD IDCANCEL IDYES retention_confirmed", leave)
        self.assertIn("No or Cancel leaves the installation and backups unchanged", leave)
        self.assertIn("${NSD_Uncheck} $ConfirmInput", declined)
        self.assertIn("Abort", declined)
        approval = 'StrCpy $ConfirmedRetentionDigest $PreviewRetentionDigest'
        self.assertEqual(self.wrapper.count(approval), 1)
        self.assertIn(approval, leave.split("retention_apply_approved:\n", 1)[1])
        for function in ("UpdateTargetsPageLeave", "PreparePreview", "UpdateConfirmationPage", "UpdateConfirmationPageLeave"):
            self.assertIn("Call ClearUpdateApproval", self.function(function))
        self.assertIn('StrCpy $ConfirmedRetentionDigest ""', self.function("ClearUpdateApproval"))
        section = self.wrapper.split("update_existing:\n", 1)[1]
        self.assertIn('!define INSTALLER_REPLACE_RETAINED_BACKUP_ARG " --replace-retained-backup "', self.contract)
        append = section.index('StrCpy $HelperCommand \'$HelperCommand${INSTALLER_REPLACE_RETAINED_BACKUP_ARG}$ConfirmedRetentionDigest\'')
        self.assertLess(section.index("Call BuildUpdateCommand"), append)
        self.assertLess(section.index('StrCmpS $ConfirmedRetentionDigest $PreviewRetentionDigest 0 update_retention_unconfirmed'), append)
        self.assertLess(append, section.index("Call IsBoundedCommand"))
        self.assertLess(append, section.index("Call RunHelper"))
        self.assertEqual(self.script.count("--replace-retained-backup"), 1)

    def test_p17_recovery_waiver_requires_a_second_affirmative_click(self):
        offer = self.function("ReadRetentionOffer")
        risk = offer.split('"preview" "retention_removes_p17_recovery"', 1)[1].split("retention_risk_valid:\n", 1)[0]
        self.assertIn('StrCmpS $PreviewP17RecoveryRisk "1" 0 retention_offer_invalid', risk)
        self.assertIn('StrCmpS $PreviewRetentionRequired "1" 0 retention_offer_invalid', risk)
        leave = self.function("UpdateConfirmationPageLeave")
        extra = leave.split("retention_confirmed:\n", 1)[1].split("retention_p17_confirmed:\n", 1)[0]
        self.assertIn('StrCmpS $PreviewP17RecoveryRisk "0" retention_apply_approved', extra)
        self.assertIn("MB_YESNOCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2", extra)
        self.assertIn("/SD IDCANCEL IDYES retention_p17_confirmed", extra)
        self.assertIn("Goto retention_declined", extra)
        self.assertIn("verified my old memories and data are readable", extra)
        self.assertIn("rollback path to the listed old version and database format", extra)
        waiver = 'StrCpy $ConfirmedP17WaiverDigest $PreviewRetentionDigest'
        self.assertEqual(self.wrapper.count(waiver), 1)
        self.assertIn(waiver, leave.split("retention_p17_confirmed:\n", 1)[1].split("retention_apply_approved:\n", 1)[0])
        self.assertIn('StrCpy $ConfirmedP17WaiverDigest ""', self.function("ClearUpdateApproval"))
        section = self.wrapper.split("update_existing:\n", 1)[1]
        self.assertIn('!define INSTALLER_WAIVE_P17_RECOVERY_ARG " --waive-p17-recovery "', self.contract)
        append = section.index('StrCpy $HelperCommand \'$HelperCommand${INSTALLER_WAIVE_P17_RECOVERY_ARG}$ConfirmedP17WaiverDigest\'')
        self.assertLess(section.index("${INSTALLER_REPLACE_RETAINED_BACKUP_ARG}$ConfirmedRetentionDigest"), append)
        self.assertLess(section.index('StrCmpS $ConfirmedP17WaiverDigest $ConfirmedRetentionDigest 0 update_retention_unconfirmed'), append)
        self.assertLess(append, section.index("Call IsBoundedCommand"))
        self.assertEqual(self.script.count("--waive-p17-recovery"), 1)
        for line in self.wrapper.splitlines():
            if "DetailPrint" in line or "DiagnosticEvent" in line:
                self.assertNotIn("$ConfirmedP17WaiverDigest", line)

    def test_long_work_runs_only_from_native_instfiles_sections(self):
        self.assertEqual(self.wrapper.count("!insertmacro MUI_PAGE_INSTFILES"), 2)
        self.assertNotIn("Banner::", self.wrapper)
        for name in ("UpdateTargetsPage", "UpdateTargetsPageLeave", "UpdateConfirmationPage",
                     "UpdateConfirmationPageLeave", "PreviewProgressPagePre", "PreviewProgressPageShow",
                     "ExecuteProgressPagePre", "ExecuteProgressPageShow", "ProgressPageLeave"):
            callback = self.function(name)
            for forbidden in ("Call ExtractPayload", "Call PreparePreview", "Call PrepareArchiveBootstrap",
                              "Call RepairExisting", "ExecWait", "nsExec::", "File /r"):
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

    def test_measured_progress_is_observational_and_only_success_can_render_completion(self):
        render = self.function("RenderHelperMetrics")
        for field in ("estimate", "sequence", "files_done", "files_total", "files_left", "mib_done", "mib_total", "eta_seconds"):
            self.assertIn(f'"progress" "{field}"', render)
        self.assertIn("IntCmp $6 99 0 0 metrics_render", render)
        self.assertIn("metrics_stale", render)
        self.assertNotIn("$ResultExit", render)
        finish = self.function("FinishOperationProgress")
        self.assertLess(finish.index('StrCmpS $ResultExit "0"'), finish.index("100%"))
        self.assertLess(finish.index('StrCmp $OperationStage "preview"'), finish.index("100%"))
        self.assertIn("--installer-progress", self.function("ExtractPayload"))
        self.assertIn("installer_measured_progress_v1", self.builder)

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

    def test_cold_stop_progress_distinguishes_checks_scans_and_waiting(self):
        phase = self.function("RefreshHelperProgress")
        metrics = self.function("RenderHelperMetrics")
        for stage, label, text in (
            ("checking_shutdown_state", "shutdown_check", "正在检查应用和数据库的停止状态。"),
            ("scanning_program_release", "scan_program", "正在检查旧程序文件是否已释放。"),
            ("scanning_data_release", "scan_data", "正在检查现有数据文件是否已释放。"),
            ("waiting_for_cold_stop", "waiting", "正在等待安全冷停；不会强制结束任务。"),
        ):
            self.assertIn(f'StrCmpS $HelperProgressStage "{stage}" progress_{label}', phase)
            self.assertIn(f'progress_{label}:\n  StrCpy $HelperPhaseText "{text}"', phase)
        self.assertIn('StrCmp $HelperProgressSequence "" helper_progress_accept', phase)
        self.assertIn('StrCmp $0 $HelperProgressSequence helper_progress_accept', phase)
        for stage in ("checking_shutdown_state", "waiting_for_cold_stop"):
            self.assertIn(f'StrCmpS $HelperProgressStage "{stage}" metrics_unmeasured', metrics)
        for stage in ("scanning_program_release", "scanning_data_release"):
            self.assertIn(f'StrCmpS $HelperProgressStage "{stage}" metrics_scan', metrics)
        scan = metrics.split("metrics_scan:\n", 1)[1].split("metrics_unmeasured:\n", 1)[0]
        self.assertIn('"files_checked"', scan)
        self.assertIn('"directories_checked"', scan)
        self.assertIn("已检查 $2 个文件、$3 个目录", scan)
        self.assertNotIn("eta_seconds", scan)
        self.assertNotIn("files_total", scan)
        self.assertTrue(scan.endswith("  Goto metrics_consistent\n"))
        self.assertIn("StrCpy $1 $HelperProgressSequence", metrics)
        self.assertLess(metrics.index("StrCmp $2 $1 metrics_commit"), metrics.index("StrCpy $OverallEstimate $6"))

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
        self.assertIn("Protected data and the new recovery point were kept.", result)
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

    def test_new_backup_retention_and_recovery_are_fail_closed_result_fields(self):
        result = self.function("ReadUpdateResult")
        for field in ("backup_cleanup", "recovery_status", "application_started", "retained_result_path"):
            self.assertIn(f'"result" "{field}"', result)
        committed = result.split("result_committed:\n", 1)[1].split("result_committed_warning:\n", 1)[0]
        self.assertIn('StrCmpS $ResultBackupCleanup "retained" 0 result_done', committed)
        self.assertNotIn('StrCmpS $ResultBackupCleanup "cleaned"', result)
        self.assertIn('StrCmpS $ResultRecoveryStatus "committed" 0 result_done', committed)
        self.assertIn('StrCmpS $ResultApplicationStarted "true" 0 result_done', committed)
        self.assertIn('StrCmpS $ResultError "maintenance.committed_launch_failed" result_launch_failed', result)
        self.assertIn('StrCmpS $ResultRecoveryStatus "rolled_back" 0 result_done', result)
        fixture = (ROOT / "tests/release/fixtures/windows-installer-contract.nsi").read_text(encoding="utf-8")
        for case in ("automatic_cleaned", "automatic_missing_cleanup", "automatic_retained",
                     "automatic_cleanup_failed", "automatic_launch_failed", "automatic_pending_failed",
                     "automatic_rollback", "automatic_rollback_unproved", "automatic_recovery_incomplete",
                     "automatic_bad_cleanup", "automatic_rejected"):
            self.assertIn(f"!insertmacro ResultFixture {case} ", fixture)

    def test_prior_backup_retirement_result_is_not_current_backup_cleanup_or_rollback(self):
        result = self.function("ReadUpdateResult")
        for field in ("prior_backup_retirement", "prior_backup_retirement_error_code", "retirement_diagnostic_phase",
                      "retirement_diagnostic_code", "retirement_diagnostic_os_error"):
            self.assertIn(f'"result" "{field}"', result)
        committed = result.split("result_committed:\n", 1)[1].split("result_committed_warning:\n", 1)[0]
        self.assertIn('StrCmp $ConfirmedRetentionDigest "" result_commit_no_retirement', committed)
        self.assertIn('StrCmpS $ResultPriorBackupRetirement "not_requested" 0 result_done', committed)
        self.assertIn('StrCmpS $ResultPriorBackupRetirement "retained_warning" 0 result_done', committed)
        warning = result.split("result_warning_accepted:\n", 1)[1].split("result_rolled_back:\n", 1)[0]
        self.assertIn('StrCpy $ResultExit "10"', warning)
        self.assertIn("New recovery point kept. Keep all remaining backups", warning)
        self.assertNotIn('StrCpy $ResultExit "20"', warning)
        self.assertIn("No update or replacement. Close Setup and preview again.", result)
        self.assertIn('"retiring_prior_backup"', self.function("RefreshHelperProgress"))
        self.assertNotIn('"cleaning_temporary_backup"', self.wrapper)
        fixture = (ROOT / "tests/release/fixtures/windows-installer-contract.nsi").read_text(encoding="utf-8")
        for case in ("approved_retirement", "approved_retirement_warning", "unapproved_retirement",
                     "unreported_retirement", "stale_retention_approval", "unapproved_preservation",
                     "approved_preservation", "protected_retired", "unexpected_preservation"):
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

    def test_retention_offer_is_explicit_validated_preview_data(self):
        preview = self.function("PreparePreview")
        self.assertLess(preview.index("Call ReadRetentionOffer"), preview.index('StrCpy $PreviewReady "1"'))
        offer = self.function("ReadRetentionOffer")
        for key in ("retention_required", "retention_confirmation_sha256", "retention_backup_version",
                    "retention_backup_build_id", "retention_backup_path", "retention_inactive_slot",
                    "retention_removes_p17_recovery", "retention_preserves_local_023_to_024_recovery",
                    "retention_preserves_unresolved_cleanup", "retention_preserved_program_path"):
            self.assertIn(f'"preview" "{key}"', offer)
        self.assertIn('StrCmpS $PreviewRetentionRequired "0" retention_offer_absent', offer)
        self.assertIn('StrCmpS $PreviewRetentionRequired "1" 0 retention_offer_invalid', offer)
        self.assertEqual(offer.count("Call IsDigest"), 2)
        self.assertIn('StrCmp $PreviewRetentionVersion "" retention_offer_invalid', offer)
        self.assertEqual(offer.count("Call IsTransportPath"), 3)
        self.assertIn('StrCmpS $PreviewP17RecoveryRisk "0" 0 retention_offer_invalid', offer)
        self.assertIn('StrCmpS $PreviewPreservesLocalRecovery "1" 0 retention_offer_invalid', offer)
        self.assertIn('StrCmpS $PreviewPreservesWarning "1" retention_protected_offer', offer)
        self.assertIn('StrCmpS $PreviewPreservesWarning "0" 0 retention_offer_invalid', offer)
        self.assertIn('StrCmp $PreviewRetentionSlot "" retention_offer_invalid', offer)
        summary = self.function("UpdateConfirmationPage")
        self.assertIn("$PreviewPreservedProgramPath", summary)
        leave = self.function("UpdateConfirmationPageLeave")
        approval = leave.split('StrCmpS $PreviewPreservesBackup "0" retention_regular_approval')[1].split("retention_regular_approval:")[0]
        self.assertEqual(approval.count("/SD IDCANCEL IDYES retention_confirmed"), 2)
        self.assertIn("不重试清理", approval)
        self.assertIn("MB_YESNOCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2", approval)
        self.assertIn("转存", approval)
        self.assertIn("/SD IDCANCEL IDYES retention_confirmed", approval)
        self.assertIn("Goto retention_declined", approval)
        self.assertNotIn("替换", approval)

    def test_combined_retention_discloses_both_reasons_and_reuses_explicit_approval(self):
        summary = self.function("UpdateConfirmationPage").split("retention_regular_summary:\n", 1)[0]
        warning, protected = summary.split('StrCmpS $PreviewPreservesWarning "1" 0 retention_local_summary\n', 1)[1].split(
            "retention_local_summary:\n", 1)
        self.assertIn("保留旧备份、原告警记录和相关文件，不重试旧清理", warning)
        self.assertNotIn("Goto retention_preserved_path", warning)
        self.assertIn('StrCmpS $PreviewPreservesLocalRecovery "1" 0 retention_preserved_path', protected)
        self.assertIn("保留 0.2.3 到 0.2.4 的专项恢复备份及本次恢复点", protected)
        self.assertIn("不提供直接降级", protected)

        leave = self.function("UpdateConfirmationPageLeave")
        self.assertIn('StrCmpS $PreviewPreservesLocalRecovery "1" retention_local_approval', leave)
        protected = leave.split("retention_local_approval:\n", 1)[1].split("retention_regular_approval:\n", 1)[0]
        extra, prompt = protected.split("retention_local_prompt:\n", 1)
        self.assertIn('StrCmpS $PreviewPreservesWarning "0" retention_local_prompt', extra)
        self.assertIn('StrCmpS $PreviewPreservesWarning "1" 0 retention_declined', extra)
        self.assertIn("保留原告警记录和相关文件，不重试清理", extra)
        self.assertIn("warning record and related files are kept; cleanup is not retried", extra)
        self.assertIn("MessageBox MB_YESNOCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2", prompt)
        for text in ("0.2.3 到 0.2.4 的专项恢复备份", "专项备份与本次恢复点均保留，不提供直接降级",
                     "$1$\\r$\\n选择「否」或「取消」不更新、不转存", "$2$\\r$\\nNo or Cancel"):
            self.assertIn(text, prompt)
        self.assertTrue(prompt.endswith(" /SD IDCANCEL IDYES retention_confirmed\n  Goto retention_declined\n"))

    def test_preview_recovery_point_copy_is_accurate_for_both_backup_formats(self):
        preview = self.function("PreparePreview")
        self.assertIn('ReadINIStr $PreviewBackupFormat "$PreviewUI" "preview" "backup_format"', preview)
        self.assertIn('StrCmpS $PreviewBackupFormat "full_tree_v1" preview_backup_format_valid', preview)
        self.assertIn('StrCmpS $PreviewBackupFormat "data_only_v2" 0 preview_invalid', preview)
        review = self.function("UpdateConfirmationPage")
        data_only, full_tree = review.split("full_backup_summary:\n", 1)
        self.assertIn('StrCmpS $PreviewBackupFormat "data_only_v2" 0 full_backup_summary', data_only)
        self.assertIn("backs up protected data", data_only)
        self.assertIn("keeps the current program without copying it", data_only)
        self.assertIn("指定浏览器缓存及两类 Network 临时文件原位保留，不备份，回滚不覆盖", data_only)
        self.assertIn("The listed items stay in place", data_only)
        for item in (
            "identities/<identity>/browser-profile/EBWebView/Default/",
            "Cache/Cache_Data", "Cache/No_Vary_Search", "Shared Dictionary/cache",
            "Shared Dictionary/db, Shared Dictionary/db-journal", "Shared Dictionary/db-wal, Shared Dictionary/db-shm",
            "Network/SCT Auditing Pending Reports<UUID>.tmp", "Network/TransportSecurity<UUID>.tmp",
        ):
            self.assertIn(item, data_only)
        self.assertIn("not backed up or overwritten by rollback", data_only)
        self.assertNotIn("backs up all existing data", data_only)
        self.assertIn("includes a full backup of the current program and existing data", full_tree)
        self.assertIn("verifies and keeps the new recovery point before replacing any approved prior backup", review)
        progress = self.function("RefreshHelperProgress")
        self.assertIn("正在建立恢复点", progress)
        self.assertNotIn("正在备份当前程序与原 Data", progress)

    def test_browser_disclosure_uses_validated_disposition_not_backup_format(self):
        preview = self.function("PreparePreview")
        disposition = preview.split('"preview" "browser_data_disposition"', 1)[1].split("preview_browser_data_valid:\n", 1)[0]
        self.assertIn('StrCmpS $PreviewBrowserDataDisposition "legacy" preview_browser_data_valid', disposition)
        self.assertIn('StrCmpS $PreviewBrowserDataDisposition "first_switch_v2" preview_browser_data_valid', disposition)
        self.assertIn('StrCmpS $PreviewBrowserDataDisposition "first_switch_v2_owner_forward" preview_browser_data_valid', disposition)
        self.assertIn('StrCmpS $PreviewBrowserDataDisposition "retain_v2" 0 preview_invalid', disposition)

        review = self.function("UpdateConfirmationPage")
        scoped = review.split("scoped_full_backup_summary:\n", 1)[1].split("backup_format_summary_done:\n", 1)[0]
        self.assertIn('StrCmpS $PreviewBrowserDataDisposition "legacy" 0 browser_v2_scope_summary', review)
        self.assertIn('StrCmpS $PreviewBrowserDataDisposition "legacy" 0 scoped_full_backup_summary', review)
        self.assertIn("backs up the complete current program and protected data", scoped)
        self.assertNotIn("全部原 Data", scoped)
        common, later = scoped.split("retained_browser_v2_summary:\n", 1)
        self.assertIn('StrCmpS $PreviewBrowserDataDisposition "first_switch_v2" browser_v2_first_switch_summary', common)
        self.assertIn('StrCmpS $PreviewBrowserDataDisposition "first_switch_v2_owner_forward" 0 retained_browser_v2_summary', common)
        for path in ("browser-profile", "browser-service", ".browser-profile-retired-v1",
                     ".browser-service-retired-v1", "browser-module-v2/profile"):
            self.assertIn(path, common)
        self.assertIn("old program and bundled browser runtime are stopped", common)
        self.assertIn("Legacy profiles, sign-ins, history and service data stay in place", common)
        self.assertIn("does not scan credentials, change their permissions, delete or migrate them", common)
        self.assertIn("not copied into this backup or overwritten by rollback", common)
        self.assertIn("Retention does not imply new-module readback", common)
        self.assertNotIn("removes only safely identified old roots", common)
        self.assertIn("first authenticated opening of an existing workspace", common)
        self.assertIn("local files (18 to 20) and resources (50 to 51)", common)
        self.assertIn("Earlier steps can commit before a later failure", common)
        self.assertIn("Do not open migrated data with the old version", common)
        self.assertIn("preserving wallpaper, slideshow, opacity and reduced motion", common)
        self.assertIn('StrCmpS $PreviewBrowserDataDisposition "first_switch_v2_owner_forward" browser_v2_owner_forward_summary', common)
        original, forward = common.split("browser_v2_owner_forward_summary:\n", 1)
        self.assertIn("Goto browser_v2_appearance_summary", original)
        self.assertNotIn("ModStore", original)
        self.assertIn("Setup updates the program only", forward)
        self.assertIn("local files (18 to 20), resources (50 to 51), and ModStore (4 to 6)", forward)
        self.assertIn("A later failure does not undo already committed steps", forward)
        self.assertIn("SQLite runtime state (29 to 31) before granting business writes", forward)
        self.assertIn("A failure before the grant preserves the old database", forward)
        self.assertIn("a failure after the grant requires forward repair", forward)
        self.assertIn("Neither undoes committed PostgreSQL steps", forward)
        self.assertIn("do not open migrated data with the old app", forward)
        self.assertIn("After commit, switching back to the old program alone is not supported", forward)
        self.assertIn("Saving search settings in the new app writes V2, which the old app cannot read", forward)
        self.assertIn("keeps legacy data in place and never replays a historical cleanup approval", later)
        self.assertNotIn("First switch:", later)
        self.assertNotIn("first authenticated opening", later)

    def test_managed_update_confirmation_discloses_unbacked_webview_items(self):
        cli = (ROOT / "apps/yichen-maintenance/src/managed/cli.rs").read_text(encoding="utf-8")
        disclosure = cli.split("fn apply_prompt(", 1)[1].split("if !confirm(prompt,", 1)[0]
        for copy in (
            "备份受保护数据", "留在原位，不备份，回滚不覆盖",
            "backs up protected data", "not backed up or overwritten by rollback",
            "identities/<identity>/browser-profile/EBWebView/Default/",
            "Cache/Cache_Data", "Cache/No_Vary_Search", "Shared Dictionary/cache",
            "Shared Dictionary/db, Shared Dictionary/db-journal", "Shared Dictionary/db-wal, Shared Dictionary/db-shm",
            "Network/SCT Auditing Pending Reports<UUID>.tmp", "Network/TransportSecurity<UUID>.tmp",
        ):
            self.assertIn(copy, disclosure)
        self.assertNotIn("backs up all existing data", disclosure)

    def test_026_discloses_post_activation_notebook_conversion_before_confirmation(self):
        page = self.function("UpdateConfirmationPage")
        notice = page.split('StrCmpS $CandidateVersion "0.2.6" 0 notebook_notice_done', 1)[1].split("notebook_notice_done:", 1)[0]
        self.assertLess(page.index(notice), page.index("${NSD_CreateCheckbox}"))
        for text in ("安装时不转换笔记", "首次访问旧笔记时", "先备份并核验", "旧版无法读取新格式",
                     "verifies the backup before conversion", "Older versions cannot read the new format"):
            self.assertIn(text, notice)

    def test_update_confirmation_discloses_shipped_program_and_user_content_boundary(self):
        managed_cli = (ROOT / "apps/yichen-maintenance/src/managed/cli.rs").read_text(encoding="utf-8")
        desktop = (ROOT / "apps/yichen-maintenance/src/updates/desktop.rs").read_text(encoding="utf-8")
        reviews = (
            self.function("UpdateConfirmationPage").split("${NSD_CreateCheckbox}", 1)[0],
            managed_cli.split("fn apply_prompt(", 1)[1].split("if !confirm(prompt,", 1)[0],
            desktop.split("fn confirm_message(", 1)[1].split("fn review_and_apply(", 1)[0],
        )
        for review in reviews:
            for text in ("随发行版提供的程序文件", "手动修改不会沿用到新版", "组件、工具和个人数据不在替换范围",
                         "程序目录的自定义文件不属于受保护的用户数据"):
                self.assertIn(text, review)
        self.assertIn("本次更新不执行单独的内置模型修复", reviews[0])
        for review in reviews[1:]:
            self.assertIn("prepared.has_detached_builtin_models()", review)
            self.assertIn("已删除的不会补回，已修改的不会被还原", review)
        setup_result = self.wrapper.split("Call ReadUpdateResult\n", 1)[1].split("!insertmacro DiagnosticEvent", 1)[0]
        self.assertLess(setup_result.index('StrCmpS $ResultExit "0"'), setup_result.index("发起同版本修复"))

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
        self.assertNotIn('yichen-updater.exe" rollback ', self.script)

    def test_transport_rejects_quotes_newlines_and_silent_command_truncation(self):
        path_check = self.function("IsTransportPath")
        for character in (r'$\"', r'$\r', r'$\n'):
            self.assertIn(character, path_check)
        self.assertIn("Push 0\n  Call IsBoundedCommandWithSuffix", self.function("IsBoundedCommand"))
        bound = self.function("IsBoundedCommandWithSuffix")
        self.assertIn("Pop $R0\n  StrLen $R1 $HelperCommand\n  IntOp $R0 $R0 + $R1", bound)
        self.assertIn("IntOp $R1 ${NSIS_MAX_STRLEN} - 1", bound)
        self.assertIn("IntCmp $R0 $R1 command_invalid command_valid command_invalid", bound)
        self.assertIn('command_valid:\n  Push "true"\n  Return\ncommand_invalid:\n  Push "false"', bound)
        recovery = self.function("RecoverInterruptedSetup")
        self.assertEqual(recovery.splitlines().count("  Call IsBoundedCommand"), 1)
        self.assertEqual(self.script.replace(recovery, "", 1).splitlines().count("  Call IsBoundedCommand"), 7)
        extract = self.function("ExtractPayload")
        self.assertLess(extract.index("prepare-installer-program"), extract.index("Call IsBoundedCommand"))
        self.assertEqual(extract.count("Call IsBoundedCommand"), 2)

    def test_interactive_preview_bounds_the_complete_apply_transport_before_consent(self):
        preview = self.function("PreparePreview")
        gate = preview.split("Call ReadRetentionOffer\n", 1)[1].split("preview_helper_failed:\n", 1)[0]
        self.assertIn('StrCmpS $0 "true" 0 preview_invalid\n  IfSilent preview_transport_ready\n'
                      '  Call IsPreviewedUpdateCommandBounded', gate)
        self.assertIn('StrCmpS $0 "true" 0 preview_update_command_invalid\npreview_transport_ready:\n'
                      '  StrCpy $PreviewReady "1"', gate)
        self.assertIn("preview_update_command_invalid:\n  Call SetUpdateTransportFailure\n  Return", gate)
        self.assertIn('StrCmp $PreviewReady "1" +2\n  Abort', self.function("UpdateConfirmationPage"))

        preflight = self.function("IsPreviewedUpdateCommandBounded")
        self.assertIn("Push $HelperCommand\n  Push $HelperExecutable\n  Push $HelperProgressPath\n"
                      "  Call BuildUpdateCommand", preflight)
        self.assertIn('StrCpy $0 "0"\n  StrCmpS $PreviewRetentionRequired "1" 0 preview_suffix_ready\n'
                      '  StrLen $0 "${INSTALLER_REPLACE_RETAINED_BACKUP_ARG}"\n  StrLen $1 $PreviewRetentionDigest\n'
                      '  IntOp $0 $0 + $1', preflight)
        self.assertIn('StrCmpS $PreviewP17RecoveryRisk "1" 0 preview_suffix_ready\n'
                      '  StrLen $2 "${INSTALLER_WAIVE_P17_RECOVERY_ARG}"\n'
                      '  IntOp $0 $0 + $2\n  IntOp $0 $0 + $1', preflight)
        self.assertIn("Push $0\n  Call IsBoundedCommandWithSuffix\n  Pop $0\n  Pop $HelperProgressPath\n"
                      "  Pop $HelperExecutable\n  Pop $HelperCommand\n  Push $0", preflight)
        for forbidden in ("$ConfirmedRetentionDigest", "$ConfirmedP17WaiverDigest", "Call RunHelper"):
            self.assertNotIn(forbidden, preflight)
            self.assertNotIn(forbidden, self.function("BuildUpdateCommand"))

        update = self.wrapper.split("update_confirm_check:\n", 1)[1].split("operation_done:\n", 1)[0]
        self.assertIn('update_command_ready:\n  Call IsBoundedCommand\n  Pop $0\n'
                      '  StrCmpS $0 "true" 0 update_transport_failed', update)
        self.assertIn("update_transport_failed:\n  Call SetUpdateTransportFailure\n  Goto operation_done", update)
        failure = self.function("SetUpdateTransportFailure")
        self.assertIn('StrCpy $ResultExit "2"', failure)
        self.assertIn('StrCpy $ResultError "installer.maintenance_command_invalid"', failure)
        self.assertIn("No update or backup replacement", failure)
        self.assertNotIn("Call RunHelper", failure)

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
        remaining = self.script
        for name, verb in (("RepairExisting", "repair-installer"), ("RecoverInterruptedSetup", "installer-recover")):
            console = self.function(name)
            self.assertEqual(console.count("ExecWait"), 1)
            self.assertIn(f'yichen-updater.exe" {verb} --staging-root', console)
            self.assertLess(console.index("IfSilent "), console.index("Call IsBoundedCommand"))
            self.assertLess(console.index("Call IsBoundedCommand"), console.index('ExecWait "$HelperCommand" $HelperExit'))
            remaining = remaining.replace(console, "", 1)
        self.assertNotIn("ExecWait", remaining)
        self.assertNotIn("inetc::", self.script)
        self.assertNotIn("RMDir", self.script)
        self.assertIn('check-dependencies "$QuotedInstallDir" ${FRESH_DEPENDENCY_PROFILE}', self.script)
        self.assertIn('!define FRESH_DEPENDENCY_PROFILE core_only', self.script)
        self.assertIn('!define FRESH_DEPENDENCY_PROFILE cpu', self.script)

    def test_repair_requires_explicit_interactive_target_and_never_falls_through(self):
        init = self.function(".onInit")
        option = init.split('"/REPAIR"', 1)[1].split("no_repair_option:\n", 1)[0]
        self.assertIn('StrCmpS $InstallMode "fresh" 0 invalid_options', option)
        repair_options = init.split("repair_options:\n", 1)[1].split("update_options:\n", 1)[0]
        self.assertIn("IfSilent invalid_options", repair_options)
        self.assertIn("Goto invalid_options", repair_options)
        self.assertIn('StrCmpS $InstallMode "repair" mode_repair', self.function("ModePage"))
        mode_leave = self.function("ModePageLeave")
        self.assertIn('StrCpy $UpdateRoot ""', mode_leave)
        target = self.function("UpdateTargetsPage")
        self.assertIn("repair_target_header", target)
        self.assertIn("$TargetInput", target)
        repair = self.function("RepairExisting")
        self.assertLess(repair.index("IfSilent repair_silent_rejected"), repair.index("Call PrepareArchiveBootstrap"))
        self.assertIn(r'"$PLUGINSDIR\yichen-updater.exe" repair-installer', repair)
        self.assertIn('--target-root "$QuotedUpdateRoot"', repair)
        self.assertLess(repair.index("Call IsBoundedCommand"), repair.index("ExecWait"))
        for forbidden in ("Call RunHelper", "Call ExtractPayload", "install-fresh", "installer-update", "check-dependencies"):
            self.assertNotIn(forbidden, repair)
        section = self.wrapper.split("repair_existing:\n", 1)[1].split("update_existing:\n", 1)[0]
        self.assertIn("Call RepairExisting\n  Goto operation_done", section)
        self.assertIn('StrCmpS $HelperExit "0" repair_complete', repair)
        self.assertIn('StrCmpS $HelperExit "3" repair_cancelled', repair)
        self.assertIn('StrCmpS $HelperExit "2" repair_failed', repair)
        self.assertIn('StrCpy $ResultExit "30"', repair)

    def test_setup_recovery_is_a_separate_manual_mode_without_update_or_fresh_fallback(self):
        self.assertIn('!define INSTALLER_PENDING_RECOVERY', self.wrapper)
        init = self.function(".onInit")
        for option in ('"/RECOVER"', '"/CONFIRMRECOVER"'):
            branch = init.split(option, 1)[1].split("ClearErrors", 1)[0]
            self.assertIn("Goto invalid_options", branch)
        self.assertNotIn('StrCpy $InstallMode "recover"', init)
        self.assertIn('StrCpy $UpdateRoot ""', self.function("ModePageLeave"))
        self.assertIn('StrCmp $BoundUpdateRoot "" +2\n  Abort', self.function("ModePage"))
        stage = self.function("RecoverInterruptedSetup")
        self.assertLess(stage.index("IfSilent recovery_no_console"), stage.index("File /oname"))
        self.assertLess(stage.index('StrCmp $BoundUpdateRoot "" 0 recovery_no_console'), stage.index("File /oname"))
        self.assertLess(stage.index("Call IsBoundedCommand"), stage.index("ExecWait"))
        self.assertIn(r'SetOutPath "$PLUGINSDIR\setup-recovery"', stage)
        self.assertIn('installer-recover --staging-root', stage)
        self.assertIn('--descriptor-sha256 "${PAYLOAD_PROGRAM_DESCRIPTOR_SHA256}"', stage)
        self.assertIn('--target-root "$QuotedUpdateRoot"', stage)
        for forbidden in ("--data-root", "--confirm", "Call RunHelper", "Call ExtractPayload", "Call PrepareArchiveBootstrap",
                          "installer-update", "install-fresh", "ReadUpdateResult", "CopyFiles", "RMDir", "Delete"):
            self.assertNotIn(forbidden, stage)
        self.assertIn("recover_existing:\n  Call RecoverInterruptedSetup\n  Goto operation_done", self.wrapper)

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
        self.assertIn("silent_update_retention_offer = 'requires_interactive_confirmation'", self.builder)
        self.assertIn("repair_same_build_v1 = $programArchive -and $interface.repair_same_build_v1", self.builder)
        self.assertIn("installer_pending_setup_recovery_v1 = $programArchive -and -not $freshOnly -and $interface.installer_pending_setup_recovery_v1", self.builder)
        self.assertIn("verified_program_archive_v1 = $programArchive -and $interface.verified_program_archive_v1", self.builder)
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
            self.assertIn("$commandJavaCatalogArgs = @(if ($OmitCommandJava) { '--omit-command-java' })", script)
            self.assertIn('"generate-dependency-catalog.py") --resource-root $candidateRoot '
                          f'--schema-version $DependencyCatalogSchemaVersion{suffix} @commandJavaCatalogArgs\n', script)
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
        for args, expected in [([], "require -MaintenanceGateReceipt"),
                               (["-MaintenanceGateReceipt", "not-read"], "explicit native SoVITS program and bundled model sources"),
                               (["-DependencyCatalogSchemaVersion", "1"], "valid explicit product release version")]:
            result = subprocess.run([*command, *args], cwd=ROOT, text=True, encoding="utf-8", capture_output=True, check=False)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(expected, result.stderr.replace("\x1b[0m", ""))


@unittest.skipUnless(shutil.which("pwsh"), "PowerShell 7 is required for the actual builder size function")
class InstallerPayloadSizeTests(unittest.TestCase):
    def test_actual_builder_guard_rejects_invalid_helper_capabilities(self):
        command = r"""
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$ast = [Management.Automation.Language.Parser]::ParseFile($env:YICHEN_INSTALLER_BUILDER, [ref]$null, [ref]$null)
$commandGuard = $ast.Find({ param($node)
    $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Test-InstallerCommands'
}, $true)
if (-not $commandGuard) { throw 'Missing production installer command guard.' }
. ([scriptblock]::Create($commandGuard.Extent.Text))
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
    backup_retention_confirmation_v1 = $true
}
foreach ($capability in $valid.Keys | Where-Object { $valid[$_] -is [bool] }) {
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
$legacy = $valid.commands
$current = $legacy + 'installer-recover'
function Test-Response([hashtable]$Fields, [bool]$ShouldPass) {
    $response = $valid.Clone()
    foreach ($key in $Fields.Keys) { $response[$key] = $Fields[$key] }
    $interface = (ConvertTo-Json $response -Depth 5) | ConvertFrom-Json
    $accepted = $true
    try { . $check } catch {
        if ($_.Exception.Message -ne 'Installer helper interface or sealed build binding is unsupported.') { throw }
        $accepted = $false
    }
    if ($accepted -ne $ShouldPass) { throw "Unexpected command guard result: $(ConvertTo-Json $Fields -Compress)" }
}
Test-Response @{ installer_pending_setup_recovery_v1 = $false } $true
Test-Response @{ commands = $current; installer_pending_setup_recovery_v1 = $true } $true
Test-Response @{ commands = @('installer-update', 'installer-recover', 'installer-preview'); installer_pending_setup_recovery_v1 = $true } $true
Test-Response @{ commands = $current } $false
Test-Response @{ commands = $current; installer_pending_setup_recovery_v1 = $false } $false
foreach ($flag in @($true, $null, 1, 'true')) {
    Test-Response @{ installer_pending_setup_recovery_v1 = $flag } $false
}
foreach ($bad in @($null, 'installer-update', @('installer-recover', 'installer-preview'),
                   ($current + 'extra'), ($legacy + 'installer-update'), ($legacy + 'INSTALLER-RECOVER'),
                   ($legacy + 'other'), ($legacy + $null), ($legacy + 1), ($legacy + ,@('installer-recover')))) {
    Test-Response @{ commands = $bad; installer_pending_setup_recovery_v1 = $true } $false
}
"""
        result = subprocess.run([shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-Command", command],
                                env={**os.environ, "YICHEN_INSTALLER_BUILDER": str(ROOT / "tools/release/build-windows-test-installer.ps1")},
                                text=True, encoding="utf-8", capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_archive_builder_requires_real_direct_install_and_repair_capabilities(self):
        command = r"""
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$ast = [Management.Automation.Language.Parser]::ParseFile($env:YICHEN_INSTALLER_BUILDER, [ref]$null, [ref]$null)
$freshOnly = $false
foreach ($capability in @('verified_program_archive_v1', 'repair_same_build_v1', 'installer_pending_setup_recovery_v1')) {
    $guard = $ast.Find({ param($node)
        $node -is [Management.Automation.Language.IfStatementAst] -and
            $node.Extent.Text.Contains("-notcontains '$capability'")
    }, $true)
    if (-not $guard) { throw "Missing archive installer capability guard: $capability" }
    $check = [scriptblock]::Create($guard.Extent.Text)
    $programArchive = $true
    foreach ($case in @('missing', 'null', 'false', 'number', 'string')) {
        $interface = [pscustomobject]@{ schema_version = 1 }
        switch ($case) {
            'null' { $interface | Add-Member -NotePropertyName $capability -NotePropertyValue $null }
            'false' { $interface | Add-Member -NotePropertyName $capability -NotePropertyValue $false }
            'number' { $interface | Add-Member -NotePropertyName $capability -NotePropertyValue 1 }
            'string' { $interface | Add-Member -NotePropertyName $capability -NotePropertyValue 'true' }
        }
        $rejected = $false
        try { . $check } catch {
            if ($_.Exception.Message -notlike 'The v2 installer requires*') { throw }
            $rejected = $true
        }
        if (-not $rejected) { throw "Invalid archive capability accepted: $capability / $case" }
    }
    $interface.PSObject.Properties[$capability].Value = $true
    . $check
    $programArchive = $false
    $interface = [pscustomobject]@{ schema_version = 1 }
    . $check
}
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
