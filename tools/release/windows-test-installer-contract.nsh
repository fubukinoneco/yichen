!ifndef YICHEN_INSTALLER_CONTRACT_INCLUDED
!define YICHEN_INSTALLER_CONTRACT_INCLUDED
!include "TextFunc.nsh"
!define INSTALLER_REPLACE_RETAINED_BACKUP_ARG " --replace-retained-backup "
!define INSTALLER_WAIVE_P17_RECOVERY_ARG " --waive-p17-recovery "

Var DiagnosticPath
Var DiagnosticHandle
Var DiagnosticFailed
Var DiagnosticNumber
Var DiagnosticBytes
Var DiagnosticText
Var DiagnosticStage
Var DiagnosticStatus
Var DiagnosticExit
Var DiagnosticCode
Var DiagnosticCodeSource
Var DiagnosticValue
Var DiagnosticOutput
Var PreviewBackupMode
Var PreviewRetentionRequired
Var PreviewRetentionDigest
Var PreviewRetentionVersion
Var PreviewRetentionBuild
Var PreviewRetentionPath
Var PreviewRetentionSlot
Var PreviewP17RecoveryRisk
Var PreviewPreservesLocalRecovery
Var PreviewPreservesWarning
Var PreviewPreservesBackup
Var PreviewPreservedProgramPath
Var ConfirmedRetentionDigest
Var ResultBackupCleanup
Var ResultBackupCleanupError
Var ResultPriorBackupRetirement
Var ResultPriorBackupRetirementError
Var ResultRetirementDiagnosticPhase
Var ResultRetirementDiagnosticCode
Var ResultRetirementDiagnosticOsError
Var ResultPreservationError
Var ResultRecoveryStatus
Var ResultRetainedPath
Var ResultApplicationStarted
Var ResultDetailText
Var DependencyReportSummary

; Observation must preserve the branch's registers and NSIS error flag.
!macro DiagnosticSave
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
  StrCpy $9 "0"
  IfErrors 0 +2
  StrCpy $9 "1"
  ClearErrors
!macroend

!macro DiagnosticRestore
  StrCmp $9 "1" 0 +3
  SetErrors
  Goto +2
  ClearErrors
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

!macro DiagnosticEvent STAGE STATUS EXIT CODE SOURCE
  Push "${STAGE}"
  Push "${STATUS}"
  Push "${EXIT}"
  Push "${CODE}"
  Push "${SOURCE}"
  Call RecordDiagnosticEvent
!macroend

!macro DiagnosticHelper STAGE OUTPUT
  Push "${STAGE}"
  Push "${OUTPUT}"
  Call RecordHelperDiagnostic
!macroend

Function ReadDiagnosticOption
  !insertmacro DiagnosticSave
  StrCpy $DiagnosticPath ""
  ; FileFunc GetOptions skips wholly quoted argv tokens produced by normal spawn APIs.
  System::Call 'kernel32::GetCommandLineW() p.r0'
  System::Call 'shell32::CommandLineToArgvW(p r0, *i .r1) p.r2'
  StrCmp $2 "0" diagnostic_option_done
  StrCpy $3 "1"
  StrCpy $4 $2
  StrCpy $7 "0"
diagnostic_option_next:
  IntCmp $3 $1 diagnostic_option_free 0 diagnostic_option_free
  System::Int64Op $4 + ${NSIS_PTR_SIZE}
  Pop $4
  System::Call '*$4(p .r5)'
  ; Check the original wide argument before copying, never a truncated pathname.
  System::Call 'kernel32::lstrlenW(p r5) i.r8'
  IntCmp $8 ${NSIS_MAX_STRLEN} diagnostic_option_invalid 0 diagnostic_option_invalid
  System::Call 'kernel32::lstrcpynW(w .r6, p r5, i ${NSIS_MAX_STRLEN}) p'
  StrCpy $0 $6 3
  StrCmpS $0 "/D=" diagnostic_option_free
  StrCpy $0 $6 12
  StrCmp $0 "/DIAGNOSTIC=" 0 diagnostic_option_continue
  IntOp $7 $7 + 1
  StrCmp $7 "1" 0 diagnostic_option_invalid
  StrCpy $DiagnosticPath $6 "" 12
diagnostic_option_continue:
  IntOp $3 $3 + 1
  Goto diagnostic_option_next
diagnostic_option_invalid:
  StrCpy $DiagnosticPath ""
diagnostic_option_free:
  System::Call 'kernel32::LocalFree(p r2) p'
diagnostic_option_done:
  !insertmacro DiagnosticRestore
FunctionEnd

Function CloseDiagnostic
  !insertmacro DiagnosticSave
  StrCmp $DiagnosticHandle "0" diagnostic_close_done
  StrCmp $DiagnosticHandle "" diagnostic_close_done
  System::Call 'kernel32::CloseHandle(p $DiagnosticHandle) i.r0'
  StrCpy $DiagnosticHandle "0"
diagnostic_close_done:
  !insertmacro DiagnosticRestore
FunctionEnd

Function WriteDiagnosticText
  !insertmacro DiagnosticSave
  StrCmp $DiagnosticHandle "0" diagnostic_write_done
  StrCmp $DiagnosticFailed "1" diagnostic_write_done
  StrLen $0 $DiagnosticText
  IntOp $0 $0 * 2
  IntOp $3 $DiagnosticBytes + $0
  IntCmp $3 131072 0 0 diagnostic_write_failed
  ; System's p is a HANDLE; w is UTF-16. Never mix this with NSIS FileOpen.
  System::Call 'kernel32::WriteFile(p $DiagnosticHandle, w "$DiagnosticText", i r0, *i .r1, p 0) i.r2'
  StrCmp $2 "0" diagnostic_write_failed
  StrCmp $1 $0 0 diagnostic_write_failed
  System::Call 'kernel32::FlushFileBuffers(p $DiagnosticHandle) i.r2'
  StrCmp $2 "0" diagnostic_write_failed
  StrCpy $DiagnosticBytes $3
  Goto diagnostic_write_done
diagnostic_write_failed:
  StrCpy $DiagnosticFailed "1"
  Call CloseDiagnostic
diagnostic_write_done:
  !insertmacro DiagnosticRestore
FunctionEnd

