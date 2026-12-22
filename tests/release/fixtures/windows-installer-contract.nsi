; Synthetic transport/renderer tests only. No product payload, helper, installation, or Data.
Unicode true
RequestExecutionLevel user
SilentInstall silent
Name "YiChen installer contract fixture only"
OutFile "${OUTPUT_EXE}"
ReserveFile /plugin System.dll

!ifndef DIAGNOSTIC_UNICODE_NAME
!define DIAGNOSTIC_UNICODE_NAME "unicode-diagnostic.ini"
!endif

!ifdef INERT_HELPER_EXIT
; A tiny no-op child for testing wrapper exit/report distinction. No file or Data writes.
Section
  SetErrorLevel ${INERT_HELPER_EXIT}
SectionEnd
!else

Var HelperCommand
Var PreviewUI
Var ResultUI
Var CandidateBuild
Var CurrentBuild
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
Var Evidence
Var TestCase
Var TestValue
Var Failure
Var Passed
Var FreshHelperOutput
Var DependencyReportPath
Var InstallMode

; Deliberately compiled before the first System reference, but never extracted.
Function UnusedInertData
  File /oname=synthetic-unused.nsi "${__FILE__}"
FunctionEnd

!include "${CONTRACT_INCLUDE}"
!define CURRENT "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
!define CANDIDATE "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
!define SESSION "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"

!macro ResultFixture CASE OUTCOME PHASE EXIT ACTIVE ERROR
  StrCpy $TestCase "${CASE}"
  StrCpy $ResultUI "${EVIDENCE_ROOT}\${CASE}.ini"
  IfFileExists "$ResultUI" fixture_refuse
  FileOpen $0 "$ResultUI" w
  FileWriteUTF16LE /BOM $0 "[result]$\r$\n"
  FileClose $0
  WriteINIStr "$ResultUI" "result" "schema_version" "1"
  WriteINIStr "$ResultUI" "result" "outcome" "${OUTCOME}"
  WriteINIStr "$ResultUI" "result" "phase" "${PHASE}"
  WriteINIStr "$ResultUI" "result" "error_code" "${ERROR}"
  WriteINIStr "$ResultUI" "result" "session_id" "${SESSION}"
  WriteINIStr "$ResultUI" "result" "journal_path" "${EVIDENCE_ROOT}\synthetic-journal-not-a-transaction.json"
  WriteINIStr "$ResultUI" "result" "active_build_id" "${ACTIVE}"
  WriteINIStr "$ResultUI" "result" "candidate_build_id" "${CANDIDATE}"
  WriteINIStr "$ResultUI" "result" "current_build_id" "${CURRENT}"
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement" "not_requested"
  StrCpy $HelperExit "${EXIT}"
!macroend

!macro RetentionFixture CASE REQUIRED DIGEST BUILD PATH SLOT P17_RISK EXPECTED
  !insertmacro PreservationFixture "${CASE}" "${REQUIRED}" "${DIGEST}" "${BUILD}" "${PATH}" "${SLOT}" "${P17_RISK}" "0" "" "${EXPECTED}"
!macroend

!macro PreservationFixture CASE REQUIRED DIGEST BUILD PATH SLOT P17_RISK PRESERVE DEST EXPECTED
  !insertmacro RetentionDetailedFixture "${CASE}" "${REQUIRED}" "${DIGEST}" "${BUILD}" "${PATH}" "${SLOT}" "${P17_RISK}" "${PRESERVE}" "0" "${DEST}" "${EXPECTED}"
!macroend

!macro RetentionDetailedFixture CASE REQUIRED DIGEST BUILD PATH SLOT P17_RISK PRESERVE PRESERVE_WARNING DEST EXPECTED
  StrCpy $TestCase "${CASE}"
  StrCpy $PreviewUI "${EVIDENCE_ROOT}\${CASE}.ini"
  IfFileExists "$PreviewUI" fixture_refuse
  FileOpen $0 "$PreviewUI" w
  FileWriteUTF16LE /BOM $0 "[preview]$\r$\n"
  FileClose $0
  WriteINIStr "$PreviewUI" "preview" "retention_required" "${REQUIRED}"
  WriteINIStr "$PreviewUI" "preview" "retention_confirmation_sha256" "${DIGEST}"
  WriteINIStr "$PreviewUI" "preview" "retention_backup_version" "0.0.1-fixture"
  WriteINIStr "$PreviewUI" "preview" "retention_backup_build_id" "${BUILD}"
  WriteINIStr "$PreviewUI" "preview" "retention_backup_path" "${PATH}"
  WriteINIStr "$PreviewUI" "preview" "retention_inactive_slot" "${SLOT}"
  WriteINIStr "$PreviewUI" "preview" "retention_removes_p17_recovery" "${P17_RISK}"
  WriteINIStr "$PreviewUI" "preview" "retention_preserves_local_023_to_024_recovery" "${PRESERVE}"
  WriteINIStr "$PreviewUI" "preview" "retention_preserves_unresolved_cleanup" "${PRESERVE_WARNING}"
  WriteINIStr "$PreviewUI" "preview" "retention_preserved_program_path" "${DEST}"
  Call ReadRetentionOffer
  Pop $0
  StrCmpS $0 "${EXPECTED}" +3
  StrCpy $Failure "$TestCase: expected preview ${EXPECTED}, observed $0"
  Goto fixture_failed
  WriteINIStr "$Evidence" "retention_previews" "$TestCase" "$0"
  IntOp $Passed $Passed + 1
