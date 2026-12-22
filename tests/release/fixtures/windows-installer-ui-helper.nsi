; Inert child for the actual wrapper UI fixture. Never installs or reads real Data.
Unicode true
RequestExecutionLevel user
SilentInstall silent
Name "YiChen inert installer UI helper"
OutFile "${OUTPUT_EXE}"
!include "FileFunc.nsh"
!include "WordFunc.nsh"

Var Command
Var Parameters
Var Target
Var Projection
Var Report
Var Control
Var ProgressOutput
Var ProgressStage
Var LastProgressStage

Section
  ${GetParameters} $Parameters
  ${WordFind} "$Parameters" " " "+1" $Command
  FileOpen $0 "${EVIDENCE_ROOT}\commands.txt" a
  FileSeek $0 0 END
  FileWrite $0 "$Command$\r$\n"
  FileClose $0
  FileOpen $0 "${EVIDENCE_ROOT}\raw-arguments.txt" a
  FileSeek $0 0 END
  FileWrite $0 "cmdline=$CMDLINE$\r$\n"
  FileWrite $0 "parameters=$Parameters$\r$\n"
  FileWrite $0 "command=$Command$\r$\n"
  FileClose $0
  StrCmpS $Command "installer-update" 0 fixture_wait
  ${GetOptions} $Parameters "--progress-output " $ProgressOutput
  FileOpen $0 "$ProgressOutput" w
  FileWriteUTF16LE /BOM $0 "[progress]$\r$\nschema_version=1$\r$\nstage=checking$\r$\n"
  FileClose $0
  ; A host-controlled marker keeps one helper alive while its parent UI is probed.
  ; No helper is ever killed, even when a fixture assertion fails.
fixture_wait:
  StrCmp $ProgressOutput "" fixture_hold
  ReadINIStr $ProgressStage "${EVIDENCE_ROOT}\stage.ini" "fixture" "stage"
  StrCmp $ProgressStage "" fixture_hold
  StrCmpS $ProgressStage $LastProgressStage fixture_hold
  WriteINIStr "$ProgressOutput" "progress" "stage" "$ProgressStage"
  StrCpy $LastProgressStage $ProgressStage
fixture_hold:
  IfFileExists "${EVIDENCE_ROOT}\hold-$Command" 0 fixture_continue
  Sleep 100
  Goto fixture_wait
fixture_continue:
  StrCmpS $Command "prepare-installer-cpu-data" fixture_dependency
  StrCmpS $Command "check-dependencies" fixture_dependency
  StrCmpS $Command "installer-preview" fixture_preview
  StrCmpS $Command "installer-update" fixture_update
  SetErrorLevel 0
  Goto fixture_done
fixture_dependency:
  StrCmpS $Command "check-dependencies" 0 fixture_report_ready
  IfFileExists "${EVIDENCE_ROOT}\dependency-timeout" fixture_dependency_timeout
fixture_report_ready:
  ${GetOptions} $Parameters "--installer-report " $Report
  FileOpen $0 "$Report" w
  FileWriteUTF16LE /BOM $0 "Synthetic dependency report; no product files checked.$\r$\n"
  FileClose $0
  SetErrorLevel 0
  Goto fixture_done
fixture_dependency_timeout:
  StrCpy $1 "maintenance.dependencies.inspection_timeout"
  Goto fixture_rejected_stdout
fixture_preview:
  IfFileExists "${EVIDENCE_ROOT}\reject-preview" 0 fixture_preview_ready
  StrCpy $1 "installer.synthetic_preview_rejected"
fixture_rejected_stdout:
  System::Call 'kernel32::GetStdHandle(i -11) p.r0'
  StrLen $2 $1
  System::Call 'kernel32::WriteFile(p r0, m r1, i r2, *i .r3, p 0) i.r4'
  StrCmp $4 "0" fixture_stdout_failed
  StrCmp $3 $2 0 fixture_stdout_failed
  SetErrorLevel 2
  Goto fixture_done
fixture_stdout_failed:
  SetErrorLevel 83
  Goto fixture_done
fixture_preview_ready:
  ${GetOptions} $Parameters "--installation-root " $Target
  ${GetOptions} $Parameters "--ui-output " $Projection
  ${GetOptions} $Parameters "--receipt " $Control
  FileOpen $0 "$Control" w
  FileWrite $0 "synthetic receipt only"
  FileClose $0
  FileOpen $0 "$Projection" w
  FileWriteUTF16LE /BOM $0 "[preview]$\r$\n"
  FileClose $0
  WriteINIStr "$Projection" "preview" "schema_version" "1"
  WriteINIStr "$Projection" "preview" "ready" "true"
  WriteINIStr "$Projection" "preview" "scope" "whole_release_program_only"
  WriteINIStr "$Projection" "preview" "installation_root" "$Target"
  WriteINIStr "$Projection" "preview" "data_root" "$Target\data"
  WriteINIStr "$Projection" "preview" "backup_root" "$Target\.yu"
  WriteINIStr "$Projection" "preview" "backup_mode" "installation_temporary"
  WriteINIStr "$Projection" "preview" "backup_format" "full_tree_v1"
  WriteINIStr "$Projection" "preview" "browser_data_disposition" "legacy"
  WriteINIStr "$Projection" "preview" "installation_layout" "flat_default_data"
  WriteINIStr "$Projection" "preview" "current_version" "0.0.0-fixture"
  WriteINIStr "$Projection" "preview" "candidate_version" "0.1.0-fixture"
  WriteINIStr "$Projection" "preview" "current_build_id" "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  WriteINIStr "$Projection" "preview" "candidate_build_id" "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
  WriteINIStr "$Projection" "preview" "retention_required" "0"
  WriteINIStr "$Projection" "preview" "retention_removes_p17_recovery" "0"
  WriteINIStr "$Projection" "preview" "retention_preserves_local_023_to_024_recovery" "0"
  WriteINIStr "$Projection" "preview" "retention_preserves_unresolved_cleanup" "0"
  WriteINIStr "$Projection" "preview" "retention_preserved_program_path" ""
  SetErrorLevel 0
  Goto fixture_done
fixture_update:
  ${GetOptions} $Parameters "--ui-output " $Projection
  FileOpen $0 "$Projection" w
  FileWriteUTF16LE /BOM $0 "[result]$\r$\n"
  FileClose $0
  WriteINIStr "$Projection" "result" "schema_version" "1"
  WriteINIStr "$Projection" "result" "outcome" "committed"
  WriteINIStr "$Projection" "result" "phase" "activated_without_data_migration"
  WriteINIStr "$Projection" "result" "session_id" "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
  WriteINIStr "$Projection" "result" "journal_path" "${EVIDENCE_ROOT}\synthetic-journal-not-a-transaction.json"
  WriteINIStr "$Projection" "result" "current_build_id" "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  WriteINIStr "$Projection" "result" "candidate_build_id" "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
  WriteINIStr "$Projection" "result" "active_build_id" "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
  WriteINIStr "$Projection" "result" "backup_cleanup" "retained"
  WriteINIStr "$Projection" "result" "prior_backup_retirement" "not_requested"
  WriteINIStr "$Projection" "result" "recovery_status" "committed"
  WriteINIStr "$Projection" "result" "application_started" "true"
  WriteINIStr "$Projection" "result" "retained_result_path" "${EVIDENCE_ROOT}\synthetic-result-not-a-transaction.json"
  SetErrorLevel 0
fixture_done:
SectionEnd