Function OpenDiagnostic
  !insertmacro DiagnosticSave
  StrCpy $DiagnosticHandle "0"
  StrCpy $DiagnosticFailed "0"
  StrCpy $DiagnosticNumber "0"
  StrCpy $DiagnosticBytes "2"
  StrCmp $DiagnosticPath "" diagnostic_open_done
  StrCpy $7 "0"
  ; Pin every parent without write/delete sharing until CREATE_NEW has bound the file.
  ; OPEN_REPARSE_POINT plus the attributes check rejects junctions, not their targets.
  StrCpy $0 $DiagnosticPath 2 1
  StrCmp $0 ":\" diagnostic_drive_check
  StrCmp $0 ":/" 0 diagnostic_open_unavailable
diagnostic_drive_check:
  StrCpy $0 $DiagnosticPath 1
  StrCpy $1 "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
  StrCpy $2 "0"
diagnostic_drive_loop:
  StrCpy $3 $1 1 $2
  StrCmp $3 "" diagnostic_open_unavailable
  StrCmpS $0 $3 diagnostic_drive_ready
  IntOp $2 $2 + 1
  Goto diagnostic_drive_loop
diagnostic_drive_ready:
  StrCpy $4 "$0:\"
  System::Call 'kernel32::GetDriveTypeW(w r4) i.r1'
  StrCmp $1 "2" diagnostic_local_drive
  StrCmp $1 "3" diagnostic_local_drive
  StrCmp $1 "6" 0 diagnostic_open_unavailable
diagnostic_local_drive:
  StrCpy $5 ""
  StrCpy $6 "3"
  Goto diagnostic_parent_open
diagnostic_path_character:
  StrCpy $1 $DiagnosticPath 1 $6
  StrCmp $1 "" diagnostic_path_leaf
  StrCmpS $1 "\" diagnostic_path_component
  StrCmpS $1 "/" diagnostic_path_component
  StrCmpS $1 ":" diagnostic_open_unavailable
  StrCmpS $1 '$\"' diagnostic_open_unavailable
  StrCmpS $1 "$\r" diagnostic_open_unavailable
  StrCmpS $1 "$\n" diagnostic_open_unavailable
  StrCmpS $1 "$\t" diagnostic_open_unavailable
  StrCmpS $1 "?" diagnostic_open_unavailable
  StrCmpS $1 "*" diagnostic_open_unavailable
  StrCmpS $1 "|" diagnostic_open_unavailable
  StrCmpS $1 "<" diagnostic_open_unavailable
  StrCmpS $1 ">" diagnostic_open_unavailable
  StrCpy $5 "$5$1"
  IntOp $6 $6 + 1
  Goto diagnostic_path_character
diagnostic_path_component:
  StrCpy $8 "parent"
  Goto diagnostic_component_check
diagnostic_path_leaf:
  StrCpy $8 "leaf"
diagnostic_component_check:
  StrCmp $5 "" diagnostic_open_unavailable
  StrCpy $1 $5 1 -1
  StrCmpS $1 "." diagnostic_open_unavailable
  StrCmpS $1 " " diagnostic_open_unavailable
  ; DOS aliases remain reserved before an extension (including "nul .txt").
  StrCpy $2 ""
  StrCpy $3 "0"
diagnostic_component_base:
  StrCpy $1 $5 1 $3
  StrCmp $1 "" diagnostic_component_trim
  StrCmpS $1 "." diagnostic_component_trim
  StrCpy $2 "$2$1"
  IntOp $3 $3 + 1
  Goto diagnostic_component_base
diagnostic_component_trim:
  StrCpy $1 $2 1 -1
  StrCmpS $1 " " 0 diagnostic_component_reserved
  StrCpy $2 $2 -1
  Goto diagnostic_component_trim
diagnostic_component_reserved:
  StrCmp $2 "CON" diagnostic_open_unavailable
  StrCmp $2 "PRN" diagnostic_open_unavailable
  StrCmp $2 "AUX" diagnostic_open_unavailable
  StrCmp $2 "NUL" diagnostic_open_unavailable
  StrCmp $2 "CONIN$$" diagnostic_open_unavailable
  StrCmp $2 "CONOUT$$" diagnostic_open_unavailable
  StrLen $3 $2
  StrCmp $3 "4" 0 diagnostic_component_ready
  StrCpy $1 $2 3
  StrCmp $1 "COM" diagnostic_component_numbered_device
  StrCmp $1 "LPT" 0 diagnostic_component_ready
diagnostic_component_numbered_device:
  StrCpy $1 $2 1 3
  StrCmpS $1 "1" diagnostic_open_unavailable
  StrCmpS $1 "2" diagnostic_open_unavailable
  StrCmpS $1 "3" diagnostic_open_unavailable
  StrCmpS $1 "4" diagnostic_open_unavailable
  StrCmpS $1 "5" diagnostic_open_unavailable
  StrCmpS $1 "6" diagnostic_open_unavailable
  StrCmpS $1 "7" diagnostic_open_unavailable
  StrCmpS $1 "8" diagnostic_open_unavailable
  StrCmpS $1 "9" diagnostic_open_unavailable
  StrCmpS $1 "¹" diagnostic_open_unavailable
  StrCmpS $1 "²" diagnostic_open_unavailable
  StrCmpS $1 "³" diagnostic_open_unavailable
diagnostic_component_ready:
  StrCpy $4 "$4$5"
  StrCpy $5 ""
  StrCmp $8 "leaf" diagnostic_create
  IntOp $6 $6 + 1
diagnostic_parent_open:
  System::Call 'kernel32::CreateFileW(w r4, i 0x80, i 1, p 0, i 3, i 0x02200000, p 0) p.r0'
  StrCmp $0 "-1" diagnostic_open_unavailable
  StrCmp $0 "0" diagnostic_open_unavailable
  Push $0
  IntOp $7 $7 + 1
  System::Call 'kernel32::GetFileType(p r0) i.r1'
  StrCmp $1 "1" 0 diagnostic_open_unavailable
  System::Call 'kernel32::GetFileAttributesW(w r4) i.r1'
  IntOp $1 $1 & 0x410
  StrCmp $1 "16" 0 diagnostic_open_unavailable
  StrCpy $1 $4 1 -1
  StrCmpS $1 "\" +2
  StrCpy $4 "$4\"
  Goto diagnostic_path_character