!macroend

!macro AssertResult EXPECTED
  Call ReadUpdateResult
  StrCmpS $ResultExit "${EXPECTED}" +3
  StrCpy $Failure "$TestCase: expected ${EXPECTED}, observed $ResultExit"
  Goto fixture_failed
  WriteINIStr "$Evidence" "results" "$TestCase" "$ResultExit"
  IntOp $Passed $Passed + 1
!macroend

!macro AutomaticResult CLEANUP RECOVERY STARTED
  StrCpy $PreviewBackupMode "installation_temporary"
  WriteINIStr "$ResultUI" "result" "backup_cleanup" "${CLEANUP}"
  WriteINIStr "$ResultUI" "result" "recovery_status" "${RECOVERY}"
  WriteINIStr "$ResultUI" "result" "application_started" "${STARTED}"
  WriteINIStr "$ResultUI" "result" "retained_result_path" "${EVIDENCE_ROOT}\synthetic-retained-result.json"
!macroend

!macro AssertTitle TITLE
  StrCmpS $ResultTitle "${TITLE}" +3
  StrCpy $Failure "$TestCase: result title overstated cleanup or recovery: $ResultTitle"
  Goto fixture_failed
!macroend

!macro SetupRecoveryResult CASE INPUT EXPECTED TITLE
  StrCpy $TestCase "${CASE}"
  StrCpy $HelperExit "${INPUT}"
  Call RenderSetupRecoveryResult
  StrCmpS $ResultExit "${EXPECTED}" +3
  StrCpy $Failure "$TestCase: expected ${EXPECTED}, observed $ResultExit"
  Goto fixture_failed
  !insertmacro AssertTitle "${TITLE}"
  WriteINIStr "$Evidence" "setup_recovery" "$TestCase" "$ResultExit"
  IntOp $Passed $Passed + 1
!macroend

!macro QuoteCase CASE VALUE
  StrCpy $TestCase "${CASE}"
  StrCpy $TestValue "${VALUE}"
  Call AssertQuotedArgument
  StrCmp $Failure "" 0 fixture_failed
  IntOp $Passed $Passed + 1
!macroend

!macro InvalidPath CASE VALUE
  StrCpy $TestCase "${CASE}"
  Push "${VALUE}"
  Call IsTransportPath
  Pop $0
  StrCmpS $0 "false" +3
  StrCpy $Failure "$TestCase: unsafe transport accepted"
  Goto fixture_failed
  WriteINIStr "$Evidence" "invalid_paths" "$TestCase" "rejected"
  IntOp $Passed $Passed + 1
!macroend

!macro SpaceCase CASE AVAILABLE REQUIRED EXPECTED
  StrCpy $TestCase "${CASE}"
  Push "${AVAILABLE}"
  Push "${REQUIRED}"
  Call HasRequiredSpace
  Pop $0
  StrCmpS $0 "${EXPECTED}" +3
  StrCpy $Failure "$TestCase: incorrect 64-bit capacity comparison"
  Goto fixture_failed
  WriteINIStr "$Evidence" "space_comparison" "$TestCase" "$0"
  IntOp $Passed $Passed + 1
!macroend

!macro DirectorySpaceCase CASE DIRECTORY REQUIRED EXPECTED
  StrCpy $TestCase "${CASE}"
  Push "${REQUIRED}"
  Push "${DIRECTORY}"
  Call CheckDirectorySpace
  Pop $0
  StrCmpS $0 "${EXPECTED}" +3
  StrCpy $Failure "$TestCase: directory capacity result mismatch: $0"
  Goto fixture_failed
  WriteINIStr "$Evidence" "directory_space" "$TestCase" "$0"
  IntOp $Passed $Passed + 1
!macroend

