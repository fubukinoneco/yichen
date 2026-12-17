use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;

use chrono::{DateTime, Days, NaiveDate, Offset, SecondsFormat, TimeDelta, TimeZone, Utc};
use serde::Deserialize;
use serde_json::{Map, Value};
use yichen_contracts::YichenDiagnosticCode;

use super::support_log::{
    BEICHEN_ORDINARY_SLOTS_EXHAUSTED, beichen_observation_allowed,
    beichen_request_error_kind_allowed, beichen_request_operation_allowed,
    known_workbench_observation_code, open_support_file,
};
use super::{
    LogDirectoryError, OpenSupportLogsResult, SupportCopyStatus, SupportFolderStatus,
    checked_log_directory, configure_no_follow, metadata_is_link_or_reparse,
};

const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 64 * 1024;
const OUTPUT_NAMES: [&str; 3] = [
    "yichen-framework.jsonl",
    "beichen-hub.jsonl",
    "llm-workbench.jsonl",
];

pub(super) struct Sources<'a> {
    pub(super) yichen: &'a Path,
    // None means native source resolution failed, not that the source is absent.
    pub(super) beichen: Option<&'a Path>,
    pub(super) workbench: &'a Path,
}

#[derive(Clone, Copy)]
enum Domain {
    Yichen,
    Beichen,
    Workbench,
}

impl Domain {
    fn filename(self, date: NaiveDate) -> String {
        let prefix = match self {
            Self::Yichen => "yichen-support-",
            Self::Beichen => "system_events_",
            Self::Workbench => "workbench-support-",
        };
        format!("{prefix}{date}.jsonl")
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CopyAbort {
    ScopeChanged,
    WriteFailed,
}

pub(super) fn export_daily<Tz: TimeZone>(
    logs_root: &Path,
    sources: Sources<'_>,
    now: DateTime<Tz>,
    suffix: &str,
    guard: impl Fn() -> Result<(), &'static str>,
    open: impl FnOnce(&Path) -> Result<(), &'static str>,
) -> OpenSupportLogsResult {
    let date = now.date_naive();
    // Retain the timezone, not today's fixed offset: Local handles DST per row.
    let timezone = now.timezone();
    let mut result = OpenSupportLogsResult::new(date);
    if guard().is_err() {
        result.scope_changed();
        return result;
    }
    if suffix.len() != 16
        || !suffix.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        result.folder = SupportFolderStatus::UnsafePath;
        return result;
    }
    let root = match checked_log_directory(logs_root) {
        Ok(root) => root,
        Err(error) => {
            result.folder = folder_error(error);
            return result;
        }
    };
    let destination = root.path.join(format!("support-export-{date}-{suffix}"));
    if guard().is_err() {
        result.scope_changed();
        return result;
    }
    // Never reuse an existing directory, including on a random-name collision.
    if fs::create_dir(&destination).is_err() {
        result.folder = SupportFolderStatus::Unavailable;
        return result;
    }
    let directory = match checked_log_directory(&destination) {
        Ok(directory) => directory,
        Err(error) => {
            result.folder = folder_error(error);
            return result;
        }
    };
    if directory.path.parent() != Some(root.path.as_path()) {
        result.folder = SupportFolderStatus::UnsafePath;
        return result;
    }
    // Keep root and child guards alive through the shell handoff. Precreate all
    // three empty files; missing or rejected sources never need synthetic rows.
    let mut outputs = Vec::with_capacity(3);
    for name in OUTPUT_NAMES {
        if guard().is_err() {
            result.scope_changed();
            return result;
        }
        match create_output(&directory.path.join(name)) {
            Ok(file) => outputs.push(file),
            Err(status) => {
                result.folder = status;
                return result;
            }
        }
    }
    let domains = [
        (Domain::Yichen, Some(sources.yichen)),
        (Domain::Beichen, sources.beichen),
        (Domain::Workbench, Some(sources.workbench)),
    ];
    for (output, (domain, source)) in outputs.iter_mut().zip(domains) {
        // copy_domain checks admission at entry, including between domains.
        let status = match copy_domain(source, domain, date, &timezone, output, &guard) {
            Ok(status) => status,
            Err(CopyAbort::WriteFailed) => SupportCopyStatus::WriteFailed,
            Err(CopyAbort::ScopeChanged) => {
                result.scope_changed();
                return result;
            }
        };
        match domain {
            Domain::Yichen => result.yichen = status,
            Domain::Beichen => result.beichen = status,
            Domain::Workbench => result.workbench = status,
        }
    }
    if guard().is_err() {
        result.scope_changed();
        return result;
    }
    if [result.yichen, result.beichen, result.workbench].contains(&SupportCopyStatus::WriteFailed) {
        result.folder = SupportFolderStatus::WriteFailed;
        return result;
    }
    let handoff = match checked_log_directory(&directory.path) {
        Ok(directory) => directory,
        Err(error) => {
            result.folder = folder_error(error);
            return result;
        }
    };
    if guard().is_err() {
        result.scope_changed();
        return result;
    }
    result.folder = match open(&handoff.path) {
        Ok(()) => SupportFolderStatus::OpenRequested,
        Err(_) => SupportFolderStatus::OpenFailed,
    };
    result
}

fn folder_error(error: LogDirectoryError) -> SupportFolderStatus {
    match error {
        LogDirectoryError::Missing => SupportFolderStatus::NotFound,
        LogDirectoryError::Unsafe => SupportFolderStatus::UnsafePath,
        LogDirectoryError::Unavailable => SupportFolderStatus::Unavailable,
    }
}

fn ordinary_file(metadata: &Metadata) -> bool {
    if !metadata.is_file() || metadata_is_link_or_reparse(metadata) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return false;
        }
    }
    true
}

fn create_output(path: &Path) -> Result<File, SupportFolderStatus> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    configure_no_follow(&mut options);
    let file = options.open(path).map_err(|_| SupportFolderStatus::WriteFailed)?;
    let metadata = file.metadata().map_err(|_| SupportFolderStatus::WriteFailed)?;
    if !ordinary_file(&metadata) {
        return Err(SupportFolderStatus::UnsafePath);
    }
    #[cfg(windows)]
    if winapi_util::file::information(&file)
        .map_err(|_| SupportFolderStatus::WriteFailed)?
        .number_of_links()
        != 1
    {
        return Err(SupportFolderStatus::UnsafePath);
    }
    Ok(file)
}

fn copy_domain<Tz: TimeZone>(
    source: Option<&Path>,
    domain: Domain,
    date: NaiveDate,
    timezone: &Tz,
    output: &mut File,
    guard: &impl Fn() -> Result<(), &'static str>,
) -> Result<SupportCopyStatus, CopyAbort> {
    guard().map_err(|_| CopyAbort::ScopeChanged)?;
    let status = match source.map(checked_log_directory) {
        None => SupportCopyStatus::Unavailable,
        Some(Err(LogDirectoryError::Missing)) => SupportCopyStatus::NotFound,
        Some(Err(LogDirectoryError::Unsafe)) => SupportCopyStatus::UnsafePath,
        Some(Err(LogDirectoryError::Unavailable)) => SupportCopyStatus::Unavailable,
        Some(Ok(directory)) => {
            let dates = [
                date.checked_sub_days(Days::new(1)),
                Some(date),
                date.checked_add_days(Days::new(1)),
            ];
            let mut found = false;
            let mut incomplete = dates.iter().any(|date| date.is_none());
            let mut unsafe_path = false;
            let mut unavailable = false;
            // No directory enumeration: these are the only permitted inputs.
            for utc_date in dates.into_iter().flatten() {
                guard().map_err(|_| CopyAbort::ScopeChanged)?;
                let path = directory.path.join(domain.filename(utc_date));
                let metadata = match fs::symlink_metadata(&path) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(_) => {
                        unavailable = true;
                        continue;
                    }
                };
                found = true;
                if !ordinary_file(&metadata) {
                    unsafe_path = true;
                    continue;
                }
                // Reuses the logger's no-follow and opened-handle nlink checks.
                let file = match open_support_file(&path, false) {
                    Ok(file) => file,
                    Err("yichen.support_log_path_unsafe") => {
                        unsafe_path = true;
                        continue;
                    }
                    Err(_) => {
                        unavailable = true;
                        continue;
                    }
                };
                let captured_len = match file.metadata() {
                    Ok(metadata) => metadata.len(),
                    Err(_) => {
                        unavailable = true;
                        continue;
                    }
                };
                incomplete |= copy_snapshot(file, captured_len, domain, date, timezone, output, guard)?;
            }
            if unsafe_path {
                SupportCopyStatus::UnsafePath
            } else if unavailable {
                SupportCopyStatus::Unavailable
            } else if incomplete {
                SupportCopyStatus::Incomplete
            } else if found {
                SupportCopyStatus::Copied
            } else {
                SupportCopyStatus::NotFound
            }
        }
    };
    guard().map_err(|_| CopyAbort::ScopeChanged)?;
    output.sync_all().map_err(|_| CopyAbort::WriteFailed)?;
    Ok(status)
}