diagnostic_create:
  ; CREATE_NEW, write-only, read sharing. Keep this sole handle until completion.
  System::Call 'kernel32::CreateFileW(w r4, i 0x40000000, i 1, p 0, i 1, i 0x00200080, p 0) p.r0'
  StrCmp $0 "-1" diagnostic_open_unavailable
  StrCmp $0 "0" diagnostic_open_unavailable
  StrCpy $DiagnosticHandle $0
  System::Call 'kernel32::GetFileType(p $DiagnosticHandle) i.r1'
  StrCmp $1 "1" 0 diagnostic_open_failed
  ; *i supplies a little-endian integer buffer; only its BOM's two bytes are written.
  System::Call 'kernel32::WriteFile(p $DiagnosticHandle, *i 0xFEFF, i 2, *i .r1, p 0) i.r2'
  StrCmp $2 "0" diagnostic_open_failed
  StrCmp $1 "2" 0 diagnostic_open_failed
  System::Call 'kernel32::GetCurrentProcessId() i.r0'
  StrCpy $DiagnosticText "[diagnostic]$\r$\nschema_version=1$\r$\npid=$0$\r$\nevidence_role=observation_only$\r$\n"
  Call WriteDiagnosticText
  Goto diagnostic_parent_close
diagnostic_open_unavailable:
  StrCpy $DiagnosticFailed "1"
  DetailPrint "installer.diagnostic_unavailable: business checks are unchanged."
  Goto diagnostic_parent_close
diagnostic_open_failed:
  StrCpy $DiagnosticFailed "1"
  Call CloseDiagnostic
diagnostic_parent_close:
  StrCmp $7 "0" diagnostic_open_done
  Pop $0
  System::Call 'kernel32::CloseHandle(p r0) i.r1'
  IntOp $7 $7 - 1
  Goto diagnostic_parent_close
diagnostic_open_done:
  !insertmacro DiagnosticRestore
FunctionEnd

Function SanitizeDiagnosticToken
  !insertmacro DiagnosticSave
  StrLen $0 $DiagnosticValue
  IntCmp $0 128 0 0 diagnostic_token_invalid
  StrCpy $0 "0"
diagnostic_token_next:
  StrCpy $1 $DiagnosticValue 1 $0
  StrCmp $1 "" diagnostic_token_done
  StrCpy $2 "0"
diagnostic_token_character:
  StrCpy $3 "abcdefghijklmnopqrstuvwxyz0123456789_.-" 1 $2
  StrCmp $3 "" diagnostic_token_invalid
  StrCmpS $1 $3 diagnostic_token_character_ready
  IntOp $2 $2 + 1
  Goto diagnostic_token_character
diagnostic_token_character_ready:
  IntOp $0 $0 + 1
  Goto diagnostic_token_next
diagnostic_token_invalid:
  StrCpy $DiagnosticValue "unclassified"
diagnostic_token_done:
  !insertmacro DiagnosticRestore
FunctionEnd

Function RecordDiagnosticEvent
  Pop $DiagnosticCodeSource
  Pop $DiagnosticCode
  Pop $DiagnosticExit
  Pop $DiagnosticStatus
  Pop $DiagnosticStage
  !insertmacro DiagnosticSave
  StrCmp $DiagnosticHandle "0" diagnostic_event_done
  StrCmp $DiagnosticFailed "1" diagnostic_event_done
  IntOp $DiagnosticNumber $DiagnosticNumber + 1
  IntCmp $DiagnosticNumber 128 0 0 diagnostic_event_limit
  StrCpy $DiagnosticValue $DiagnosticStage
  Call SanitizeDiagnosticToken
  StrCpy $DiagnosticStage $DiagnosticValue
  StrCpy $DiagnosticValue $DiagnosticStatus
  Call SanitizeDiagnosticToken
  StrCpy $DiagnosticStatus $DiagnosticValue
  StrCpy $DiagnosticValue $DiagnosticExit
  Call SanitizeDiagnosticToken
  StrCpy $DiagnosticExit $DiagnosticValue
  ; Wrapper transport codes are not child exit codes.
  StrCpy $0 $DiagnosticExit 10
  StrCmpS $0 "installer." 0 +2
  StrCpy $DiagnosticExit "error"
  StrCpy $DiagnosticValue $DiagnosticCode
  Call SanitizeDiagnosticToken
  StrCpy $DiagnosticCode $DiagnosticValue
  StrCpy $DiagnosticValue $DiagnosticCodeSource
  Call SanitizeDiagnosticToken
  StrCpy $DiagnosticCodeSource $DiagnosticValue
  StrCmpS $DiagnosticCode "unclassified" 0 +2
  StrCpy $DiagnosticCodeSource "unclassified"
  StrCpy $0 "unknown"
  StrCmpS $InstallMode "fresh" 0 +2
  StrCpy $0 "fresh"
  StrCmpS $InstallMode "update" 0 +2
  StrCpy $0 "update"
  StrCmpS $InstallMode "repair" 0 +2
  StrCpy $0 "repair"
  StrCmpS $InstallMode "recover" 0 +2
  StrCpy $0 "recover"
  StrCpy $DiagnosticText "[event_$DiagnosticNumber]$\r$\nstage=$DiagnosticStage$\r$\nstatus=$DiagnosticStatus$\r$\nmode=$0$\r$\nhelper_exit=$DiagnosticExit$\r$\nerror_code=$DiagnosticCode$\r$\ncode_source=$DiagnosticCodeSource$\r$\n"
  Call WriteDiagnosticText
  Goto diagnostic_event_done
diagnostic_event_limit:
  StrCpy $DiagnosticFailed "1"
  Call CloseDiagnostic
diagnostic_event_done:
  !insertmacro DiagnosticRestore
FunctionEnd

Function RecordHelperDiagnostic
  Pop $DiagnosticOutput
  Pop $DiagnosticStage
  !insertmacro DiagnosticSave
  ; The preview page also needs the public refusal code when no diagnostic file was requested.
  StrCmpS $DiagnosticStage "update_preview_helper" diagnostic_helper_classify
  StrCmp $DiagnosticHandle "0" diagnostic_helper_done
diagnostic_helper_classify:
  StrCpy $DiagnosticStatus "passed"
  StrCpy $DiagnosticCode ""
  StrCpy $DiagnosticCodeSource "none"
  StrCmpS $HelperExit "0" diagnostic_helper_record
  StrCpy $DiagnosticStatus "failed"
  StrCmpS $DiagnosticStage "update_helper" 0 +2
  StrCpy $DiagnosticStatus "observed"
  StrCpy $DiagnosticCode "unclassified"
  StrCpy $DiagnosticCodeSource "unclassified"
  StrCpy $1 $HelperExit 10
  StrCmpS $1 "installer." diagnostic_helper_wrapper
  ; Only a leading public code or the explicit JSON error_code field. No free text.
  StrCpy $DiagnosticOutput $DiagnosticOutput 768
  StrCpy $0 "0"
  StrCpy $1 $DiagnosticOutput 12
  StrCmpS $1 "maintenance." diagnostic_helper_code
  StrCpy $1 $DiagnosticOutput 10
  StrCmpS $1 "installer." diagnostic_helper_code