!macro FreshFailureCase CASE EXIT CAUSE
  StrCpy $TestCase "${CASE}"
  StrCpy $HelperExit "${EXIT}"
  StrCpy $FreshHelperOutput "${CAUSE}"
  Call RenderFreshFailure
  StrCmpS $ResultExit "2" 0 fresh_failure_failed_${CASE}
  StrCmpS $FreshHelperOutput "${CAUSE}" 0 fresh_failure_failed_${CASE}
  StrCmpS $ResultDetailText "未能确认新安装完成，退出码：${EXIT}。$\r$\n维护器输出摘要（最多 768 字符）：$\r$\n${CAUSE}" 0 fresh_failure_failed_${CASE}
  WriteINIStr "$Evidence" "fresh_failures" "$TestCase" "$FreshHelperOutput"
  IntOp $Passed $Passed + 1
  Goto fresh_failure_done_${CASE}
fresh_failure_failed_${CASE}:
  StrCpy $Failure "$TestCase: fresh failure lost its actual cause or claimed no publication."
  Goto fixture_failed
fresh_failure_done_${CASE}:
!macroend

!macro FreshTargetCase CASE TARGET EXPECTED
  StrCpy $TestCase "${CASE}"
  Push "${TARGET}"
  Call ProbeFreshTargetExists
  Pop $0
  StrCmpS $0 "${EXPECTED}" +3
  StrCpy $Failure "$TestCase: incorrect target existence observation"
  Goto fixture_failed
  WriteINIStr "$Evidence" "fresh_target_probe" "$TestCase" "$0"
  IntOp $Passed $Passed + 1
!macroend

Function AssertQuotedArgument
  Push $TestValue
  Call IsTransportPath
  Pop $0
  StrCmpS $0 "true" 0 quoted_failed
  Push $TestValue
  Call QuoteWindowsPath
  Pop $R7
  StrCpy $HelperCommand '"fixture.exe" "$R7" "--after"'
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "true" 0 quoted_failed
  StrCpy $4 $HelperCommand
  System::Call 'shell32::CommandLineToArgvW(w r4, *i .r5) p.r6'
  StrCmp $6 "0" quoted_failed
  StrCmp $5 "3" 0 quoted_free_failed
  System::Call '*$6(p .r7, p .r8, p .r9)'
  System::Call '*$8(&w${NSIS_MAX_STRLEN} .r0)'
  System::Call '*$9(&w${NSIS_MAX_STRLEN} .r1)'
  System::Call 'kernel32::LocalFree(p r6) p'
  StrCmpS $0 $TestValue 0 quoted_failed
  StrCmpS $1 "--after" 0 quoted_failed
  WriteINIStr "$Evidence" "quoted_argv" "$TestCase" "$0"
  Return
quoted_free_failed:
  System::Call 'kernel32::LocalFree(p r6) p'
quoted_failed:
  StrCpy $Failure "$TestCase: Windows argv did not preserve the path and next argument"
FunctionEnd

Section
  StrCpy $Evidence "${EVIDENCE_ROOT}\fixture-results.ini"
  ; This is the first executed plugin call: no other call has warmed System.
  Push "${EVIDENCE_ROOT}"
  Call ProbeFreshTargetExists
  Pop $8
  IfFileExists "$Evidence" fixture_refuse
  FileOpen $0 "$Evidence" w
  FileWriteUTF16LE /BOM $0 "[fixture]$\r$\nkind=synthetic_transport_and_renderer_only$\r$\n"
  FileClose $0
  StrCpy $Passed "0"
  StrCpy $Failure ""
  StrCmpS $8 "exists" first_plugin_ready
  StrCpy $Failure "first System call could not inspect the fixture root"
  Goto fixture_failed
first_plugin_ready:
  SetOutPath "${EVIDENCE_ROOT}"
  WriteINIStr "$Evidence" "fixture" "first_plugin_probe" "$8"
  IntOp $Passed $Passed + 1
  StrCpy $CurrentBuild "${CURRENT}"
  StrCpy $CandidateBuild "${CANDIDATE}"
  Call ReadDiagnosticOption
  StrLen $0 $DiagnosticPath
  WriteINIStr "$Evidence" "diagnostic" "parsed_option_length" "$0"

  StrCpy $InstallMode "fresh"
  StrCpy $DiagnosticPath "${EVIDENCE_ROOT}\${DIAGNOSTIC_UNICODE_NAME}"
  StrCpy $ResultExit "2"
  StrCpy $HelperExit "2"
  StrCpy $0 "preserved-zero"
  StrCpy $9 "preserved-nine"
  StrCpy $R0 "preserved-rzero"
  StrCpy $R9 "preserved-rnine"
  SetErrorLevel 31
  SetErrors
  Call OpenDiagnostic
  !insertmacro DiagnosticEvent "options" "passed" "" "" "none"
  StrCpy $FreshHelperOutput 'maintenance.synthetic_failure: synthetic-password-not-for-log$\r$\n[evil]$\r$\nsecret=value'
  !insertmacro DiagnosticHelper "synthetic_plain_helper" "$FreshHelperOutput"
  StrCpy $FreshHelperOutput '{"error_code":"maintenance.synthetic_json_failure","message":"synthetic-secret-not-for-log"}'
  !insertmacro DiagnosticHelper "synthetic_json_helper" "$FreshHelperOutput"
  StrCpy $FreshHelperOutput 'arbitrary synthetic-secret-not-for-log$\r$\n[evil]'
  !insertmacro DiagnosticHelper "synthetic_unknown_helper" "$FreshHelperOutput"
  !insertmacro DiagnosticEvent "synthetic_injection" "failed" "2" "$FreshHelperOutput" "helper"
  Call FinalizeDiagnostic
  IfErrors diagnostic_error_preserved
  StrCpy $Failure "diagnostic cleared the original NSIS error flag"
  Goto fixture_failed