fn copy_snapshot<Tz: TimeZone>(
    file: File,
    captured_len: u64,
    domain: Domain,
    date: NaiveDate,
    timezone: &Tz,
    output: &mut File,
    guard: &impl Fn() -> Result<(), &'static str>,
) -> Result<bool, CopyAbort> {
    let limit = captured_len.min(MAX_FILE_BYTES);
    let mut reader = BufReader::new(file.take(limit));
    let mut line = Vec::with_capacity(MAX_LINE_BYTES);
    let mut shareable = Vec::new();
    let mut oversized = false;
    let mut seen = 0_u64;
    let mut written = output.metadata().map_err(|_| CopyAbort::WriteFailed)?.len();
    let mut incomplete = captured_len > limit || written > MAX_FILE_BYTES;
    loop {
        let available = match reader.fill_buf() {
            Ok([]) => break,
            Ok(bytes) => bytes,
            Err(_) => {
                incomplete = true;
                break;
            }
        };
        let count = available.iter().position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        let terminated = available[count - 1] == b'\n';
        if !oversized {
            if line.len() + count > MAX_LINE_BYTES {
                oversized = true;
                incomplete = true;
                line.clear();
            } else {
                line.extend_from_slice(&available[..count]);
            }
        }
        reader.consume(count);
        seen += count as u64;
        if terminated {
            if !oversized {
                match shareable_row(domain, &line).and_then(|(time, row)| {
                    Some((local_date(time, timezone)?, row))
                }) {
                    None => incomplete = true,
                    Some((day, row)) if day == date => {
                        shareable.clear();
                        serde_json::to_writer(&mut shareable, &row)
                            .map_err(|_| CopyAbort::WriteFailed)?;
                        shareable.push(b'\n');
                        // Also bound each resulting domain file, without cutting a row.
                        if written.saturating_add(shareable.len() as u64) > MAX_FILE_BYTES {
                            return Ok(true);
                        }
                        guard().map_err(|_| CopyAbort::ScopeChanged)?;
                        output.write_all(&shareable).map_err(|_| CopyAbort::WriteFailed)?;
                        written += shareable.len() as u64;
                    }
                    Some(_) => {}
                }
            }
            line.clear();
            oversized = false;
        }
    }
    Ok(incomplete || seen != limit || oversized || !line.is_empty())
}

fn local_date<Tz: TimeZone>(time: DateTime<Utc>, timezone: &Tz) -> Option<NaiveDate> {
    let utc = time.naive_utc();
    let offset = timezone.offset_from_utc_datetime(&utc).fix().local_minus_utc();
    utc.checked_add_signed(TimeDelta::seconds(i64::from(offset))).map(|time| time.date())
}

type Fields = Map<String, Value>;

fn shareable_row(domain: Domain, line: &[u8]) -> Option<(DateTime<Utc>, Fields)> {
    let row: Value = serde_json::from_slice(line).ok()?;
    let row = row.as_object()?;
    // A valid envelope identifies a source and time, not the safety of its payload.
    let mut out = Fields::new();
    let time = match domain {
        Domain::Yichen | Domain::Workbench => {
            let source = match domain {
                Domain::Yichen => "yichen_desktop",
                Domain::Workbench => "llm_workbench",
                Domain::Beichen => unreachable!(),
            };
            if row.get("schema_version")?.as_u64()? != 1
                || row.get("source")?.as_str()? != source
            {
                return None;
            }
            let ms = row.get("recorded_at_unix_ms")?.as_i64()?;
            let time = DateTime::<Utc>::from_timestamp_millis(ms)?;
            out.insert("schema_version".into(), 1.into());
            out.insert("source".into(), source.into());
            out.insert("recorded_at_unix_ms".into(), ms.into());
            project_desktop(row, &mut out, domain);
            time
        }
        Domain::Beichen => {
            let kind = row.get("record_kind")?.as_str()?;
            if row.get("diagnostic_version")?.as_u64()? != 2
                || !matches!(kind, "system" | "debug" | "trace")
            {
                return None;
            }
            let primary = if row.contains_key("recorded_at") { "recorded_at" } else { "timestamp" };
            let time = timestamp_field(row, primary)?;
            out.insert("diagnostic_version".into(), 2.into());
            out.insert("record_kind".into(), kind.into());
            out.insert(primary.into(), canonical_timestamp(time));
            if primary == "recorded_at" {
                if let Some(time) = timestamp_field(row, "timestamp") {
                    out.insert("timestamp".into(), canonical_timestamp(time));
                }
            }
            project_beichen(row, &mut out);
            time
        }
    };
    Some((time, out))
}

fn timestamp_field(row: &Fields, key: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(row.get(key)?.as_str()?).ok().map(|time| time.with_timezone(&Utc))
}

fn canonical_timestamp(time: DateTime<Utc>) -> Value {
    time.to_rfc3339_opts(SecondsFormat::AutoSi, true).into()
}

fn keep(row: &Fields, out: &mut Fields, key: &str, allowed: impl FnOnce(&Value) -> bool) {
    if let Some(value) = row.get(key).filter(|value| allowed(value)) {
        out.insert(key.into(), value.clone());
    }
}

fn keep_str(row: &Fields, out: &mut Fields, key: &str, allowed: impl FnOnce(&str) -> bool) {
    keep(row, out, key, |value| value.as_str().is_some_and(allowed));
}