diagnostic_helper_key:
  StrCpy $1 $DiagnosticOutput 12 $0
  StrCmpS $1 '$\"error_code$\"' diagnostic_helper_colon
  StrCpy $1 $DiagnosticOutput 1 $0
  StrCmp $1 "" diagnostic_helper_record
  IntOp $0 $0 + 1
  Goto diagnostic_helper_key
diagnostic_helper_colon:
  IntOp $0 $0 + 12
diagnostic_helper_skip_space:
  StrCpy $1 $DiagnosticOutput 1 $0
  StrCmpS $1 " " diagnostic_helper_space
  StrCmpS $1 "$\r" diagnostic_helper_space
  StrCmpS $1 "$\n" diagnostic_helper_space
  StrCmpS $1 "$\t" diagnostic_helper_space
  StrCmpS $1 ":" diagnostic_helper_quote diagnostic_helper_record
diagnostic_helper_space:
  IntOp $0 $0 + 1
  Goto diagnostic_helper_skip_space
diagnostic_helper_quote:
  IntOp $0 $0 + 1
  StrCpy $1 $DiagnosticOutput 1 $0
  StrCmpS $1 " " diagnostic_helper_quote
  StrCmpS $1 "$\r" diagnostic_helper_quote
  StrCmpS $1 "$\n" diagnostic_helper_quote
  StrCmpS $1 "$\t" diagnostic_helper_quote
  StrCmpS $1 '$\"' 0 diagnostic_helper_record
  IntOp $0 $0 + 1
  StrCpy $1 $DiagnosticOutput 12 $0
  StrCmpS $1 "maintenance." diagnostic_helper_code
  StrCpy $1 $DiagnosticOutput 10 $0
  StrCmpS $1 "installer." 0 diagnostic_helper_record
diagnostic_helper_code:
  StrCpy $4 ""
diagnostic_helper_code_next:
  StrCpy $1 $DiagnosticOutput 1 $0
  StrCmp $1 "" diagnostic_helper_code_done
  StrCpy $2 "0"
diagnostic_helper_code_character:
  StrCpy $3 "abcdefghijklmnopqrstuvwxyz0123456789_." 1 $2
  StrCmp $3 "" diagnostic_helper_code_done
  StrCmpS $1 $3 diagnostic_helper_code_character_ready
  IntOp $2 $2 + 1
  Goto diagnostic_helper_code_character
diagnostic_helper_code_character_ready:
  StrCpy $4 "$4$1"
  StrLen $5 $4
  IntCmp $5 128 0 0 diagnostic_helper_record
  IntOp $0 $0 + 1
  Goto diagnostic_helper_code_next
diagnostic_helper_code_done:
  StrCpy $DiagnosticCode $4
  StrCpy $DiagnosticCodeSource "helper"
  Goto diagnostic_helper_record
diagnostic_helper_wrapper:
  StrCpy $DiagnosticCode $HelperExit
  StrCpy $DiagnosticCodeSource "wrapper"
diagnostic_helper_record:
  StrCmp $DiagnosticHandle "0" diagnostic_helper_done
  !insertmacro DiagnosticEvent "$DiagnosticStage" "$DiagnosticStatus" "$HelperExit" "$DiagnosticCode" "$DiagnosticCodeSource"
diagnostic_helper_done:
  !insertmacro DiagnosticRestore
FunctionEnd

Function FinalizeDiagnostic
  !insertmacro DiagnosticSave
  StrCmp $DiagnosticHandle "0" diagnostic_final_done
  StrCmp $DiagnosticFailed "1" diagnostic_final_close
  StrCpy $DiagnosticValue $ResultExit
  Call SanitizeDiagnosticToken
  StrCpy $DiagnosticText "[final]$\r$\nbusiness_exit=$DiagnosticValue$\r$\nevent_count=$DiagnosticNumber$\r$\ncomplete=true$\r$\n"
  Call WriteDiagnosticText
diagnostic_final_close:
  Call CloseDiagnostic
diagnostic_final_done:
  !insertmacro DiagnosticRestore
FunctionEnd

Function ProbeFreshTargetExists
  Exch $0
  Push $1
  ; A failed attributes query is not proof of absence or permission to install.
  System::Call 'kernel32::GetFileAttributesW(w r0) i.r1'
  StrCpy $0 "unproved"
  StrCmp $1 "-1" +2
  StrCpy $0 "exists"
  Pop $1
  Exch $0
FunctionEnd

Function IsDigest
  Pop $R0
  StrLen $R1 $R0
  StrCmp $R1 "64" 0 digest_invalid
  StrCpy $R1 0
digest_loop:
  StrCpy $R2 $R0 1 $R1
  StrCmpS $R2 "" digest_valid
  StrCmpS $R2 "0" digest_next
  StrCmpS $R2 "1" digest_next
  StrCmpS $R2 "2" digest_next
  StrCmpS $R2 "3" digest_next
  StrCmpS $R2 "4" digest_next
  StrCmpS $R2 "5" digest_next
  StrCmpS $R2 "6" digest_next
  StrCmpS $R2 "7" digest_next
  StrCmpS $R2 "8" digest_next
  StrCmpS $R2 "9" digest_next
  StrCmpS $R2 "a" digest_next
  StrCmpS $R2 "b" digest_next
  StrCmpS $R2 "c" digest_next
  StrCmpS $R2 "d" digest_next
  StrCmpS $R2 "e" digest_next
  StrCmpS $R2 "f" digest_next
  Goto digest_invalid
digest_next:
  IntOp $R1 $R1 + 1
  Goto digest_loop
digest_valid:
  Push "true"
  Return
digest_invalid:
  Push "false"
FunctionEnd

Function IsTransportPath
  Pop $R0
  StrCmp $R0 "" transport_invalid
  StrCpy $R1 0
transport_loop:
  StrCpy $R2 $R0 1 $R1
  StrCmpS $R2 "" transport_valid
  StrCmpS $R2 '$\"' transport_invalid
  StrCmpS $R2 "$\r" transport_invalid
  StrCmpS $R2 "$\n" transport_invalid
  IntOp $R1 $R1 + 1
  Goto transport_loop