diagnostic_error_preserved:
  StrCmpS $0 "preserved-zero" 0 diagnostic_register_lost
  StrCmpS $9 "preserved-nine" 0 diagnostic_register_lost
  StrCmpS $R0 "preserved-rzero" 0 diagnostic_register_lost
  StrCmpS $R9 "preserved-rnine" 0 diagnostic_register_lost
  GetErrorLevel $0
  StrCmp $0 "31" 0 diagnostic_register_lost
  StrCmp $ResultExit "2" 0 diagnostic_register_lost
  WriteINIStr "$Evidence" "diagnostic" "registers_error_and_business_exit" "preserved"
  IntOp $Passed $Passed + 1
  ClearErrors
  ; CREATE_NEW must refuse the completed file rather than reopen/truncate it.
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  Call FinalizeDiagnostic
  IfErrors diagnostic_register_lost
  WriteINIStr "$Evidence" "diagnostic" "existing_file" "refused"
  IntOp $Passed $Passed + 1

  StrCpy $DiagnosticPath "${EVIDENCE_ROOT}\partial.ini"
  Call OpenDiagnostic
  !insertmacro DiagnosticEvent "synthetic_partial" "started" "" "" "none"
  Call CloseDiagnostic
  StrCpy $DiagnosticPath "${EVIDENCE_ROOT}\missing-parent\not-created.ini"
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  WriteINIStr "$Evidence" "diagnostic" "missing_parent" "refused"
  IntOp $Passed $Passed + 1

  StrCpy $DiagnosticPath "${EVIDENCE_ROOT}\..\escape.ini"
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  StrCpy $DiagnosticPath "${EVIDENCE_ROOT}\alternate.ini:stream"
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  StrCpy $DiagnosticPath "\\?\${EVIDENCE_ROOT}\device.ini"
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  StrCpy $DiagnosticPath "relative.ini"
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  StrCpy $DiagnosticPath "${EVIDENCE_ROOT}\NUL.ini"
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  StrCpy $DiagnosticPath "${EVIDENCE_ROOT}\nul .txt"
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  StrCpy $DiagnosticPath "${EVIDENCE_ROOT}\COM¹.ini"
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  StrCpy $DiagnosticPath "${EVIDENCE_ROOT}\conout$$.ini"
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  WriteINIStr "$Evidence" "diagnostic" "unsafe_paths" "refused"
  IntOp $Passed $Passed + 1
  StrCpy $DiagnosticPath "${EVIDENCE_ROOT}\event-limit.ini"
  Call OpenDiagnostic
  StrCpy $8 "0"
diagnostic_limit_loop:
  !insertmacro DiagnosticEvent "synthetic_limit" "observed" "" "" "none"
  IntOp $8 $8 + 1
  IntCmp $8 129 diagnostic_limit_done diagnostic_limit_loop diagnostic_limit_done
diagnostic_limit_done:
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  Call FinalizeDiagnostic
  WriteINIStr "$Evidence" "diagnostic" "event_limit" "bounded_incomplete"
  IntOp $Passed $Passed + 1
!ifdef REPARSE_TEST_PARENT
  StrCpy $DiagnosticPath "${REPARSE_TEST_PARENT}\not-created.ini"
  Call OpenDiagnostic
  StrCmp $DiagnosticHandle "0" 0 diagnostic_register_lost
  WriteINIStr "$Evidence" "diagnostic" "reparse_parent" "refused"
  IntOp $Passed $Passed + 1
!endif
  Goto diagnostic_fixture_done
diagnostic_register_lost:
  StrCpy $Failure "diagnostic changed protected state or accepted an unsafe destination"
  Goto fixture_failed