fn keep_label(row: &Fields, out: &mut Fields, key: &str, labels: &[&str]) {
    keep_str(row, out, key, |value| labels.contains(&value));
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn prefixed_hex(value: &str, prefix: &str, len: usize) -> bool {
    value.strip_prefix(prefix).is_some_and(|suffix| lower_hex(suffix, len))
}

fn numeric_version(value: &str, count: usize) -> bool {
    value.split('.').count() == count && value.split('.').all(|part| {
        !part.is_empty() && part.len() <= 5 && part.bytes().all(|b| b.is_ascii_digit())
    })
}

fn project_desktop(row: &Fields, out: &mut Fields, domain: Domain) {
    keep_str(row, out, "version", |value| numeric_version(value, 3));
    keep(row, out, "process_id", |value| value.as_u64().is_some_and(|n| u32::try_from(n).is_ok()));
    let Some(event) = row.get("event").and_then(Value::as_str) else { return };
    match (domain, event) {
        (Domain::Yichen, "lifecycle") => {
            keep_label(row, out, "operation", &["data_root_ready", "startup_ready", "startup_failed", "exit_ready"]);
            keep_str(row, out, "release_slot", |value| lower_hex(value, 16) || lower_hex(value, 64));
            keep_str(row, out, "error_code", known_startup_error);
        }
        (Domain::Yichen, "component") => {
            keep(row, out, "code", |value| value.is_string() && YichenDiagnosticCode::deserialize(value).is_ok());
            keep_label(row, out, "outcome", &["succeeded", "failed", "degraded"]);
        }
        (Domain::Yichen, "host_gateway") => {
            keep_label(row, out, "operation", &[
                "tool_search", "tool_describe", "tool_prepare", "tool_invoke", "tool_task", "business_query",
                "business_get", "business_mutate", "cognition", "formal_task", "delivery", "other",
            ]);
            keep_label(row, out, "bridge_outcome", &["returned", "rejected"]);
            keep_label(row, out, "business_disposition", &[
                "created", "updated", "unchanged", "deleted", "retired", "membership_attached",
                "membership_updated", "membership_detached",
            ]);
            keep_str(row, out, "gateway_request_id", |value| prefixed_hex(value, "gateway-", 32));
            keep_str(row, out, "error_code", known_bridge_error);
        }
        (Domain::Yichen, "scheduler") => {
            keep_label(row, out, "operation", &[
                "resource_index", "planning_archive", "framework_job_pause", "framework_job_resume",
                "framework_job_cancel", "beichen_self_identity",
            ]);
            keep_label(row, out, "outcome", &["advanced", "completed", "deferred", "failed", "recovered"]);
            for key in ["error_code", "previous_error_code"] {
                keep_str(row, out, key, known_scheduler_error);
            }
            keep(row, out, "repeated_failures", Value::is_u64);
        }
        (Domain::Yichen, "browser_open_failed") => {
            keep_label(row, out, "caller", &["personal", "browser_service", "beichen_controlled"]);
            keep_label(row, out, "stage", &[
                "service_storage", "profile_storage", "profile_preflight", "native_dispatch", "native_create",
                "controller_attestation", "request_guard", "initial_navigation",
            ]);
            keep_str(row, out, "runtime_version", |value| numeric_version(value, 4));
            keep_label(row, out, "native_code", &[
                "invalid_name", "unsafe_object", "version_conflict", "unavailable", "source_unsupported",
                "source_unavailable", "conflict", "not_found", "access_denied", "effect_uncertain",
                "unsupported_identity_profile", "limit_exceeded", "environment_interface",
                "environment_user_data_folder", "profile_controller", "profile_browser_process_id",
                "profile_interface", "controller_profile", "profile_in_private", "profile_directory",
                "profile_identity_invalid",
            ]);
            keep(row, out, "raw_os_error", |value| value.as_i64().is_some_and(|n| i32::try_from(n).is_ok()));
            keep_str(row, out, "error_code", known_browser_error);
        }
        (Domain::Yichen, "beichen_conversation_observation") => {
            let Some(stage) = row.get("stage").and_then(Value::as_str) else { return };
            let Some(reason) = row.get("reason").and_then(Value::as_str) else { return };
            if !beichen_observation_allowed(stage, reason) { return; }
            out.insert("stage".into(), stage.into());
            out.insert("reason".into(), reason.into());
        }
        (Domain::Yichen, "beichen_request_failure") => {
            keep_label(row, out, "phase", &[
                "background_response_deadline", "ordinary_response_deadline", "health_finished",
                "ordinary_revalidation_finished", "ordinary_unresolved_limit",
            ]);
            keep_str(row, out, "operation", beichen_request_operation_allowed);
            if !out.contains_key("phase") || !out.contains_key("operation") {
                return;
            }
            if out["phase"] == "ordinary_revalidation_finished" {
                keep_label(row, out, "outcome", &["succeeded", "failed"]);
                if !out.contains_key("outcome") {
                    return;
                }
            }
            if out.get("outcome").and_then(Value::as_str) != Some("succeeded") {
                keep_str(row, out, "error_kind", beichen_request_error_kind_allowed);
            }
            if out["phase"] == "ordinary_unresolved_limit" {
                keep_label(row, out, "error_code", &[BEICHEN_ORDINARY_SLOTS_EXHAUSTED]);
            }
            for field in ["worker_generation", "request_sequence", "elapsed_ms", "request_timeout_ms"] {
                keep(row, out, field, Value::is_u64);
            }
        }
        (Domain::Workbench, "workbench_request") => {
            keep_label(row, out, "operation", &[
                "task_submit", "task_read", "task_cancel", "task_delivery_ack", "conversation_turn",
                "conversation_control", "conversation_read", "approval", "plugin_mutation", "settings", "other",
            ]);
            keep_label(row, out, "request_outcome", &["returned", "rejected"]);
            keep_str(row, out, "error_code", known_bridge_error);
            if out.get("operation").and_then(Value::as_str) == Some("conversation_turn")
                && out.get("request_outcome").and_then(Value::as_str) == Some("returned")
            {
                keep_str(row, out, "turn_id", |value| lower_hex(value, 32));
            }
        }
        (Domain::Workbench, "workbench_catalog_read") => {
            keep_label(row, out, "resource", &["control.schedule", "control.guide", "control.conversation", "browser", "engineering", "mcp"]);
            keep_label(row, out, "phase", &["scope", "resolve", "worker", "mailbox", "return"]);
            keep_label(row, out, "outcome", &["busy", "unavailable", "invalid_request", "outcome_unknown",
                "current", "available", "business_unavailable", "business_busy", "business_rejected", "returned"]);
            keep_str(row, out, "gateway_request_id", |value| prefixed_hex(value, "gateway-", 32));
            for field in ["resolve_busy", "mailbox_busy", "availability_revision", "elapsed_ms"] {
                keep(row, out, field, Value::is_u64);
            }
        }
        (Domain::Workbench, "workbench_conversation_observation") => {
            let Some(stage) = row.get("stage").and_then(Value::as_str) else { return };
            let Some(outcome) = row.get("outcome").and_then(Value::as_str) else { return };
            let Some(turn_id) = row.get("turn_id").and_then(Value::as_str).filter(|id| lower_hex(id, 32)) else { return };
            if !matches!((stage, outcome),
                ("terminal", "completed" | "failed" | "interrupted" | "unknown")
                | ("repair", "repairing") | ("tool", "completed" | "failed" | "denied" | "unknown")
            ) { return; }
            out.insert("stage".into(), stage.into());
            out.insert("outcome".into(), outcome.into());
            out.insert("turn_id".into(), turn_id.into());
            keep_str(row, out, "error_code", known_workbench_observation_code);
        }
        (_, "capture_limit_reached") => {}
        _ => return,
    }
    if matches!(event, "lifecycle" | "host_gateway" | "scheduler" | "workbench_request") {
        keep(row, out, "elapsed_ms", Value::is_u64);
    }
    if !matches!(event, "lifecycle" | "capture_limit_reached") {
        keep_str(row, out, "trace_id", |value| lower_hex(value, 32));
    }
    out.insert("event".into(), event.into());
}

fn known_startup_error(code: &str) -> bool {
    matches!(code.strip_prefix("desktop.startup."), Some(
        "webview2_unavailable" | "executable_unavailable" | "installation_instance_unavailable"
        | "data_root_resolve_unavailable" | "data_root_writer_lease_unavailable"
        | "data_root_materialization_unavailable" | "mode_configuration_unavailable"
        | "temporary_auth_bypass_failed" | "dev_auto_login_failed" | "external_platform_unavailable"
        | "interconnect_network_settings_unavailable" | "component_registry_unavailable"
        | "component_user_data_unavailable" | "lifecycle_configuration_unavailable"
        | "workbench_asset_store_unavailable" | "annotation_store_unavailable" | "notebook_store_unavailable"
        | "annotation_cleanup_recovery_unavailable" | "visual_asset_storage_unavailable"
        | "resource_use_coordinator_unavailable" | "conversation_attachments_unavailable"
        | "page_capture_unavailable" | "capability_registry_unavailable" | "xingshi_recovery_unavailable"
        | "xingshi_recovery_fence_unavailable" | "xingshi_formal_runtime_unavailable"
        | "workbench_tools_unavailable" | "desktop_outbound_unavailable" | "desktop_tools_unavailable"
        | "windows_firewall_state_unavailable" | "local_test_instance_identifier_invalid"
    ))
}

fn known_bridge_error(code: &str) -> bool {
    known_workbench_observation_code(code) || matches!(code,
        "identity.authentication_required" | "beichen.host_gateway_failed" | "yichen.tool_gateway_failed"
        | "llm.workbench.identity_changed" | "llm.workbench.runtime_not_started" | "llm.workbench.request_invalid"
        | "llm.workbench.request_failed" | "llm.workbench.request_cancelled" | "llm.workbench.request_timed_out"
        | "llm.workbench.startup_failed" | "llm.workbench.profile_invalid" | "llm.workbench.not_running"
        | "llm.workbench.not_ready" | "llm.workbench.authentication_failed" | "llm.workbench.protocol_failed"
        | "llm.workbench.protocol_disconnected" | "llm.workbench.protocol_timed_out"
        | "llm.workbench.protocol_frame_too_large" | "llm.workbench.health_failed"
    )
}

fn known_scheduler_error(code: &str) -> bool {
    matches!(code,
        "identity.authentication_required" | "job.runtime_worker_unavailable" | "planning.request_invalid"
        | "planning.storage_unavailable" | "planning.storage_integrity" | "planning.scope_invalid"
        | "planning.scope_mismatch" | "planning.identity_unavailable" | "beichen.identity_unavailable"
    )
}

fn known_browser_error(code: &str) -> bool {
    matches!(code,
        "browser.storage_identity_unavailable" | "browser.storage_owner_invalid" | "browser.storage_path_unsafe"
        | "browser.storage_platform_unsupported" | "browser.storage_unavailable" | "browser.profile_attestation_timeout"
        | "browser.profile_attestation_unavailable" | "browser.profile_binding_mismatch" | "browser.profile_loader_path_unsupported"
        | "browser.profile_override_rejected" | "browser.parent_window_unavailable" | "browser.surface_create_failed"
        | "browser.navigation_failed" | "browser_service.surface_create_failed" | "browser_service.surface_hide_failed"
        | "browser_service.surface_dispatch_worker_failed" | "browser_service.surface_dispatch_failed"
        | "browser_service.surface_dispatch_dropped" | "browser_service.native_webview_missing_after_create"
        | "browser_service.navigation_failed"
    )
}

// Version-2 vocabulary in core/beichen_hub/system_event_vocabulary.py. Only
// explicitly supported names cross the export boundary, not generic dotted labels.
fn known_beichen_event(name: &str) -> bool {
    matches!(name,
        "runtime_evidence.started" | "runtime_evidence.retention_failed" | "trace_database_quarantined"
        | "system_events.dropped" | "system_events.monitoring_repeated" | "system_events.unclassified"
        | "automation.owner_result" | "runtime.started" | "inbound.event.received" | "inbound.event.submitted"
        | "inbound.event.processed" | "information.finalized" | "run.state.changed" | "run.submission_failed"
        | "run.processor_failed" | "run.crash_recovered" | "run.safe_boundary_requeued" | "run.diagnostic_required"
        | "run.ledger_ready_deferred" | "run.worker_failed" | "run.lifecycle_information_deferred"
        | "logical_work_thread.park_failed" | "confirmation.denial_publish_failed"
        | "llm.request.submitting" | "llm.event.orphaned" | "prompt.snapshot.saved" | "model.output.adapted"
        | "model.result.terminal_pending" | "tool.execution.requested" | "tool.execution.replayed"
        | "tool.execution.late_result" | "tool.result" | "hub.response.prepared" | "sidecar.host_gateway.failed"
        | "agent.context_budget" | "agent.same_path_safe_boundary_handoff" | "agent.transcript_compacted"
        | "agent.loop_guard" | "agent.lifecycle_budget_renewal" | "agent.history_compacted" | "agent.runner_failed"
        | "schedule.tick" | "schedule.submitted" | "schedule.notification_submitted" | "scheduler.tick_failed"
        | "scheduler.notification_failed" | "schedule.skipped" | "schedule.coalesced" | "schedule.coalesced_released"
        | "schedule.startup_missed" | "schedule.finished" | "schedule.script_failed" | "schedule.script_finished"
        | "schedule.script_reconciled" | "schedule.script_effect_unknown" | "llm_core.heartbeat.healthy"
        | "llm_core.maintenance.heartbeat_failed" | "llm_core.maintenance.reload_repair"
        | "llm_core.maintenance.reload_repair_failed" | "llm_core.maintenance.recovered"
        | "llm_core.maintenance.full_restart" | "llm_core.maintenance.full_restart_failed" | "module_health.heartbeat"
        | "agent_tasks.maintenance" | "run_once" | "xingshi.host.stage" | "xingshi.formal.artifact_maintenance.failed"
        | "onebot.client.connected" | "onebot.client.disconnected" | "onebot.event.accepted"
        | "onebot.event.ingress_persist_failed" | "onebot.event.ingress_release_failed"
        | "onebot.event.ingress_settlement_failed" | "onebot.event.ingress_unavailable"
        | "onebot.event.ingress_worker_failed" | "onebot.event.payload_rejected" | "onebot.event.submit_failed"
        | "onebot.response.delivered" | "onebot.response.post_terminal_followup_failed" | "onebot.response.publication_uncertain"
        | "onebot.response.send_failed" | "onebot.response.sending" | "onebot.server.bind_fallback"
        | "onebot.server.failed" | "onebot.server.started" | "onebot.server.stopped"
        | "onebot.speech.synthesis_failed" | "onebot.speech.transcription_failed"
        | "speech.synthesis_failed" | "speech.feedback_submitted" | "speech.feedback_failed"
        | "llm.task.started" | "llm.stream.started" | "llm.stream.item_added" | "llm.stream.delta"
        | "llm.stream.reset" | "llm.task.progress" | "llm.task.completed" | "llm.task.failed"
        | "llm.core.route_validated" | "llm.core.route_rejected" | "llm.core.task_dispatched" | "llm.core.task_cancelled"
        | "llm.core.provider_attempt_started" | "llm.core.provider_attempt_completed" | "llm.core.provider_attempt_failed"
        | "response.delivery.pending" | "response.delivery.leased" | "response.delivery.delivered"
        | "response.delivery.dead_letter" | "response.delivery.publication_uncertain"
    ) || matches!(name.strip_prefix("tool.execution.").or_else(|| name.strip_prefix("xingshi.tool.execution.")), Some(
        "succeeded" | "failed" | "denied" | "confirmation_required" | "timed_out" | "cancelled" | "skipped" | "uncertain"
    ))
}

fn bounded_count(value: &Value) -> bool {
    value.as_f64().is_some_and(|n| (0.0..=9_007_199_254_740_991.0).contains(&n))
}

fn project_beichen(row: &Fields, out: &mut Fields) {
    keep_str(row, out, "name", known_beichen_event);
    keep_label(row, out, "severity", &["debug", "info", "warning", "error", "critical"]);
    keep_label(row, out, "source_component", &[
        "module01_runtime_evidence", "system_event_journal", "beichen.coordinator", "beichen.runtime",
        "beichen.information_control", "beichen.llm_core", "beichen.llm_gateway", "beichen.agent_runner",
        "beichen.prompting", "beichen.tool_executor", "beichen.capability_executor", "beichen.scheduler",
        "beichen.automation", "beichen.observer", "xingshi_formal_host", "beichen_hub.sidecar.host_gateway",
        "beichen_hub.formal_artifact_maintenance", "beichen_hub.agent_tasks.feedback", "beichen.onebot_server",
        "onebot_server", "onebot_reverse_websocket", "beichen.speech_delivery", "llm_core_health_maintenance",
        "module_health_maintenance", "agent_task_maintenance", "beichen.unknown_component",
    ]);
    keep_label(row, out, "category", &[
        "inbound_event", "submission", "run_state", "prompt_snapshot", "llm_request", "llm_event",
        "model_output", "tool_call", "tool_result", "response", "error", "runtime_event",
    ]);
    for (key, prefix, width) in [
        ("event_name_ref", "event:", 24), ("source_component_ref", "component:", 24),
        ("detail_ref", "trace:trc_", 32), ("event_ref", "beichen-system-event:", 64),
    ] {
        keep_str(row, out, key, |value| prefixed_hex(value, prefix, width));
    }
    beichen_correlations(row, out);
    for key in ["generation", "payload_size_bytes"] {
        keep(row, out, key, |value| value.is_u64() && bounded_count(value));
    }
    let Some(detail) = row.get("detail").and_then(Value::as_object) else { return };
    let mut projected = project_beichen_detail(detail);
    match out.get("name").and_then(Value::as_str) {
        Some("system_events.dropped") => {
            keep_object(detail, &mut projected, "counts", |counts| {
                let mut out = Fields::new();
                for key in ["payload_failed", "payload_invalid", "queue_full", "debug_disabled", "repeat_limited", "daily_capacity"] {
                    keep(counts, &mut out, key, |value| value.is_u64() && bounded_count(value));
                }
                out
            });
        }
        Some("system_events.monitoring_repeated") => {
            keep_str(detail, &mut projected, "observation", known_beichen_event);
            keep(detail, &mut projected, "repeat_count", |value| value.is_u64() && bounded_count(value));
            for key in ["first_repeated_at", "last_repeated_at"] {
                if let Some(time) = timestamp_field(detail, key) {
                    projected.insert(key.into(), canonical_timestamp(time));
                }
            }
            keep_object(detail, &mut projected, "latest", project_beichen_detail);
        }
        _ => {}
    }
    out.insert("detail".into(), projected.into());
}

fn beichen_correlations(row: &Fields, out: &mut Fields) {
    for (key, prefix) in [
        ("run_id", "run_"), ("event_id", "evt_"), ("invocation_id", "inv_"), ("tool_call_id", "call_"),
        ("task_id", ""), ("request_id", ""), ("response_id", "resp_"), ("execution_id", "exec_"),
        ("trace_record_id", "trc_"), ("snapshot_id", "snap_"), ("schedule_id", "sched_"),
        ("gateway_request_id", "gateway-"), ("source_run_id", "run_"), ("target_run_id", "run_"),
        ("source_invocation_id", "inv_"), ("target_event_id", "evt_"),
    ] {
        keep_str(row, out, key, |value| prefixed_hex(value, prefix, 32));
    }
    keep_str(row, out, "trace_id", |value| lower_hex(value, 32) || prefixed_hex(value, "run_", 32));
}

fn keep_object(row: &Fields, out: &mut Fields, key: &str, project: impl FnOnce(&Fields) -> Fields) {
    if let Some(object) = row.get(key).and_then(Value::as_object) {
        out.insert(key.into(), project(object).into());
    }
}

fn project_beichen_detail(detail: &Fields) -> Fields {
    let mut out = Fields::new();
    beichen_correlations(detail, &mut out);
    for key in [
        "elapsed_ms", "duration_ms", "input_bytes", "output_bytes", "count", "attempt", "sequence", "generation",
        "revision", "queue_depth", "queue_ms", "text_chars", "row_count", "changed_count", "result_count", "source_count",
        "item_count", "item_index", "message_count", "tool_count", "result_bytes", "origin_line", "os_error", "work_mode_id",
        "runtime_generation", "active_workers", "worker_limit", "consecutive_failures", "deleted_count",
        "capability_catalog_generation", "sequence_protocol_catalog_generation", "timed_out", "feedback_submitted",
        "feedback_pending", "feedback_failed", "feedback_skipped", "post_ack_release_checked", "post_ack_release_released",
        "post_ack_release_pending", "post_ack_release_failed", "estimated_request_tokens", "input_budget_tokens", "input_limit_tokens",
        "remaining_input_tokens", "reserved_output_tokens", "tool_schema_tokens", "tool_call_count", "tool_call_limit",
        "remaining_tool_calls", "logical_work_thread_generation", "repeated_windows", "window_limit", "account_revision",
        "repair_count", "total_ms", "retry_delay_ms",
    ] {
        keep(detail, &mut out, key, bounded_count);
    }
    for key in [
        "sources_exhausted", "finish_sealed", "business_committed", "ledger_cleanup", "stream", "retry", "retryable",
        "has_pending_interaction", "was_running", "modules_truncated", "tool_names_truncated",
    ] {
        keep(detail, &mut out, key, Value::is_boolean);
    }
    keep_label(detail, &mut out, "task_name", &[
        "schedule_event_source", "llm_core_health_maintenance", "system_event_journal_maintenance",
        "notebook_active_note_revision_maintenance", "module_health_maintenance", "agent_task_maintenance",
    ]);
    for key in ["status", "run_status"] {
        keep_label(detail, &mut out, key, &[
            "ready", "healthy", "degraded", "blocked", "stopped", "starting", "queued", "running", "succeeded", "completed",
            "failed", "denied", "confirmation_required", "timed_out", "cancelled", "skipped", "uncertain", "pending", "leased",
            "delivered", "dead_letter", "publication_uncertain",
        ]);
    }
    for key in ["error_code", "failure_code", "diagnostic_code", "reason_code"] {
        keep_str(detail, &mut out, key, |code| {
            known_beichen_error(code) || (key == "reason_code" && matches!(code, "source_end" | "boundary_observed" | "accepted"))
        });
        let reference = format!("{key}_ref");
        let prefix = format!("{key}:");
        keep_str(detail, &mut out, &reference, |value| prefixed_hex(value, &prefix, 24));
    }
    keep_label(detail, &mut out, "reason", &["repeated_result", "repeated_blocker"]);
    keep_label(detail, &mut out, "provider", &["openai", "deepseek", "qwen", "glm", "ollama"]);
    for (key, prefix) in [("channel_ref", "channel:"), ("model_ref", "model:"), ("provider_model_ref", "provider-model:")] {
        keep_str(detail, &mut out, key, |value| prefixed_hex(value, prefix, 24));
    }
    if detail.get("usage").is_some_and(Value::is_null) {
        out.insert("usage".into(), Value::Null);
    } else {
        keep_object(detail, &mut out, "usage", |usage| {
            let mut out = Fields::new();
            for key in ["input_tokens", "output_tokens", "total_tokens", "cached_input_tokens", "reasoning_output_tokens"] {
                keep(usage, &mut out, key, |value| value.is_u64() && bounded_count(value));
            }
            out
        });
    }
    out
}

fn known_beichen_error(code: &str) -> bool {
    matches!(code,
        "MSG-001" | "MSG-002" | "CONFIG-001" | "CONFIG-002" | "MANAGER-001" | "MANAGER-002" | "MANAGER-003"
        | "QUEUE-001" | "QUEUE-002" | "QUEUE-003" | "REMOTE-001" | "REMOTE-002" | "REMOTE-003" | "REMOTE-004"
        | "REMOTE-005" | "REMOTE-006" | "LOCAL-001" | "LOCAL-002" | "RETRY-001" | "HEALTH-001" | "REPAIR-001"
        | "REPAIR-002" | "TASK-CANCELLED" | "HUB-RUNTIME-NOT-RUNNING" | "HUB-RUNTIME-START-FAILED"
        | "HUB-RUNTIME-STOP-FAILED" | "HUB-RUNTIME-DEGRADED-INGRESS-DENIED" | "HUB-INPUT-QUEUE-FULL"
        | "HUB-RESPONSE-QUEUE-FULL" | "HUB-RUN-NOT-FOUND" | "HUB-RUN-QUARANTINED" | "HUB-PROCESSOR-FAILED"
        | "HUB-SHUTDOWN-CANCELLED" | "HUB-AGENT-MODEL-FAILED" | "HUB-AGENT-MODEL-INVOCATION-UNCERTAIN"
        | "HUB-AGENT-MODEL-RESULT-DURABILITY-FAILED" | "HUB-AGENT-CONTEXT-LIMIT-EXCEEDED"
        | "HUB-AGENT-TOOL-BUDGET-EXCEEDED" | "HUB-AGENT-MODEL-BUDGET-EXCEEDED" | "HUB-AGENT-TOOL-LOOP-STALLED"
        | "HUB-LLM-GATEWAY-NOT-RUNNING" | "HUB-LLM-GATEWAY-STOPPED" | "HUB-LLM-CORE-RESTARTED"
        | "HUB-LLM-ROUTER-FAILED" | "HUB-LLM-SUBMIT-FAILED" | "HUB-LLM-INVOCATION-TIMEOUT"
        | "HUB-LLM-RUN-CANCELLED" | "HUB-LLM-OUTPUT-INVALID" | "HUB-XINGSHI-TRACE-WRITE-FAILED"
        | "HUB-XINGSHI-TRACE-CORRUPTED" | "HUB-SCHEDULE-NOT-FOUND" | "HUB-SCHEDULE-CONFLICT"
        | "HUB-SCHEDULE-INVALID" | "HUB-SCHEDULER-NOT-RUNNING" | "HUB-CAPABILITY-ARGUMENTS-INVALID"
        | "HUB-CAPABILITY-POLICY-DENIED" | "HUB-CAPABILITY-HANDLER-FAILED" | "HUB-CAPABILITY-RESULT-INVALID"
        | "HUB-CAPABILITY-EXECUTION-TIMEOUT" | "HUB-CAPABILITY-EXECUTION-CANCELLED"
        | "yichen.tool_gateway_failed" | "xingshi.formal.execution_failed" | "xingshi.formal.model_error"
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use chrono::FixedOffset;
    use serde_json::json;

    use super::*;

    const SUFFIX: &str = "0123456789abcdef";
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct Fixture {
        root: PathBuf,
        logs: PathBuf,
        yichen: PathBuf,
        beichen: PathBuf,
        workbench: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let base = std::env::temp_dir().canonicalize().unwrap();
            let root = loop {
                let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
                let path = base.join(format!("yichen-support-export-test-{}-{sequence}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => break path,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("test directory: {error}"),
                }
            };
            let logs = root.join("logs");
            let yichen = logs.join("yichen");
            let beichen = root.join("beichen-support");
            let workbench = logs.join("llm_workbench");
            for directory in [&logs, &yichen, &beichen, &workbench] {
                fs::create_dir(directory).unwrap();
            }
            Self { root, logs, yichen, beichen, workbench }
        }

        fn sources(&self) -> Sources<'_> {
            Sources {
                yichen: &self.yichen,
                beichen: Some(&self.beichen),
                workbench: &self.workbench,
            }
        }

        fn destination(&self, suffix: &str) -> PathBuf {
            self.logs.join(format!("support-export-2026-01-02-{suffix}"))
        }

        fn seed_all(&self) {
            write_rows(&self.yichen.join("yichen-support-2026-01-02.jsonl"),
                &[row("yichen_desktop", "2026-01-02T02:00:00Z")]);
            write_rows(&self.beichen.join("system_events_2026-01-02.jsonl"),
                &[system_row("2026-01-02T02:00:00Z")]);
            write_rows(&self.workbench.join("workbench-support-2026-01-02.jsonl"),
                &[row("llm_workbench", "2026-01-02T02:00:00Z")]);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn now() -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-01-02T12:00:00+08:00").unwrap()
    }

    fn row(source: &str, timestamp: &str) -> Value {
        json!({
            "schema_version": 1,
            "source": source,
            "recorded_at_unix_ms": DateTime::parse_from_rfc3339(timestamp).unwrap().timestamp_millis()
        })
    }

    fn system_row(timestamp: &str) -> Value {
        json!({"diagnostic_version": 2, "record_kind": "system", "timestamp": timestamp})
    }

    fn encode(row: &Value) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(row).unwrap();
        bytes.push(b'\n');
        bytes
    }

    fn write_rows(path: &Path, rows: &[Value]) {
        let mut bytes = Vec::new();
        for row in rows {
            bytes.extend_from_slice(&encode(row));
        }
        fs::write(path, bytes).unwrap();
    }

    fn read_rows(path: &Path) -> Vec<Value> {
        let bytes = fs::read(path).unwrap();
        bytes.split(|byte| *byte == b'\n').filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap()).collect()
    }

    fn run(fixture: &Fixture) -> (OpenSupportLogsResult, PathBuf) {
        let calls = Cell::new(0);
        let destination = fixture.destination(SUFFIX);
        let result = export_daily(&fixture.logs, fixture.sources(), now(), SUFFIX, || Ok(()), |path| {
            calls.set(calls.get() + 1);
            assert_eq!(path, destination.as_path());
            assert!(path.is_dir());
            Ok(())
        });
        assert_eq!(calls.get(), 1);
        (result, destination)
    }

    #[test]
    fn local_day_collects_all_three_shareable_sources_and_opens_only_one_directory() {
        let fixture = Fixture::new();
        let start = row("yichen_desktop", "2026-01-01T16:00:00Z");
        let end = row("yichen_desktop", "2026-01-02T15:59:59.999Z");
        write_rows(&fixture.yichen.join("yichen-support-2026-01-01.jsonl"), &[
            row("yichen_desktop", "2026-01-01T15:59:59.999Z"), start.clone(),
        ]);
        let current = fixture.yichen.join("yichen-support-2026-01-02.jsonl");
        write_rows(&current, &[end.clone(), row("yichen_desktop", "2026-01-02T16:00:00Z")]);
        write_rows(&fixture.yichen.join("yichen-support-2026-01-03.jsonl"),
            &[row("yichen_desktop", "2026-01-03T00:00:00Z")]);
        // Even a correctly shaped current-day row outside the filename window is ignored.
        write_rows(&fixture.yichen.join("yichen-support-2025-12-31.jsonl"), &[start.clone()]);
        fs::write(fixture.yichen.join("private.jsonl"), b"not a support source\n").unwrap();
        let trace = json!({
            "diagnostic_version": 2, "record_kind": "trace",
            "timestamp": "2026-01-01T00:00:00Z", "recorded_at": "2026-01-01T16:00:00Z"
        });
        let debug = json!({
            "diagnostic_version": 2, "record_kind": "debug", "timestamp": "2026-01-02T15:59:59.999Z"
        });
        write_rows(&fixture.beichen.join("system_events_2026-01-01.jsonl"), &[trace.clone()]);
        write_rows(&fixture.beichen.join("system_events_2026-01-02.jsonl"), &[debug.clone()]);
        let workbench = row("llm_workbench", "2026-01-01T16:00:00Z");
        write_rows(&fixture.workbench.join("workbench-support-2026-01-01.jsonl"), &[workbench.clone()]);
        let original = fs::read(&current).unwrap();
        let (result, directory) = run(&fixture);
        assert_eq!(result.date, "2026-01-02");
        assert_eq!(result.folder, SupportFolderStatus::OpenRequested);
        assert_eq!([result.yichen, result.beichen, result.workbench], [SupportCopyStatus::Copied; 3]);
        assert_eq!(read_rows(&directory.join(OUTPUT_NAMES[0])), vec![start, end]);
        assert_eq!(read_rows(&directory.join(OUTPUT_NAMES[1])), vec![trace, debug]);
        assert_eq!(read_rows(&directory.join(OUTPUT_NAMES[2])), vec![workbench]);
        assert_eq!(fs::read(&current).unwrap(), original);
        let mut names: Vec<_> = fs::read_dir(&directory).unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        let mut expected: Vec<_> = OUTPUT_NAMES.iter().map(|name| name.to_string()).collect();
        expected.sort();
        assert_eq!(names, expected);
        let ipc = serde_json::to_value(&result).unwrap();
        assert_eq!(ipc.as_object().unwrap().len(), 7);
        assert!(ipc.get("path").is_none());
        assert!(ipc.get("directory").is_none());
    }

    #[test]
    fn bc01_beichen_request_export_preserves_only_safe_timeout_and_revalidation_fields() {
        const PRIVATE: &str = "private.sentinel";
        let mut row = json!({
            "event": "beichen_request_failure", "phase": "ordinary_revalidation_finished",
            "outcome": "failed", "operation": "settings.work_mode.read", "error_kind": "protocol_failed",
            "worker_generation": 1, "request_sequence": 9, "elapsed_ms": 51, "request_timeout_ms": 5000,
            "request_id": PRIVATE, "payload": {"work_mode": PRIVATE}, "stderr": PRIVATE,
        });
        let mut out = Fields::new();
        project_desktop(row.as_object().unwrap(), &mut out, Domain::Yichen);
        assert_eq!(Value::Object(out), json!({
            "event": "beichen_request_failure", "phase": "ordinary_revalidation_finished",
            "outcome": "failed", "operation": "settings.work_mode.read", "error_kind": "protocol_failed",
            "worker_generation": 1, "request_sequence": 9, "elapsed_ms": 51, "request_timeout_ms": 5000,
        }));

        row["error_kind"] = json!(PRIVATE);
        let mut out = Fields::new();
        project_desktop(row.as_object().unwrap(), &mut out, Domain::Yichen);
        assert_eq!(out["operation"], "settings.work_mode.read");
        assert!(!out.contains_key("error_kind"));
        assert!(!serde_json::to_string(&out).unwrap().contains(PRIVATE));

        row["operation"] = json!("settings.work_mode.switch");
        let mut out = Fields::new();
        project_desktop(row.as_object().unwrap(), &mut out, Domain::Yichen);
        assert!(!out.contains_key("operation"));
        assert!(!out.contains_key("event"));

        // Reports written before BC-01 have no outcome or error kind.
        row["phase"] = json!("ordinary_response_deadline");
        row["operation"] = json!("other");
        let mut out = Fields::new();
        project_desktop(row.as_object().unwrap(), &mut out, Domain::Yichen);
        assert_eq!(out["event"], "beichen_request_failure");
        assert_eq!(out["operation"], "other");
        assert_eq!(out["request_sequence"], 9);
        assert!(!out.contains_key("outcome"));

        row["phase"] = json!("ordinary_unresolved_limit");
        row["error_code"] = json!(BEICHEN_ORDINARY_SLOTS_EXHAUSTED);
        let mut out = Fields::new();
        project_desktop(row.as_object().unwrap(), &mut out, Domain::Yichen);
        assert_eq!(out["error_code"], BEICHEN_ORDINARY_SLOTS_EXHAUSTED);
        assert!(!serde_json::to_string(&out).unwrap().contains(PRIVATE));
    }

    #[test]
    fn workbench_catalog_read_export_uses_only_known_projection_fields() {
        let row = json!({"event":"workbench_catalog_read", "resource":"browser", "phase":"mailbox",
            "outcome":"busy", "resolve_busy":1, "mailbox_busy":2, "elapsed_ms":30,
            "gateway_request_id":"private.sentinel", "person_id":"private.sentinel",
            "payload":{"catalog":"private.sentinel"}});
        let mut out = Fields::new();
        project_desktop(row.as_object().unwrap(), &mut out, Domain::Workbench);
        assert_eq!(out["event"], "workbench_catalog_read");
        assert_eq!(out["outcome"], "busy");
        assert_eq!(out["mailbox_busy"], 2);
        assert_eq!(out["elapsed_ms"], 30);
        assert!(!serde_json::to_string(&out).unwrap().contains("private.sentinel"));
        assert!(!out.contains_key("payload"));
    }

    #[test]
    fn shareable_rows_rebuild_known_fields_without_prompt_headers_or_tools() {
        const PRIVATE: &str = "private.sentinel";
        const TRACE: &str = "0123456789abcdef0123456789abcdef";
        const TURN: &str = "aabbccdd01234567aabbccdd01234567";
        let fixture = Fixture::new();
        let time = "2026-01-02T02:00:00Z";
        let yichen = json!({
            "schema_version": 1, "source": "yichen_desktop", "recorded_at_unix_ms": 1767319200000_i64,
            "event": "beichen_conversation_observation", "stage": "agent.conversation_diagnostics_response_invalid",
            "reason": "projection_schema", "trace_id": TRACE
        });
        let workbench = json!({
            "schema_version": 1, "source": "llm_workbench", "recorded_at_unix_ms": 1767319200000_i64,
            "event": "workbench_conversation_observation", "stage": "terminal", "outcome": "failed",
            "turn_id": TURN, "trace_id": TRACE, "error_code": "llm.interactive.final_reply_missing"
        });
        let request = json!({
            "schema_version": 1, "source": "llm_workbench", "recorded_at_unix_ms": 1767319200000_i64,
            "event": "workbench_request", "operation": "conversation_turn", "request_outcome": "returned",
            "turn_id": TURN, "trace_id": TRACE, "elapsed_ms": 3
        });
        let beichen = json!({
            "diagnostic_version": 2, "record_kind": "trace", "recorded_at": time,
            "name": "llm.task.failed", "source_component": "beichen.llm_gateway", "severity": "error",
            "detail": {"trace_id": TRACE, "error_code": "REMOTE-006", "retryable": false,
                       "usage": {"input_tokens": 13}}
        });
        let mut forged = beichen.clone();
        forged["recorded_at"] = json!("2026-01-02T10:00:00+08:00");
        forged["timestamp"] = json!(PRIVATE);
        forged["detail"]["reason_code"] = json!(PRIVATE);
        forged["detail"]["trace_record_id"] = json!(PRIVATE);
        forged["detail"]["usage"]["raw"] = json!(PRIVATE);
        forged["detail"]["tools"] = json!([{"name": PRIVATE}]);
        let mut forged_request = request.clone();
        forged_request["version"] = json!(PRIVATE);
        forged_request["error_code"] = json!(PRIVATE);
        let mut forged_workbench = workbench.clone();
        forged_workbench["release_slot"] = json!(TRACE);
        let mut forged_yichen = yichen.clone();
        forged_yichen["operation"] = json!(PRIVATE);
        for row in [&mut forged_yichen, &mut forged, &mut forged_workbench, &mut forged_request] {
            row["prompt"] = json!(PRIVATE);
            row["header"] = json!({"authorization": PRIVATE});
            row["tools"] = json!([{"name": PRIVATE}]);
        }
        write_rows(&fixture.yichen.join("yichen-support-2026-01-02.jsonl"), &[forged_yichen]);
        write_rows(&fixture.beichen.join("system_events_2026-01-02.jsonl"), &[forged]);
        write_rows(&fixture.workbench.join("workbench-support-2026-01-02.jsonl"), &[forged_request, forged_workbench]);

        let (result, directory) = run(&fixture);
        assert_eq!([result.yichen, result.beichen, result.workbench], [SupportCopyStatus::Copied; 3]);
        assert_eq!(read_rows(&directory.join(OUTPUT_NAMES[0])), [yichen]);
        assert_eq!(read_rows(&directory.join(OUTPUT_NAMES[1])), [beichen]);
        assert_eq!(read_rows(&directory.join(OUTPUT_NAMES[2])), [request, workbench]);
        for name in OUTPUT_NAMES {
            assert!(!fs::read_to_string(directory.join(name)).unwrap().contains(PRIVATE));
        }
    }

    #[test]
    fn beichen_summaries_keep_only_fixed_counter_and_observation_fields() {
        let fixture = Fixture::new();
        let mut dropped = system_row("2026-01-02T02:00:00Z");
        dropped["name"] = json!("system_events.dropped");
        dropped["detail"] = json!({"counts": {"repeat_limited": 6, "private.counter": 8, "queue_full": "private.reason"}});
        let mut repeated = system_row("2026-01-02T02:00:00Z");
        repeated["name"] = json!("system_events.monitoring_repeated");
        repeated["detail"] = json!({
            "task_name": "schedule_event_source", "observation": "scheduler.tick_failed", "repeat_count": 3,
            "first_repeated_at": "2026-01-02T10:00:00+08:00", "last_repeated_at": "private.text",
            "latest": {"error_code": "HUB-SCHEDULER-NOT-RUNNING", "prompt": "private.prompt",
                       "latest": {"error_code": "REMOTE-006"}}
        });
        write_rows(&fixture.beichen.join("system_events_2026-01-02.jsonl"), &[dropped, repeated]);

        let (result, directory) = run(&fixture);
        assert_eq!(result.beichen, SupportCopyStatus::Copied);
        let rows = read_rows(&directory.join(OUTPUT_NAMES[1]));
        assert_eq!(rows[0]["detail"], json!({"counts": {"repeat_limited": 6}}));
        assert_eq!(rows[1]["detail"], json!({
            "task_name": "schedule_event_source", "observation": "scheduler.tick_failed", "repeat_count": 3,
            "first_repeated_at": "2026-01-02T02:00:00Z", "latest": {"error_code": "HUB-SCHEDULER-NOT-RUNNING"}
        }));
    }

    #[test]
    fn negative_offset_includes_the_next_utc_filename_but_not_the_next_local_day() {
        let fixture = Fixture::new();
        let start = row("yichen_desktop", "2026-01-02T07:00:00Z");
        let end = row("yichen_desktop", "2026-01-03T06:59:59.999Z");
        write_rows(&fixture.yichen.join("yichen-support-2026-01-02.jsonl"), &[
            row("yichen_desktop", "2026-01-02T06:59:59.999Z"), start.clone(),
        ]);
        write_rows(&fixture.yichen.join("yichen-support-2026-01-03.jsonl"), &[
            end.clone(), row("yichen_desktop", "2026-01-03T07:00:00Z"),
        ]);
        let calls = Cell::new(0);
        let result = export_daily(&fixture.logs, fixture.sources(),
            DateTime::parse_from_rfc3339("2026-01-02T12:00:00-07:00").unwrap(), SUFFIX,
            || Ok(()), |_| { calls.set(calls.get() + 1); Ok(()) });
        assert_eq!(result.yichen, SupportCopyStatus::Copied);
        assert_eq!(calls.get(), 1);
        assert_eq!(read_rows(&fixture.destination(SUFFIX).join(OUTPUT_NAMES[0])), vec![start, end]);
    }

    #[test]
    fn missing_and_unavailable_domains_have_empty_files_and_independent_statuses() {
        let fixture = Fixture::new();
        write_rows(&fixture.yichen.join("yichen-support-2026-01-02.jsonl"),
            &[row("yichen_desktop", "2026-01-02T02:00:00Z")]);
        fs::remove_dir(&fixture.workbench).unwrap();
        let mut sources = fixture.sources();
        sources.beichen = None;
        let result = export_daily(&fixture.logs, sources, now(), SUFFIX, || Ok(()), |_| Ok(()));
        assert_eq!(result.folder, SupportFolderStatus::OpenRequested);
        assert_eq!(result.yichen, SupportCopyStatus::Copied);
        assert_eq!(result.beichen, SupportCopyStatus::Unavailable);
        assert_eq!(result.workbench, SupportCopyStatus::NotFound);
        for name in &OUTPUT_NAMES[1..] {
            assert!(fs::read(fixture.destination(SUFFIX).join(name)).unwrap().is_empty());
        }
        assert!(!fixture.workbench.exists());
    }

    #[test]
    fn invalid_foreign_overlong_and_torn_rows_are_omitted_without_fake_events() {
        let fixture = Fixture::new();
        let first = row("yichen_desktop", "2026-01-02T01:00:00Z");
        let second = row("yichen_desktop", "2026-01-02T02:00:00Z");
        let mut oversized = first.clone();
        oversized["padding"] = json!("x".repeat(MAX_LINE_BYTES));
        let mut wrong_version = first.clone();
        wrong_version["schema_version"] = json!(2);
        let mut bytes = encode(&first);
        bytes.extend_from_slice(b"not-json\n");
        bytes.extend_from_slice(&encode(&row("llm_workbench", "2026-01-02T01:00:00Z")));
        bytes.extend_from_slice(&encode(&wrong_version));
        bytes.extend_from_slice(&encode(&oversized));
        bytes.extend_from_slice(&encode(&second));
        bytes.extend_from_slice(&serde_json::to_vec(&first).unwrap());
        fs::write(fixture.yichen.join("yichen-support-2026-01-02.jsonl"), bytes).unwrap();
        let system = system_row("2026-01-02T01:00:00Z");
        let mut foreign = system.clone();
        foreign["record_kind"] = json!("other");
        write_rows(&fixture.beichen.join("system_events_2026-01-02.jsonl"), &[foreign, system.clone()]);
        write_rows(&fixture.workbench.join("workbench-support-2026-01-02.jsonl"), &[first.clone()]);
        let (result, directory) = run(&fixture);
        assert_eq!([result.yichen, result.beichen, result.workbench], [SupportCopyStatus::Incomplete; 3]);
        assert_eq!(read_rows(&directory.join(OUTPUT_NAMES[0])), vec![first, second]);
        assert_eq!(read_rows(&directory.join(OUTPUT_NAMES[1])), vec![system]);
        assert!(fs::read(directory.join(OUTPUT_NAMES[2])).unwrap().is_empty());
    }

    #[test]
    fn capped_input_keeps_only_complete_valid_rows_and_reports_incomplete() {
        let fixture = Fixture::new();
        let first = row("yichen_desktop", "2026-01-02T01:00:00Z");
        let mut source = File::create(fixture.yichen.join("yichen-support-2026-01-02.jsonl")).unwrap();
        source.write_all(&encode(&first)).unwrap();
        source.set_len(MAX_FILE_BYTES + 1).unwrap();
        drop(source);
        let (result, directory) = run(&fixture);
        assert_eq!(result.yichen, SupportCopyStatus::Incomplete);
        assert_eq!(read_rows(&directory.join(OUTPUT_NAMES[0])), vec![first]);
    }

    #[test]
    fn captured_length_ignores_append_and_detects_a_shortened_snapshot() {
        let fixture = Fixture::new();
        let path = fixture.yichen.join("yichen-support-2026-01-02.jsonl");
        let first = row("yichen_desktop", "2026-01-02T01:00:00Z");
        write_rows(&path, &[first.clone()]);
        let source = open_support_file(&path, false).unwrap();
        let captured = source.metadata().unwrap().len();
        OpenOptions::new().append(true).open(&path).unwrap()
            .write_all(&encode(&row("yichen_desktop", "2026-01-02T02:00:00Z"))).unwrap();
        let output_path = fixture.root.join("bounded-output");
        let mut output = File::create(&output_path).unwrap();
        let timezone = now().timezone();
        assert!(!copy_snapshot(source, captured, Domain::Yichen, now().date_naive(),
            &timezone, &mut output, &|| Ok(())).unwrap());
        assert_eq!(read_rows(&output_path), vec![first.clone()]);
        let full_length = fs::metadata(&path).unwrap().len();
        OpenOptions::new().write(true).open(&path).unwrap().set_len(captured).unwrap();
        let source = open_support_file(&path, false).unwrap();
        let short_output = fixture.root.join("short-output");
        let mut output = File::create(&short_output).unwrap();
        assert!(copy_snapshot(source, full_length, Domain::Yichen, now().date_naive(),
            &timezone, &mut output, &|| Ok(())).unwrap());
        assert_eq!(read_rows(&short_output), vec![first]);
    }

    #[test]
    fn hardlinked_sources_are_rejected_before_reading() {
        let fixture = Fixture::new();
        let foreign = fixture.root.join("linked-source");
        write_rows(&foreign, &[row("yichen_desktop", "2026-01-02T01:00:00Z")]);
        let original = fs::read(&foreign).unwrap();
        fs::hard_link(&foreign, fixture.yichen.join("yichen-support-2026-01-02.jsonl")).unwrap();
        let (result, directory) = run(&fixture);
        assert_eq!(result.yichen, SupportCopyStatus::UnsafePath);
        assert!(fs::read(directory.join(OUTPUT_NAMES[0])).unwrap().is_empty());
        assert_eq!(fs::read(&foreign).unwrap(), original);
        #[cfg(unix)]
        {
            let fixture = Fixture::new();
            let foreign = fixture.root.join("symlink-source");
            write_rows(&foreign, &[row("yichen_desktop", "2026-01-02T01:00:00Z")]);
            std::os::unix::fs::symlink(&foreign,
                fixture.yichen.join("yichen-support-2026-01-02.jsonl")).unwrap();
            let (result, directory) = run(&fixture);
            assert_eq!(result.yichen, SupportCopyStatus::UnsafePath);
            assert!(fs::read(directory.join(OUTPUT_NAMES[0])).unwrap().is_empty());
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn source_and_destination_redirected_ancestors_are_rejected() {
        let fixture = Fixture::new();
        let foreign = fixture.root.join("foreign-directory");
        fs::create_dir(&foreign).unwrap();
        let marker = foreign.join("system_events_2026-01-02.jsonl");
        write_rows(&marker, &[system_row("2026-01-02T01:00:00Z")]);
        let original = fs::read(&marker).unwrap();
        let redirect = fixture.root.join("redirect");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&foreign, &redirect).unwrap();
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .args(["/d", "/c", "mklink", "/J"]).arg(&redirect).arg(&foreign)
                .status().unwrap();
            assert!(status.success());
        }
        let mut sources = fixture.sources();
        sources.beichen = Some(&redirect);
        let result = export_daily(&fixture.logs, sources, now(), SUFFIX, || Ok(()), |_| Ok(()));
        assert_eq!(result.beichen, SupportCopyStatus::UnsafePath);
        assert!(fs::read(fixture.destination(SUFFIX).join(OUTPUT_NAMES[1])).unwrap().is_empty());
        let denied = export_daily(&redirect, fixture.sources(), now(), SUFFIX, || Ok(()),
            |_| panic!("must not open through a redirected root"));
        assert_eq!(denied.folder, SupportFolderStatus::UnsafePath);
        assert_eq!(fs::read(&marker).unwrap(), original);
        assert!(!foreign.join(format!("support-export-2026-01-02-{SUFFIX}")).exists());
        #[cfg(unix)]
        fs::remove_file(&redirect).unwrap();
        #[cfg(windows)]
        fs::remove_dir(&redirect).unwrap();
    }

    #[test]
    fn destination_is_create_only_and_file_creation_failure_never_opens() {
        let fixture = Fixture::new();
        let (_, directory) = run(&fixture);
        let marker = directory.join(OUTPUT_NAMES[0]);
        fs::write(&marker, b"keep existing destination").unwrap();
        let result = export_daily(&fixture.logs, fixture.sources(), now(), SUFFIX, || Ok(()),
            |_| panic!("must not reuse an existing destination"));
        assert_eq!(result.folder, SupportFolderStatus::Unavailable);
        assert_eq!(result.yichen, SupportCopyStatus::NotAttempted);
        assert_eq!(fs::read(&marker).unwrap(), b"keep existing destination");

        let fixture = Fixture::new();
        let directory = fixture.destination(SUFFIX);
        let conflict = directory.join(OUTPUT_NAMES[0]);
        let result = export_daily(&fixture.logs, fixture.sources(), now(), SUFFIX, || {
            if directory.is_dir() && !conflict.exists() {
                fs::write(&conflict, b"create-new conflict").unwrap();
            }
            Ok(())
        }, |_| panic!("must not open after output creation failed"));
        assert_eq!(result.folder, SupportFolderStatus::WriteFailed);
        assert_eq!(fs::read(&conflict).unwrap(), b"create-new conflict");
    }

    #[test]
    fn failed_output_writes_are_not_reported_as_copied() {
        let fixture = Fixture::new();
        fixture.seed_all();
        let path = fixture.root.join("read-only-output");
        fs::write(&path, b"").unwrap();
        let mut output = File::open(&path).unwrap();
        assert_eq!(copy_domain(Some(&fixture.yichen), Domain::Yichen, now().date_naive(),
            &now().timezone(), &mut output, &|| Ok(())), Err(CopyAbort::WriteFailed));
    }

    #[test]
    fn every_guard_failure_including_between_domains_and_handoff_forbids_open() {
        let fixture = Fixture::new();
        fixture.seed_all();
        let checks = Cell::new(0_usize);
        let opens = Cell::new(0);
        let baseline = export_daily(&fixture.logs, fixture.sources(), now(), "ffffffffffffffff", || {
            checks.set(checks.get() + 1);
            Ok(())
        }, |path| {
            opens.set(opens.get() + 1);
            assert_eq!(path.parent(), Some(fixture.logs.as_path()));
            assert!(path.is_dir());
            Ok(())
        });
        assert_eq!(baseline.folder, SupportFolderStatus::OpenRequested);
        assert_eq!(opens.get(), 1);
        let mut saw_completed_first_domain = false;
        for failure_at in 1..=checks.get() {
            let current = Cell::new(0_usize);
            let suffix = format!("{failure_at:016x}");
            let result = export_daily(&fixture.logs, fixture.sources(), now(), &suffix, || {
                current.set(current.get() + 1);
                if current.get() == failure_at { Err("identity.authentication_required") } else { Ok(()) }
            }, |_| panic!("scope change must never hand off to the shell"));
            assert_eq!(result.folder, SupportFolderStatus::ScopeChanged);
            saw_completed_first_domain |= result.yichen == SupportCopyStatus::Copied
                && result.beichen == SupportCopyStatus::ScopeChanged;
            if failure_at == 1 {
                assert!(!fixture.destination(&suffix).exists());
            }
            if failure_at == checks.get() {
                assert_eq!([result.yichen, result.beichen, result.workbench], [SupportCopyStatus::Copied; 3]);
            }
        }
        assert!(saw_completed_first_domain);
    }
}