transport_valid:
  Push "true"
  Return
transport_invalid:
  Push "false"
FunctionEnd

Function ReadRetentionOffer
  ReadINIStr $PreviewRetentionRequired "$PreviewUI" "preview" "retention_required"
  ReadINIStr $PreviewRetentionDigest "$PreviewUI" "preview" "retention_confirmation_sha256"
  ReadINIStr $PreviewRetentionVersion "$PreviewUI" "preview" "retention_backup_version"
  ReadINIStr $PreviewRetentionBuild "$PreviewUI" "preview" "retention_backup_build_id"
  ReadINIStr $PreviewRetentionPath "$PreviewUI" "preview" "retention_backup_path"
  ReadINIStr $PreviewRetentionSlot "$PreviewUI" "preview" "retention_inactive_slot"
  ReadINIStr $PreviewP17RecoveryRisk "$PreviewUI" "preview" "retention_removes_p17_recovery"
  StrCmpS $PreviewP17RecoveryRisk "0" retention_risk_valid
  StrCmpS $PreviewP17RecoveryRisk "1" 0 retention_offer_invalid
  StrCmpS $PreviewRetentionRequired "1" 0 retention_offer_invalid
retention_risk_valid:
  ReadINIStr $PreviewPreservesLocalRecovery "$PreviewUI" "preview" "retention_preserves_local_023_to_024_recovery"
  ReadINIStr $PreviewPreservesWarning "$PreviewUI" "preview" "retention_preserves_unresolved_cleanup"
  ReadINIStr $PreviewPreservedProgramPath "$PreviewUI" "preview" "retention_preserved_program_path"
  StrCpy $PreviewPreservesBackup "0"
  StrCmpS $PreviewPreservesLocalRecovery "0" retention_check_cleanup_warning
  StrCmpS $PreviewPreservesLocalRecovery "1" 0 retention_offer_invalid
retention_check_cleanup_warning:
  StrCmpS $PreviewPreservesWarning "1" retention_protected_offer
  StrCmpS $PreviewPreservesWarning "0" 0 retention_offer_invalid
  StrCmpS $PreviewPreservesLocalRecovery "0" retention_no_preservation
retention_protected_offer:
  StrCpy $PreviewPreservesBackup "1"
  StrCmpS $PreviewRetentionRequired "1" 0 retention_offer_invalid
  StrCmpS $PreviewP17RecoveryRisk "0" 0 retention_offer_invalid
  StrCmp $PreviewRetentionSlot "" retention_offer_invalid
  StrCmp $PreviewPreservedProgramPath $PreviewRetentionSlot retention_offer_invalid
  StrCmp $PreviewPreservedProgramPath $PreviewRetentionPath retention_offer_invalid
  Push $PreviewPreservedProgramPath
  Call IsTransportPath
  Pop $0
  StrCmpS $0 "true" retention_preservation_valid retention_offer_invalid
retention_no_preservation:
  StrCmp $PreviewPreservedProgramPath "" 0 retention_offer_invalid
retention_preservation_valid:
  StrCmpS $PreviewRetentionRequired "0" retention_offer_absent
  StrCmpS $PreviewRetentionRequired "1" 0 retention_offer_invalid
  StrCmpS $PreviewBackupMode "installation_temporary" 0 retention_offer_invalid
  Push $PreviewRetentionDigest
  Call IsDigest
  Pop $0
  StrCmpS $0 "true" 0 retention_offer_invalid
  Push $PreviewRetentionBuild
  Call IsDigest
  Pop $0
  StrCmpS $0 "true" 0 retention_offer_invalid
  StrCmp $PreviewRetentionVersion "" retention_offer_invalid
  Push $PreviewRetentionPath
  Call IsTransportPath
  Pop $0
  StrCmpS $0 "true" 0 retention_offer_invalid
  StrCmp $PreviewRetentionSlot "" retention_offer_valid
  Push $PreviewRetentionSlot
  Call IsTransportPath
  Pop $0
  StrCmpS $0 "true" retention_offer_valid retention_offer_invalid
retention_offer_absent:
  StrCmp "$PreviewRetentionDigest$PreviewRetentionVersion$PreviewRetentionBuild$PreviewRetentionPath$PreviewRetentionSlot" "" 0 retention_offer_invalid
retention_offer_valid:
  Push "true"
  Return
retention_offer_invalid:
  Push "false"
FunctionEnd

Function IsBoundedCommand
  Push 0
  Call IsBoundedCommandWithSuffix
FunctionEnd

Function IsBoundedCommandWithSuffix
  Pop $R0
  StrLen $R1 $HelperCommand
  IntOp $R0 $R0 + $R1
  IntOp $R1 ${NSIS_MAX_STRLEN} - 1
  IntCmp $R0 $R1 command_invalid command_valid command_invalid
command_valid:
  Push "true"
  Return
command_invalid:
  Push "false"
FunctionEnd

Function QuoteWindowsPath
  ; Internal quotes are rejected; only trailing backslashes need doubling before a closing quote.
  Pop $R0
  StrLen $R1 $R0
  StrCpy $R3 ""
quote_path_loop:
  StrCmp $R1 "0" quote_path_done
  IntOp $R1 $R1 - 1
  StrCpy $R2 $R0 1 $R1
  StrCmpS $R2 "\" 0 quote_path_done
  StrCpy $R3 "$R3\"
  Goto quote_path_loop
quote_path_done:
  Push "$R0$R3"
FunctionEnd

Function HasRequiredSpace
  Pop $0
  Pop $1
  System::Int64Op $1 < $0
  Pop $2
  StrCmp $2 "0" space_sufficient
  Push "false"
  Return
space_sufficient:
  Push "true"
FunctionEnd

Function CheckDirectorySpace
  Pop $0
  Pop $1
  StrCpy $3 "0"
  System::Call 'kernel32::GetDiskFreeSpaceExW(w r0, *l .r2, p 0, p 0) i.r3'
  StrCmp $3 "0" directory_space_unproved
  Push $2
  Push $1
  Call HasRequiredSpace
  Pop $0
  StrCmpS $0 "true" directory_space_ready
  Push "installer.insufficient_temporary_space"
  Return
directory_space_unproved:
  Push "installer.temporary_space_unproved"
  Return
directory_space_ready:
  Push "ready"
FunctionEnd