diagnostic_fixture_done:

  !insertmacro QuoteCase plain "C:\fixture\backup"
  !insertmacro QuoteCase trailing_backslash "C:\fixture\backup\"
  !insertmacro QuoteCase trailing_double_backslash "C:\fixture\backup\\"
  !insertmacro QuoteCase drive_root "C:\"
  !insertmacro QuoteCase unc_share_root "\\server\share\"
  !insertmacro QuoteCase unicode_and_spaces "C:\fixture folder\备份\"
  !insertmacro InvalidPath empty ""
  !insertmacro InvalidPath quote 'C:\fixture\$\"break'
  !insertmacro InvalidPath carriage_return "C:\fixture$\rbreak"
  !insertmacro InvalidPath line_feed "C:\fixture$\nbreak"

  !insertmacro SpaceCase below_32bit_boundary 2147483646 2147483647 false
  !insertmacro SpaceCase above_32bit_boundary 2147483648 2147483647 true
  !insertmacro SpaceCase exact_64bit_requirement 4294967297 4294967297 true
  !insertmacro SpaceCase below_64bit_requirement 4294967296 4294967297 false
  !insertmacro DirectorySpaceCase actual_available "${EVIDENCE_ROOT}\" 1 ready
  !insertmacro DirectorySpaceCase actual_insufficient "${EVIDENCE_ROOT}\" 9223372036854775807 installer.insufficient_temporary_space
  !insertmacro DirectorySpaceCase missing_directory "${EVIDENCE_ROOT}\nonexistent-capacity-fixture\" 1 installer.temporary_space_unproved
  CreateDirectory "${EVIDENCE_ROOT}\empty-target"
  !insertmacro FreshTargetCase existing_empty_directory "${EVIDENCE_ROOT}\empty-target" exists
  !insertmacro FreshTargetCase existing_file "$Evidence" exists
  !insertmacro FreshTargetCase absent_target "${EVIDENCE_ROOT}\nonexistent-target" unproved
  !insertmacro FreshFailureCase root_invalid 2 maintenance.root_invalid
  !insertmacro FreshFailureCase target_exists 2 installer.target_exists
  !insertmacro FreshFailureCase target_space 2 installer.insufficient_target_space
  !insertmacro FreshFailureCase after_publication 2 installer.activation_readback_failed:synthetic
  !insertmacro FreshFailureCase helper_launch_error error ""

  StrCpy $TestCase "unicode_dependency_report"
  StrCpy $DependencyReportPath "${EVIDENCE_ROOT}\dependency-report.txt"
  IfFileExists "$DependencyReportPath" fixture_refuse
  FileOpen $0 "$DependencyReportPath" w
  FileWriteUTF16LE /BOM $0 "核心 / CORE: 已满足$\n可选 / OPTIONAL: 缺失$\n"
  FileClose $0
  Call PrintDependencyReport
  Pop $0
  StrCmpS $0 "ready" 0 dependency_report_failed
  FileOpen $0 "$DependencyReportPath" r
  FileSeek $0 2 SET
  FileReadUTF16LE $0 $1
  FileClose $0
  ${TrimNewLines} "$1" $1
  StrCmpS $1 "核心 / CORE: 已满足" 0 dependency_report_failed
  WriteINIStr "$Evidence" "dependency_report" "unicode_line" "$1"
  IntOp $Passed $Passed + 1
  StrCpy $DependencyReportPath "${EVIDENCE_ROOT}\not-unicode-report.txt"
  IfFileExists "$DependencyReportPath" fixture_refuse
  FileOpen $0 "$DependencyReportPath" w
  FileWrite $0 "not utf16"
  FileClose $0
  Call PrintDependencyReport
  Pop $0
  StrCmpS $0 "unreadable" 0 dependency_report_failed
  IntOp $Passed $Passed + 1
  StrCpy $DependencyReportPath "${EVIDENCE_ROOT}\nonexistent-dependency-report.txt"
  Call PrintDependencyReport
  Pop $0
  StrCmpS $0 "unreadable" 0 dependency_report_failed
  WriteINIStr "$Evidence" "dependency_report" "invalid_and_missing" "rejected"
  IntOp $Passed $Passed + 1
  Goto dependency_report_done
dependency_report_failed:
  StrCpy $Failure "Dependency report lost Unicode, accepted another encoding, or silently accepted an unreadable file."
  Goto fixture_failed
dependency_report_done:

  StrCpy $HelperCommand ""
  IntOp $R1 ${NSIS_MAX_STRLEN} - 1
command_fill:
  StrCpy $HelperCommand "$HelperCommand-x"
  StrLen $R0 $HelperCommand
  IntCmp $R0 $R1 command_filled command_fill command_filled