Function RenderFreshFailure
  StrCpy $ResultExit "2"
  StrCpy $ResultTitle "新安装已拒绝或失败"
  StrCpy $FreshHelperOutput $FreshHelperOutput 768
  StrCpy $ResultDetailText "未能确认新安装完成，退出码：$HelperExit。$\r$\n维护器输出摘要（最多 768 字符）：$\r$\n$FreshHelperOutput"
  StrCpy $ResultText "无法确认安装已完成。请保留目标目录并查看诊断详情，不要覆盖或重复安装。"
FunctionEnd

Function PrintDependencyReport
  ; Match the explicit UTF-16LE/BOM writer, not the child process code page.
  ClearErrors
  FileOpen $R0 "$DependencyReportPath" r
  IfErrors dependency_report_unreadable
  FileSeek $R0 0 END $R1
  IfErrors dependency_report_close_failed
  IntCmp $R1 4 0 dependency_report_close_failed 0
  IntCmp $R1 524288 0 0 dependency_report_close_failed
  IntOp $R2 $R1 % 2
  StrCmp $R2 "0" 0 dependency_report_close_failed
  FileSeek $R0 0 SET
  FileReadByte $R0 $R2
  StrCmp $R2 "255" 0 dependency_report_close_failed
  FileReadByte $R0 $R2
  IfErrors dependency_report_close_failed
  StrCmp $R2 "254" 0 dependency_report_close_failed
  StrCpy $R3 "0"
dependency_report_next:
  ClearErrors
  FileSeek $R0 0 CUR $R2
  IfErrors dependency_report_close_failed
  IntCmp $R2 $R1 dependency_report_ready 0 dependency_report_close_failed
  IntOp $R3 $R3 + 1
  IntCmp $R3 1024 0 0 dependency_report_close_failed
  FileReadUTF16LE $R0 $R2
  IfErrors dependency_report_close_failed
  ${TrimNewLines} "$R2" $R2
  DetailPrint "$R2"
  StrCmp $DependencyReportSummary "" +2
  SendMessage $DependencyReportSummary 0xC2 0 "STR:$R2$\r$\n"
  Goto dependency_report_next
dependency_report_ready:
  ClearErrors
  FileClose $R0
  IfErrors dependency_report_unreadable
  Push "ready"
  Return
dependency_report_close_failed:
  FileClose $R0
dependency_report_unreadable:
  DetailPrint "installer.dependency_report_unreadable：未能读取完整 Unicode 检查报告。"
  Push "unreadable"
FunctionEnd

Function ExplainUpdateDataRefusal
  StrCmpS $ResultError "maintenance.identity_catalog_missing" data_catalog_missing
  StrCmpS $ResultError "maintenance.identity_catalog_invalid" data_catalog_invalid
  StrCmpS $ResultError "maintenance.identity_catalog_too_large" data_catalog_unreadable
  StrCmpS $ResultError "maintenance.identity_catalog_requires_relocation" data_catalog_outside
  StrCmpS $ResultError "maintenance.metadata_unreadable" data_catalog_unreadable
  StrCmpS $ResultError "maintenance.data_compatibility_unconfirmed" data_compatibility_unconfirmed
  StrCmpS $ResultError "maintenance.custom_data_not_preserved" data_compatibility_unconfirmed
  Push ""
  Return
data_catalog_missing:
  Push "发现已有身份数据，但找不到记录本地身份的文件。"
  Return
data_catalog_invalid:
  Push "记录本地身份的文件格式异常，无法确认可以升级。"
  Return
data_catalog_unreadable:
  Push "安装器无法读取或检查现有的数据记录。"
  Return
data_catalog_outside:
  Push "原身份资料的位置不在当前安装识别的数据目录内。"
  Return
data_compatibility_unconfirmed:
  Push "安装器无法确认新版能保留现有的数据设置。"
FunctionEnd

Function ReadUpdateResult
  StrCpy $ResultExit "30"
  StrCpy $ResultOutcome ""
  StrCpy $ResultPhase ""
  StrCpy $ResultError ""
  StrCpy $ResultSession ""
  StrCpy $ResultJournal ""
  StrCpy $ResultActiveBuild ""
  StrCpy $ResultBackupCleanup ""
  StrCpy $ResultBackupCleanupError ""
  StrCpy $ResultPriorBackupRetirement ""
  StrCpy $ResultPriorBackupRetirementError ""
  StrCpy $ResultRetirementDiagnosticPhase ""
  StrCpy $ResultRetirementDiagnosticCode ""
  StrCpy $ResultRetirementDiagnosticOsError ""
  StrCpy $ResultPreservationError ""
  StrCpy $ResultRecoveryStatus ""
  StrCpy $ResultRetainedPath ""
  StrCpy $ResultApplicationStarted ""
  StrCpy $ResultTitle "更新结果待确认"
  StrCpy $ResultText "无法确认更新是否完成。请保留安装目录与备份，查看诊断详情；不要重复更新或手动覆盖。"
  ReadINIStr $0 "$ResultUI" "result" "schema_version"
  StrCmpS $0 "1" 0 result_done
  ReadINIStr $ResultOutcome "$ResultUI" "result" "outcome"
  ReadINIStr $ResultPhase "$ResultUI" "result" "phase"
  ReadINIStr $ResultError "$ResultUI" "result" "error_code"
  ReadINIStr $ResultSession "$ResultUI" "result" "session_id"
  ReadINIStr $ResultJournal "$ResultUI" "result" "journal_path"
  ReadINIStr $ResultActiveBuild "$ResultUI" "result" "active_build_id"
  ReadINIStr $ResultBackupCleanup "$ResultUI" "result" "backup_cleanup"
  ReadINIStr $ResultBackupCleanupError "$ResultUI" "result" "backup_cleanup_error_code"
  ReadINIStr $ResultPreservationError "$ResultUI" "result" "result_preservation_error_code"
  ReadINIStr $ResultRecoveryStatus "$ResultUI" "result" "recovery_status"
  ReadINIStr $ResultRetainedPath "$ResultUI" "result" "retained_result_path"
  ReadINIStr $ResultApplicationStarted "$ResultUI" "result" "application_started"
  ReadINIStr $0 "$ResultUI" "result" "candidate_build_id"
  StrCmpS $0 $CandidateBuild 0 result_done
  ReadINIStr $0 "$ResultUI" "result" "current_build_id"
  StrCmpS $0 $CurrentBuild 0 result_done
  ReadINIStr $0 "$ResultUI" "result" "prior_backup_retirement"
  StrCmpS $0 "not_requested" result_retirement_known
  StrCmpS $0 "retired" result_retirement_known
  StrCmpS $0 "retained_protected" result_retirement_known
  StrCmpS $0 "retained_warning" 0 result_done
result_retirement_known:
  StrCpy $ResultPriorBackupRetirement $0
  ReadINIStr $DiagnosticValue "$ResultUI" "result" "prior_backup_retirement_error_code"
  Call SanitizeDiagnosticToken
  StrCpy $ResultPriorBackupRetirementError $DiagnosticValue
  StrCmpS $ResultPriorBackupRetirement "retained_warning" 0 result_retirement_detail_done
  ReadINIStr $DiagnosticValue "$ResultUI" "result" "retirement_diagnostic_phase"
  Call SanitizeDiagnosticToken
  StrCpy $ResultRetirementDiagnosticPhase $DiagnosticValue
  ReadINIStr $DiagnosticValue "$ResultUI" "result" "retirement_diagnostic_code"
  Call SanitizeDiagnosticToken
  StrCpy $ResultRetirementDiagnosticCode $DiagnosticValue
  ReadINIStr $DiagnosticValue "$ResultUI" "result" "retirement_diagnostic_os_error"
  Call SanitizeDiagnosticToken
  StrCpy $ResultRetirementDiagnosticOsError $DiagnosticValue
result_retirement_detail_done:
  StrCmpS $PreviewBackupMode "installation_temporary" 0 result_fields_valid
  ; The new recovery point is retained; only an explicitly approved prior backup may retire.
  StrCmpS $ResultApplicationStarted "true" result_application_valid
  StrCmpS $ResultApplicationStarted "false" 0 result_done
result_application_valid:
  StrCmpS $ResultBackupCleanup "not_requested" result_cleanup_valid
  StrCmpS $ResultBackupCleanup "retained" 0 result_done
result_cleanup_valid:
  StrCmpS $ResultRecoveryStatus "original_not_replaced" result_fields_valid
  StrCmpS $ResultRecoveryStatus "rolled_back" result_fields_valid
  StrCmpS $ResultRecoveryStatus "incomplete" result_fields_valid
  StrCmpS $ResultRecoveryStatus "committed" 0 result_done
result_fields_valid:
  StrCmpS $ResultOutcome "committed" result_committed
  StrCmpS $ResultOutcome "committed_warning" result_committed
  StrCmpS $ResultPriorBackupRetirement "not_requested" 0 result_done
  StrCmp $ResultPriorBackupRetirementError "" 0 result_done
  StrCmpS $ResultPhase "activated_without_data_migration" result_done
  StrCmpS $ResultOutcome "rolled_back" result_rolled_back
  StrCmpS $ResultOutcome "blocked" result_blocked
  StrCmpS $ResultOutcome "rejected" result_rejected
  StrCmpS $ResultOutcome "uncertain" result_uncertain
  Goto result_done
result_committed:
  StrCmpS $ResultPhase "activated_without_data_migration" 0 result_done
  StrCmpS $ResultActiveBuild $CandidateBuild 0 result_done
  StrCmp $ResultJournal "" result_done
  Push $ResultSession
  Call IsDigest
  Pop $0
  StrCmpS $0 "true" 0 result_done
  StrCmp $ConfirmedRetentionDigest "" result_commit_no_retirement
  StrCmpS $ConfirmedRetentionDigest $PreviewRetentionDigest 0 result_done
  StrCmpS $PreviewPreservesBackup "1" 0 result_commit_regular_retirement
  StrCmpS $ResultPriorBackupRetirement "retained_protected" result_commit_no_retirement_error result_done
result_commit_regular_retirement:
  StrCmpS $ResultPriorBackupRetirement "retired" result_commit_no_retirement_error
  StrCmpS $ResultPriorBackupRetirement "retained_warning" 0 result_done
  StrCmpS $ResultOutcome "committed_warning" 0 result_done
  Goto result_commit_retirement_valid
result_commit_no_retirement:
  StrCmpS $PreviewPreservesBackup "1" result_done
  StrCmpS $ResultPriorBackupRetirement "not_requested" 0 result_done
result_commit_no_retirement_error:
  StrCmp $ResultPriorBackupRetirementError "" 0 result_done
result_commit_retirement_valid:
  StrCmpS $PreviewBackupMode "installation_temporary" 0 result_commit_mode_valid
  StrCmpS $ResultBackupCleanup "retained" 0 result_done
  StrCmpS $ResultRecoveryStatus "committed" 0 result_done
result_commit_mode_valid:
  StrCmpS $ResultOutcome "committed_warning" result_committed_warning
  StrCmpS $HelperExit "0" 0 result_done
  StrCmp $ResultError "" 0 result_done
  StrCmp $ResultBackupCleanupError "" 0 result_done
  StrCmp $ResultPreservationError "" 0 result_done
  StrCmpS $PreviewBackupMode "installation_temporary" 0 result_commit_accepted
  StrCmpS $ResultApplicationStarted "true" 0 result_done
  StrCmp $ResultRetainedPath "" result_done
result_commit_accepted:
  StrCpy $ResultExit "0"
  StrCpy $ResultTitle "更新成功"
  StrCpy $ResultText "已保留受保护的数据。"
  StrCmpS $PreviewBackupMode "installation_temporary" 0 result_done
  StrCpy $ResultText "受保护的数据与本次恢复点已保留。$\r$\nProtected data and the new recovery point were kept."
  StrCmpS $ResultPriorBackupRetirement "retained_protected" 0 result_commit_regular_text
  StrCpy $ResultText "受保护的数据、本次恢复点和预览所列的旧备份、记录均已保留。$\r$\nProtected data, the new recovery point and the listed older backup and records were kept."
  Goto result_done
result_commit_regular_text:
  StrCmpS $ResultPriorBackupRetirement "retired" 0 result_done
  StrCpy $ResultText "已替换获准的旧备份，受保护的数据与本次恢复点已保留。$\r$\nApproved prior backup replaced; protected data and the new recovery point were kept."
  Goto result_done
result_committed_warning:
  StrCmpS $HelperExit "10" 0 result_done
  StrCmp $ResultError "" 0 result_warning_accepted
  StrCmp $ResultBackupCleanupError "" 0 result_warning_accepted
  StrCmp $ResultPreservationError "" 0 result_warning_accepted
  StrCmpS $ResultPriorBackupRetirement "retained_warning" 0 result_done