command_filled:
  Call IsBoundedCommand
  Pop $0
  StrCmpS $0 "false" +3
  StrCpy $Failure "command_length: truncated command accepted"
  Goto fixture_failed
  WriteINIStr "$Evidence" "invalid_paths" "command_length" "rejected"
  IntOp $Passed $Passed + 1

  !insertmacro ResultFixture committed committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AssertResult 0
  !insertmacro ResultFixture committed_warning committed_warning activated_without_data_migration 10 "${CANDIDATE}" "committed_launch_failed"
  !insertmacro AssertResult 10
  !insertmacro ResultFixture rolled_back rolled_back rolled_back 20 "${CURRENT}" "synthetic_precommit_failure"
  !insertmacro AssertResult 20
  !insertmacro ResultFixture blocked blocked blocked 2 "${CURRENT}" "synthetic_cold_stop_failed"
  !insertmacro AssertResult 2
  !insertmacro ResultFixture rejected rejected "" 2 "${CURRENT}" "synthetic_scope_changed"
  !insertmacro AssertResult 2
  !insertmacro ResultFixture uncertain uncertain replacing_program 30 "${CURRENT}" "synthetic_unknown"
  !insertmacro AssertResult 30
  !insertmacro ResultFixture wrong_phase committed blocked 0 "${CANDIDATE}" ""
  !insertmacro AssertResult 30
  !insertmacro ResultFixture wrong_active committed activated_without_data_migration 0 "${CURRENT}" ""
  !insertmacro AssertResult 30
  !insertmacro ResultFixture bad_session committed activated_without_data_migration 0 "${CANDIDATE}" ""
  WriteINIStr "$ResultUI" "result" "session_id" "not-a-session"
  !insertmacro AssertResult 30
  !insertmacro ResultFixture wrong_exit committed activated_without_data_migration 2 "${CANDIDATE}" ""
  !insertmacro AssertResult 30
  !insertmacro ResultFixture rollback_exit_zero rolled_back rolled_back 0 "${CURRENT}" "synthetic_failure"
  !insertmacro AssertResult 30
  !insertmacro ResultFixture warning_exit_zero committed_warning activated_without_data_migration 0 "${CANDIDATE}" "committed_launch_failed"
  !insertmacro AssertResult 30
  !insertmacro ResultFixture blocked_but_committed blocked activated_without_data_migration 2 "${CANDIDATE}" "synthetic_wrong_outcome"
  !insertmacro AssertResult 30
  !insertmacro ResultFixture wrong_candidate committed activated_without_data_migration 0 "${CANDIDATE}" ""
  WriteINIStr "$ResultUI" "result" "candidate_build_id" "${CURRENT}"
  !insertmacro AssertResult 30
  !insertmacro ResultFixture wrong_current committed activated_without_data_migration 0 "${CANDIDATE}" ""
  WriteINIStr "$ResultUI" "result" "current_build_id" "${CANDIDATE}"
  !insertmacro AssertResult 30
  !insertmacro ResultFixture wrong_schema committed activated_without_data_migration 0 "${CANDIDATE}" ""
  WriteINIStr "$ResultUI" "result" "schema_version" "2"
  !insertmacro AssertResult 30
  !insertmacro ResultFixture warning_without_cause committed_warning activated_without_data_migration 10 "${CANDIDATE}" ""
  !insertmacro AssertResult 30
  !insertmacro ResultFixture committed_with_cause committed activated_without_data_migration 0 "${CANDIDATE}" "synthetic_unclassified_warning"
  !insertmacro AssertResult 30
  !insertmacro ResultFixture rollback_wrong_active rolled_back rolled_back 20 "${CANDIDATE}" "synthetic_failure"
  !insertmacro AssertResult 30
  StrCpy $TestCase "missing_projection"
  StrCpy $ResultUI "${EVIDENCE_ROOT}\nonexistent-projection.ini"
  !insertmacro AssertResult 30

  !insertmacro ResultFixture automatic_retained committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  !insertmacro AssertResult 0
  !insertmacro AssertTitle "更新成功"
  StrCmpS $ResultText "受保护的数据与本次恢复点已保留。$\r$\nProtected data and the new recovery point were kept." +3
  StrCpy $Failure "Automatic success did not use the concise user-facing result."
  Goto fixture_failed
  !insertmacro ResultFixture automatic_missing_cleanup committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AssertResult 30
  !insertmacro ResultFixture automatic_cleaned committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult cleaned committed true
  !insertmacro AssertResult 30
  !insertmacro ResultFixture automatic_cleanup_failed committed_warning activated_without_data_migration 10 "${CANDIDATE}" "installer.backup_cleanup_failed"
  !insertmacro AutomaticResult cleanup_failed committed true
  !insertmacro AssertResult 30
  !insertmacro ResultFixture automatic_launch_failed committed_warning activated_without_data_migration 10 "${CANDIDATE}" "maintenance.committed_launch_failed"
  !insertmacro AutomaticResult retained committed false
  !insertmacro AssertResult 10
  !insertmacro AssertTitle "新版本已激活，启动失败 / Updated; launch failed"
  !insertmacro ResultFixture automatic_pending_failed committed_warning activated_without_data_migration 10 "${CANDIDATE}" "maintenance.committed_pending_cleanup_failed"
  !insertmacro AutomaticResult retained committed false
  !insertmacro AssertResult 10
  !insertmacro AssertTitle "更新已完成，有事项需要处理"
  !insertmacro ResultFixture automatic_rollback rolled_back rolled_back 20 "${CURRENT}" "synthetic_precommit_failure"
  !insertmacro AutomaticResult retained rolled_back false
  !insertmacro AssertResult 20
  !insertmacro ResultFixture automatic_rollback_unproved rolled_back rolled_back 20 "${CURRENT}" "synthetic_precommit_failure"
  !insertmacro AutomaticResult retained incomplete false
  !insertmacro AssertResult 30
  !insertmacro ResultFixture automatic_recovery_incomplete uncertain replacing_program 30 "${CURRENT}" "synthetic_recovery_failure"
  !insertmacro AutomaticResult retained incomplete false
  !insertmacro AssertResult 30
  !insertmacro AssertTitle "更新失败，未能完整恢复"
  !insertmacro ResultFixture automatic_bad_cleanup committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult unknown committed true
  !insertmacro AssertResult 30
  !insertmacro ResultFixture automatic_rejected rejected "" 2 "${CURRENT}" "synthetic_scope_changed"
  !insertmacro AutomaticResult not_requested original_not_replaced false
  WriteINIStr "$ResultUI" "result" "retained_result_path" ""
  !insertmacro AssertResult 2

  !insertmacro RetentionFixture prior_backup 1 "${SESSION}" "${CURRENT}" "C:\fixture\备份" "C:\fixture\old-slot" 0 true
  !insertmacro RetentionFixture prior_backup_no_slot 1 "${SESSION}" "${CURRENT}" "C:\fixture\备份" "" 0 true
  !insertmacro RetentionFixture p17_recovery_offer 1 "${SESSION}" "${CURRENT}" "C:\fixture\backup" "C:\fixture\old-slot" 1 true
  !insertmacro RetentionFixture p17_risk_omitted 1 "${SESSION}" "${CURRENT}" "C:\fixture\backup" "C:\fixture\old-slot" "" false
  !insertmacro RetentionFixture missing_retention_gate "" "${SESSION}" "${CURRENT}" "C:\fixture\backup" "" 0 false
  !insertmacro RetentionFixture contradictory_offer 0 "${SESSION}" "${CURRENT}" "C:\fixture\backup" "" 0 false
  !insertmacro RetentionFixture bad_retention_digest 1 "not-a-digest" "${CURRENT}" "C:\fixture\backup" "" 0 false
  !insertmacro RetentionFixture missing_retention_path 1 "${SESSION}" "${CURRENT}" "" "" 0 false
  !insertmacro PreservationFixture no_preservation_flag 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 "" "" false
  !insertmacro PreservationFixture unexpected_destination 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 0 "C:\backup\.r\old" false
  !insertmacro PreservationFixture missing_destination 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 1 "" false
  !insertmacro PreservationFixture missing_protected_slot 1 "${SESSION}" "${CURRENT}" "C:\backup" "" 0 1 "C:\backup\.r\old" false
  !insertmacro PreservationFixture conflicting_p17 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 1 1 "C:\backup\.r\old" false
  !insertmacro PreservationFixture same_destination 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 1 "C:\OLD" false
  !insertmacro RetentionDetailedFixture preserve_warning 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 0 1 "C:\backup\old-program\.r\old" true
  !insertmacro RetentionDetailedFixture missing_warning_flag 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 0 "" "" false
  !insertmacro PreservationFixture preserve_protected 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 1 "C:\backup\.r\old" true
  !insertmacro RetentionDetailedFixture combined_p17_conflict 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 1 1 1 "C:\backup\old-program\.r\old" false
  !insertmacro RetentionDetailedFixture combined_invalid_local_flag 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 2 1 "C:\backup\old-program\.r\old" false
  !insertmacro RetentionDetailedFixture combined_invalid_warning_flag 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 1 2 "C:\backup\old-program\.r\old" false
  !insertmacro RetentionDetailedFixture combined_no_retention_offer 0 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 1 1 "C:\backup\old-program\.r\old" false
  !insertmacro RetentionDetailedFixture combined_missing_slot 1 "${SESSION}" "${CURRENT}" "C:\backup" "" 0 1 1 "C:\backup\old-program\.r\old" false
  !insertmacro RetentionDetailedFixture combined_missing_destination 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 1 1 "" false
  !insertmacro RetentionDetailedFixture preserve_local_and_warning 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 1 1 "C:\backup\old-program\.r\old" true
  !insertmacro ResultFixture unapproved_preservation committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement" "retained_protected"
  !insertmacro AssertResult 30
  StrCpy $ConfirmedRetentionDigest "${CANDIDATE}"
  !insertmacro ResultFixture stale_preservation_digest committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement" "retained_protected"
  !insertmacro AssertResult 30
  StrCpy $ConfirmedRetentionDigest "${SESSION}"
  !insertmacro ResultFixture approved_preservation committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement" "retained_protected"
  !insertmacro AssertResult 0
  !insertmacro ResultFixture protected_retired committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement" "retired"
  !insertmacro AssertResult 30
  !insertmacro RetentionFixture ordinary_again 1 "${SESSION}" "${CURRENT}" "C:\backup" "C:\old" 0 true
  !insertmacro ResultFixture unexpected_preservation committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement" "retained_protected"
  !insertmacro AssertResult 30
  StrCpy $ConfirmedRetentionDigest ""

  !insertmacro ResultFixture unapproved_retirement committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement" "retired"
  !insertmacro AssertResult 30
  StrCpy $ConfirmedRetentionDigest "${SESSION}"
  !insertmacro ResultFixture approved_retirement committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement" "retired"
  !insertmacro AssertResult 0
  !insertmacro ResultFixture approved_retirement_warning committed_warning activated_without_data_migration 10 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement" "retained_warning"
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement_error_code" "maintenance.synthetic_retirement_warning"
  WriteINIStr "$ResultUI" "result" "retirement_diagnostic_phase" "qualify_prior_backup"
  WriteINIStr "$ResultUI" "result" "retirement_diagnostic_code" "native_file.conflict"
  WriteINIStr "$ResultUI" "result" "retirement_diagnostic_os_error" "32"
  !insertmacro AssertResult 10
  !insertmacro AssertTitle "更新成功，旧备份替换未完成 / Updated; backup warning"
  StrCmpS $ResultRetirementDiagnosticPhase "qualify_prior_backup" 0 retirement_diagnostic_failed
  StrCmpS $ResultRetirementDiagnosticCode "native_file.conflict" 0 retirement_diagnostic_failed
  StrCmpS $ResultRetirementDiagnosticOsError "32" 0 retirement_diagnostic_failed
  !insertmacro ResultFixture retained_prior_warning_without_diagnostic committed_warning activated_without_data_migration 10 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement" "retained_warning"
  WriteINIStr "$ResultUI" "result" "prior_backup_retirement_error_code" "maintenance.synthetic_retirement_warning"
  !insertmacro AssertResult 10
  StrCmpS $ResultRetirementDiagnosticPhase "" 0 retirement_diagnostic_failed
  StrCmpS $ResultRetirementDiagnosticCode "" 0 retirement_diagnostic_failed
  StrCmpS $ResultRetirementDiagnosticOsError "" 0 retirement_diagnostic_failed
  !insertmacro ResultFixture unreported_retirement committed activated_without_data_migration 0 "${CANDIDATE}" ""
  !insertmacro AutomaticResult retained committed true
  !insertmacro AssertResult 30
  !insertmacro ResultFixture stale_retention_approval rejected "" 2 "${CURRENT}" "maintenance.retention_approval_changed"
  !insertmacro AutomaticResult not_requested original_not_replaced false
  !insertmacro AssertResult 2
  !insertmacro AssertTitle "旧备份需重新确认 / Review backup again"

  !insertmacro SetupRecoveryResult committed 0 0 "已完成已提交切换的收尾"
  !insertmacro SetupRecoveryResult retained 10 10 "已收尾，旧材料仍保留"
  !insertmacro SetupRecoveryResult rolled_back 20 20 "未提交的切换已恢复"
  !insertmacro SetupRecoveryResult declined 3 3 "已取消恢复"
  !insertmacro SetupRecoveryResult refused 2 2 "未满足恢复条件"
  !insertmacro SetupRecoveryResult uncertain 30 30 "未能确认本次恢复结果"
  !insertmacro SetupRecoveryResult unknown 87 30 "未能确认本次恢复结果"

  WriteINIStr "$Evidence" "fixture" "passed" "$Passed"
  WriteINIStr "$Evidence" "fixture" "status" "passed"
  SetErrorLevel 0
  Goto fixture_done
retirement_diagnostic_failed:
  StrCpy $Failure "retirement_diagnostic_projection"
  Goto fixture_failed
fixture_refuse:
  SetErrorLevel 90
  Goto fixture_done
fixture_failed:
  WriteINIStr "$Evidence" "fixture" "status" "failed"
  WriteINIStr "$Evidence" "fixture" "failure" "$Failure"
  WriteINIStr "$Evidence" "fixture" "passed_before_failure" "$Passed"
  SetErrorLevel 91
fixture_done:
SectionEnd
!endif