result_warning_accepted:
  StrCpy $ResultExit "10"
  StrCpy $ResultTitle "更新已完成，有事项需要处理"
  StrCpy $ResultText "新版本已激活。请查看诊断，不要重新更新或手动回退。$\r$\nNew version active. Check details; do not retry or roll back manually."
  StrCmpS $ResultApplicationStarted "false" 0 result_warning_retirement
  StrCmpS $ResultError "maintenance.committed_launch_failed" result_launch_failed
result_warning_retirement:
  StrCmpS $ResultPriorBackupRetirement "retained_warning" 0 result_done
  StrCpy $ResultTitle "更新成功，旧备份替换未完成 / Updated; backup warning"
  StrCpy $ResultText "本次恢复点已保留。请保留剩余备份并查看诊断，不要重跑。$\r$\nNew recovery point kept. Keep all remaining backups and check details. Do not retry."
  Goto result_done
result_launch_failed:
  StrCpy $ResultTitle "新版本已激活，启动失败 / Updated; launch failed"
  StrCpy $ResultText "受保护的数据与本次恢复点已保留。没有自动回退，请查看诊断，不要重跑。$\r$\nProtected data and the new recovery point were kept. No automatic rollback. Check details; do not retry."
  Goto result_done
result_rolled_back:
  StrCmpS $HelperExit "20" 0 result_done
  StrCmpS $ResultPhase "rolled_back" 0 result_done
  StrCmpS $ResultActiveBuild $CurrentBuild 0 result_done
  StrCmp $ResultJournal "" result_done
  Push $ResultSession
  Call IsDigest
  Pop $0
  StrCmpS $0 "true" 0 result_done
  StrCmpS $PreviewBackupMode "installation_temporary" 0 result_rollback_accepted
  StrCmpS $ResultRecoveryStatus "rolled_back" 0 result_done
  StrCmpS $ResultBackupCleanup "retained" 0 result_done
result_rollback_accepted:
  StrCpy $ResultExit "20"
  StrCpy $ResultTitle "更新失败，已恢复原版本"
  StrCpy $ResultText "已恢复原版本，备份和记录仍保留。请查看诊断详情中的失败原因，不要重复更新。"
  Call ExplainUpdateDataRefusal
  Pop $0
  StrCmp $0 "" result_done
  StrCpy $ResultText "$0$\r$\n已恢复原版本；请保留备份，不要重复更新。"
  Goto result_done
result_blocked:
  StrCmpS $HelperExit "2" 0 result_done
  StrCpy $ResultExit "2"
  StrCpy $ResultTitle "更新已停止"
  StrCpy $ResultText "没有完成本次更新。请查看诊断详情，不要强制覆盖或删除个人数据。"
  StrCmpS $ResultRecoveryStatus "incomplete" result_recovery_incomplete
  StrCmpS $ResultRecoveryStatus "original_not_replaced" 0 result_done
  Call ExplainUpdateDataRefusal
  Pop $0
  StrCmp $0 "" result_done
  StrCpy $ResultText "$0$\r$\n原版本未被替换。请保留数据并查看诊断详情。"
  Goto result_done
result_rejected:
  StrCmpS $HelperExit "2" 0 result_done
  StrCpy $ResultExit "2"
  StrCpy $ResultTitle "无法更新"
  StrCpy $ResultText "未满足更新条件，原安装未进入更新。请核对所选目录并查看诊断详情。"
  StrCmpS $ResultRecoveryStatus "original_not_replaced" 0 result_done
  StrCmpS $ResultError "maintenance.retention_approval_changed" result_retention_refused
  StrCmpS $ResultError "maintenance.retention_confirmation_required" result_retention_refused
  StrCmpS $ResultError "maintenance.retention_approval_unexpected" result_retention_refused
  StrCmpS $ResultError "maintenance.retention_p17_waiver_required" result_retention_refused
  StrCmpS $ResultError "maintenance.retention_p17_waiver_unexpected" 0 result_done
result_retention_refused:
  StrCpy $ResultTitle "旧备份需重新确认 / Review backup again"
  StrCpy $ResultText "未更新，未替换旧备份。请退出安装器，重新检查并确认。$\r$\nNo update or replacement. Close Setup and preview again."
  Goto result_done
result_uncertain:
  StrCmpS $HelperExit "30" 0 result_done
  StrCmpS $ResultRecoveryStatus "incomplete" 0 result_done
result_recovery_incomplete:
  StrCpy $ResultTitle "更新失败，未能完整恢复"
  StrCpy $ResultText "请保留安装目录与备份，并查看诊断详情。不要再次更新、覆盖或删除数据。"
result_done:
FunctionEnd

Function RenderSetupRecoveryResult
  StrCpy $ResultExit "30"
  StrCpy $ResultTitle "未能确认本次恢复结果"
  StrCpy $ResultText "请保留原安装、Data 和所有恢复材料。不要重跑更新、覆盖、降级或手工删除。"
  StrCmpS $HelperExit "0" recovery_committed
  StrCmpS $HelperExit "10" recovery_retained
  StrCmpS $HelperExit "20" recovery_rolled_back
  StrCmpS $HelperExit "3" recovery_declined
  StrCmpS $HelperExit "2" recovery_refused
  Return
recovery_committed:
  StrCpy $ResultExit "0"
  StrCpy $ResultTitle "已完成已提交切换的收尾"
  StrCpy $ResultText "保留已提交版本。未重新安装、启动程序或从旧备份覆盖 Data。"
  Return
recovery_retained:
  StrCpy $ResultExit "10"
  StrCpy $ResultTitle "已收尾，旧材料仍保留"
  StrCpy $ResultText "保留已提交版本和恢复材料。没有继续处理旧备份；请保留维护控制台提示。"
  Return
recovery_rolled_back:
  StrCpy $ResultExit "20"
  StrCpy $ResultTitle "未提交的切换已恢复"
  StrCpy $ResultText "已恢复原版程序选择，候选现场和恢复材料已保留。未重跑更新、启动程序或从备份覆盖 Data。"
  Return
recovery_declined:
  StrCpy $ResultExit "3"
  StrCpy $ResultTitle "已取消恢复"
  StrCpy $ResultText "没有改动所选安装或其恢复点。"
  Return
recovery_refused:
  StrCpy $ResultExit "2"
  StrCpy $ResultTitle "未满足恢复条件"
  StrCpy $ResultText "未执行恢复。请保留原安装、这次切换用的完整 Setup 和所有恢复材料，不要手工修改。"
FunctionEnd

!endif
