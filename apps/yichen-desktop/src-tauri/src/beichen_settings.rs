use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, State};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, TraceContext};

use crate::auth::DesktopIdentityState;
use crate::beichen::DesktopBeichenState;
use crate::governance_credentials::VerifiedWorkModeSwitchReauth;
use crate::ipc;
use crate::postgres::DesktopPostgresState;

const WORK_MODE_READ_COMMAND: &str = "beichen.settings.work_mode.read";
const WORK_MODE_SWITCH_COMMAND: &str = "beichen.settings.work_mode.switch";
const WORK_MODE_SWITCH_CANDIDATE_VERSION: &str = "beichen.work_mode_switch.v1";
const SEQUENCE_MONITOR_COMMAND: &str = "beichen.settings.sequence.monitoring";
const SEQUENCE_SKILL_REVEAL_COMMAND: &str = "beichen.settings.sequence.skill_reveal";
const SEQUENCE_EDIT_COMMAND: &str = "beichen.settings.sequence.edit";
const FILE_UNAVAILABLE: &str = "beichen.sequence.skill_file_unavailable";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SkillOrigin { Material, Protocol }

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillIdentity {
    origin: SkillOrigin,
    ref_id: String,
    version: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SkillRevealRequest {
    identity: SkillIdentity,
    content_pin: String,
    ordinal: u16,
    sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SkillRoot { Candidate, Official }

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillRevealLocator {
    root_kind: SkillRoot,
    relative_path: String,
    size_bytes: u64,
    sha256: String,
}

fn lowercase_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate_skill_reveal(value: &SkillRevealRequest) -> Result<(), &'static str> {
    if value.identity.ref_id.is_empty() || value.identity.ref_id.len() > 256
        || !value.identity.ref_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        || value.identity.version.is_empty() || value.identity.version.len() > 128
        || value.identity.version.trim() != value.identity.version || value.identity.version.chars().any(char::is_control)
        || value.ordinal >= 4096 || !lowercase_sha256(&value.sha256) || !lowercase_sha256(&value.content_pin) {
        return Err(FILE_UNAVAILABLE);
    }
    Ok(())
}

fn skill_locator_components(locator: &SkillRevealLocator) -> Result<Vec<&str>, &'static str> {
    if locator.relative_path.len() > 1024 || locator.size_bytes > 64 * 1024 * 1024
        || !lowercase_sha256(&locator.sha256) {
        return Err(FILE_UNAVAILABLE);
    }
    let parts: Vec<_> = locator.relative_path.split('/').collect();
    if parts.iter().any(|part| part.is_empty() || matches!(*part, "." | "..")
        || part.ends_with(['.', ' ']) || part.encode_utf16().count() > 255
        || part.chars().any(|ch| ch.is_control() || matches!(ch, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*'))) {
        return Err(FILE_UNAVAILABLE);
    }
    match (&locator.root_kind, parts.as_slice()) {
        (SkillRoot::Candidate, [candidate, "materials", _, ..])
            if parts.len() >= 4 && candidate.strip_prefix("tool_").is_some_and(lowercase_sha256) => Ok(parts),
        (SkillRoot::Official, [name, "SKILL.md" | "flow.json"])
            if matches!(*name, "data-chart-design" | "media-reading" | "sequence-authoring" | "beichen-operating" | "yichen-operating" | "workbench-use") => Ok(parts),
        _ => Err(FILE_UNAVAILABLE),
    }
}

#[cfg(windows)]
fn reveal_verified_skill_file(
    root: &std::path::Path, locator: &SkillRevealLocator,
    commit: impl FnOnce(&std::path::Path) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    use std::ffi::OsStr;
    use yichen_file_native::NativeDirectory;
    let parts = skill_locator_components(locator)?;
    let (leaf, parent) = parts.split_last().ok_or(FILE_UNAVAILABLE)?;
    let mut directory = NativeDirectory::open_trusted(root).map_err(|_| FILE_UNAVAILABLE)?;
    for part in parent {
        directory = directory.open_directory(OsStr::new(part)).map_err(|_| FILE_UNAVAILABLE)?;
    }
    // Native handle checks also reject reparse points and multi-link files.
    let mut file = directory.open_file(OsStr::new(leaf), false).map_err(|_| FILE_UNAVAILABLE)?;
    let state = file.snapshot().map_err(|_| FILE_UNAVAILABLE)?;
    if state.length != locator.size_bytes {
        return Err(FILE_UNAVAILABLE);
    }
    let mut hash = Sha256::new();
    let mut offset = 0;
    while offset < state.length {
        let length = (state.length - offset).min(1024 * 1024) as u32;
        hash.update(file.read_range(state, offset, length).map_err(|_| FILE_UNAVAILABLE)?);
        offset += u64::from(length);
    }
    if format!("{:x}", hash.finalize()) != locator.sha256 || file.snapshot().map_err(|_| FILE_UNAVAILABLE)? != state {
        return Err(FILE_UNAVAILABLE);
    }
    let target = parts.iter().fold(root.to_path_buf(), |base, part| base.join(part));
    commit(&target)
}

#[tauri::command]
pub(crate) fn beichen_settings_sequence_skill_reveal(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<SkillRevealRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_command(&request, SEQUENCE_SKILL_REVEAL_COMMAND)?;
    validate_skill_reveal(&request.payload)?;
    #[cfg(not(windows))]
    {
        let _ = (app, identity, trace);
        Err(FILE_UNAVAILABLE)
    }
    #[cfg(windows)]
    {
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let person = authenticated_settings_person(&app, &identity)?;
        if person != scope.native.owner_person_id { return Err(FILE_UNAVAILABLE); }
        let beichen = app.state::<DesktopBeichenState>();
        let worker = beichen.native_settings_worker_scope(&person)?;
        let selection = serde_json::to_value(&request.payload).map_err(|_| FILE_UNAVAILABLE)?;
        let reply = beichen.sequence_skill_reveal_locator(&person, worker, selection, &trace).map_err(|_| FILE_UNAVAILABLE)?;
        let locator: SkillRevealLocator = serde_json::from_value(reply).map_err(|_| FILE_UNAVAILABLE)?;
        if locator.sha256 != request.payload.sha256 {
            return Err(FILE_UNAVAILABLE);
        }
        let (_, program, data) = beichen.offline_notebook_restore_roots(&person)?;
        let root = match (&request.payload.identity.origin, &locator.root_kind) {
            (SkillOrigin::Protocol, SkillRoot::Official) => program.join("core/beichen_hub/sequence_protocol/official_skills"),
            (SkillOrigin::Material, SkillRoot::Candidate) => data.join("runtime_state/beichen_hub/sequence_standard_author/candidates"),
            _ => return Err(FILE_UNAVAILABLE),
        };
        reveal_verified_skill_file(&root, &locator, |path| {
            let _profile = beichen.try_normal_profile_read(&person)?;
            if beichen.native_settings_worker_scope(&person)? != worker { return Err(FILE_UNAVAILABLE); }
            let _commit = identity.enter_interconnect_commit(&scope)?;
            yichen_platform_windows::WindowsResourceLocationOpener::new()
                .select_target(path, yichen_contracts::FileReferenceKind::File)
                .map_err(|_| FILE_UNAVAILABLE)
        })?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, json!({"opened":true}))
            .map_err(|_| "desktop.response_envelope_unavailable")
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SequenceMonitoringRequest {
    Snapshot { harness: SequenceHarness, view: SequenceMonitorView, offset: u32, expected: Option<String> },
    ApplyRules { operation_id: String, expected_revision: u64, rules: SequenceMonitorRules },
    SetCallerAccess { operation_id: String, expected_revision: u64,
        target: SequenceResourceTarget, flags: SequenceCallerFlags,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changed_field: Option<SequenceCallerField> },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SequenceCallerField { Beichen, Workbench }

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SequenceHarness { Beichen, Workbench }

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SequenceMonitorView { Overview, Tools, Mcp, Skills }

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SequenceResourceKind { ToolGroup, Mcp, Skill, Ability }

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SequenceResourceTarget {
    kind: SequenceResourceKind,
    id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SequenceCallerFlags { beichen: bool, workbench: bool }

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SequenceMonitorRules {
    error_threshold: u32,
    request_threshold: Option<u32>,
    token_threshold: Option<u32>,
    relative_request_threshold: Option<f64>,
    relative_token_threshold: Option<f64>,
    duration_ms_threshold: Option<u32>,
    relative_duration_threshold: Option<f64>,
    minimum_samples: u8,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SequenceEditSettingsRequest {
    List,
    Preview { proposal_id: String, candidate_sha256: String },
    Grant { proposal_id: String, candidate_sha256: String },
    Revoke { proposal_id: String, candidate_sha256: String },
}

pub(crate) fn sequence_edit_viewer(scope: &crate::auth::AuthenticatedInterconnectScope) -> Value {
    json!({
        "owner_person_id": scope.native.owner_person_id,
        "subject_id": scope.native.native_principal_id,
        "workspace_id": scope.native.personal_workspace_id,
        "identity_epoch": scope.epoch,
    })
}

fn sequence_edit_renderer<R: tauri::Runtime>(webview: &tauri::Webview<R>) -> Result<(), &'static str> {
    if crate::ipc_caller::is_main_renderer(webview) { Ok(()) } else { Err("beichen.sequence.edit_denied") }
}

#[tauri::command]
pub(crate) fn beichen_settings_sequence_edit(
    app: AppHandle,
    webview: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<SequenceEditSettingsRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    const DENIED: &str = "beichen.sequence.edit_denied";
    sequence_edit_renderer(&webview)?;
    let trace = validate_command(&request, SEQUENCE_EDIT_COMMAND)?;
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    let person = authenticated_settings_person(&app, &identity)?;
    if person != scope.native.owner_person_id {
        return Err(DENIED);
    }
    use SequenceEditSettingsRequest::*;
    let (action, reference) = match &request.payload {
        List => ("list", None),
        Preview { proposal_id, candidate_sha256 } => ("preview", Some((proposal_id, candidate_sha256))),
        Grant { proposal_id, candidate_sha256 } => ("grant", Some((proposal_id, candidate_sha256))),
        Revoke { proposal_id, candidate_sha256 } => ("revoke", Some((proposal_id, candidate_sha256))),
    };
    let arguments = if let Some((proposal_id, candidate)) = reference {
        if proposal_id.len() != 32 || !proposal_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || !lowercase_sha256(candidate) {
            return Err(DENIED);
        }
        json!({"proposal_id": proposal_id, "candidate_sha256": candidate})
    } else { json!({}) };
    let beichen = app.state::<DesktopBeichenState>();
    let worker = beichen.native_settings_worker_scope(&person)?;
    identity.check_interconnect_scope(&scope)?;
    let reply = beichen.sequence_edit_settings(&person, worker,
        json!({"viewer":sequence_edit_viewer(&scope), "action":action, "arguments":arguments}), &trace)
        .map_err(|_| DENIED)?;
    identity.check_interconnect_scope(&scope)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, reply)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn beichen_settings_sequence_monitoring(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<SequenceMonitoringRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_command(&request, SEQUENCE_MONITOR_COMMAND)?;
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    let person_id = authenticated_settings_person(&app, &identity)?;
    if person_id != scope.native.owner_person_id {
        return Err("beichen.sequence.monitoring_denied");
    }
    let operation = match &request.payload {
        SequenceMonitoringRequest::Snapshot { view, offset, expected, .. } => {
            if *offset > 100_000 || (*offset > 0 && (expected.is_none() || matches!(view, SequenceMonitorView::Overview))) || expected.as_ref().is_some_and(|value|
                value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))) {
                return Err("beichen.sequence.monitoring_denied");
            }
            "settings.sequence.monitoring.read"
        }
        SequenceMonitoringRequest::ApplyRules { .. } => "settings.sequence.monitoring.rules",
        SequenceMonitoringRequest::SetCallerAccess { target, .. } => {
            if target.id.is_empty() || target.id.len() > 128 || !target.id.bytes().all(|b|
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':')) {
                return Err("beichen.sequence.monitoring_denied");
            }
            "settings.sequence.monitoring.caller_access"
        }
    };
    let mut selection = serde_json::to_value(request.payload).map_err(|_| "beichen.sequence.monitoring_denied")?;
    selection.as_object_mut().ok_or("beichen.sequence.monitoring_denied")?.remove("action");
    let beichen = app.state::<DesktopBeichenState>();
    beichen.ensure_person_ready(&person_id)?;
    identity.check_interconnect_scope(&scope)?;
    let started = Instant::now();
    let result = beichen.settings_operation(&person_id, operation,
        json!({"owner_person_id":person_id,"selection":selection}), &trace)
        .map_err(|error| sequence_monitoring_failure(&error.code, &trace, started.elapsed()))?;
    identity.check_interconnect_scope(&scope)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn sequence_monitoring_failure(code: &str, trace: &TraceContext, elapsed: Duration) -> &'static str {
    const UNAVAILABLE: &str = "beichen.sequence.monitoring_unavailable";
    const PUBLIC_CODES: &[&str] = &[
        "beichen.operation_busy",
        "beichen.sequence.monitoring_conflict",
        "beichen.sequence.monitoring_denied",
        "beichen.sequence.monitoring_outcome_unknown",
    ];
    const DIAGNOSTIC_ONLY_CODES: &[&str] = &[
        "beichen.identity_owner_mismatch",
        "beichen.not_ready",
        "beichen.not_running",
        "beichen.protocol_disconnected",
        "beichen.protocol_failed",
        "beichen.protocol_timed_out",
        "beichen.request_cancelled",
        "beichen.request_owner_mismatch",
        "beichen.request_timed_out",
        "beichen.state_unavailable",
        "sidecar.handler_failed",
    ];
    let public_code = PUBLIC_CODES.iter().copied().find(|known| *known == code);
    let diagnostic_code = public_code
        .or_else(|| DIAGNOSTIC_ONLY_CODES.iter().copied().find(|known| *known == code))
        .unwrap_or(UNAVAILABLE);
    crate::interconnect_debug::record_correlated(
        "beichen.sequence.monitoring.failed",
        Some(diagnostic_code),
        elapsed.as_millis().try_into().unwrap_or(u64::MAX),
        None,
        None,
        Some(&trace.trace_id),
        None,
    );
    public_code.unwrap_or(UNAVAILABLE)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenWorkModeReadRequest {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenWorkModeSwitchRequest {
    pub(crate) target_work_mode_id: u64,
    pub(crate) password: String,
}

#[tauri::command]
pub(crate) fn beichen_settings_work_mode_read(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<BeichenWorkModeReadRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_command(&request, WORK_MODE_READ_COMMAND)?;
    let person_id = authenticated_settings_person(&app, &identity)?;
    let beichen = app.state::<DesktopBeichenState>();
    beichen.ensure_person_ready(&person_id)?;
    let result = beichen
        .settings_operation(&person_id, "settings.work_mode.read", json!({}), &trace)
        .map_err(|error| match error.code.as_str() {
            "beichen.operation_busy" => "beichen.operation_busy",
            "beichen.ordinary_request_slots_exhausted" => "beichen.ordinary_request_slots_exhausted",
            _ => "beichen.settings.work_mode_read_failed",
        })?;
    validate_work_mode_projection(&result, None)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn beichen_settings_work_mode_switch(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    mut request: CommandEnvelope<BeichenWorkModeSwitchRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_command(&request, WORK_MODE_SWITCH_COMMAND)?;
    validate_switch_payload(&request.payload)?;
    let person_id = authenticated_settings_person(&app, &identity)?;
    ensure_postgres_workspace(&app, &person_id, &postgres)?;

    let candidate_sha256 =
        work_mode_switch_candidate_sha256(&person_id, request.payload.target_work_mode_id)?;
    let proposal_id = format!("workmodeswitch:{}", &candidate_sha256[..32]);
    let now_unix_ms = ipc::unix_time_ms()?;
    let reauth = crate::governance_credentials::issue_work_mode_switch_reauth(
        &identity,
        &postgres,
        &person_id,
        std::mem::take(&mut request.payload.password),
        proposal_id.clone(),
        candidate_sha256.clone(),
        now_unix_ms,
    )
    .map_err(|_| "beichen.settings.work_mode_switch_reauth_failed")?;
    validate_switch_reauth(
        &reauth,
        &person_id,
        &proposal_id,
        &candidate_sha256,
        now_unix_ms,
    )?;

    let target_work_mode_id = request.payload.target_work_mode_id;
    let beichen = app.state::<DesktopBeichenState>();
    beichen.ensure_person_ready(&person_id)?;
    crate::governance_credentials::validate_privileged_reauth_authority(&identity, &postgres,
        &reauth.governance_actor_person_id, &reauth.authentication_source, reauth.credential_revision, reauth.issued_at_unix_ms,
        reauth.expires_at_unix_ms, false).map_err(|_| "beichen.settings.work_mode_switch_reauth_failed")?;
    let switched = beichen
        .settings_operation(
            &person_id,
            "settings.work_mode.switch",
            json!({
                "target_work_mode_id": target_work_mode_id,
                "modified_by": person_id,
            }),
            &trace,
        )
        .map_err(|error| work_mode_switch_rpc_error(&error.code))?;
    if switched.get("applied").and_then(Value::as_bool) != Some(true) {
        return Err("beichen.settings.work_mode_switch_unconfirmed");
    }

    // A successful UI response is built only from an independent authoritative
    // readback. The switch receipt alone is never presented as applied state.
    let readback = beichen
        .settings_operation(&person_id, "settings.work_mode.read", json!({}), &trace)
        .map_err(|_| "beichen.settings.work_mode_switch_unconfirmed")?;
    validate_work_mode_projection(&readback, Some(target_work_mode_id))?;
    let mut result = readback
        .as_object()
        .cloned()
        .ok_or("beichen.settings.work_mode_switch_unconfirmed")?;
    result.insert("applied".to_owned(), Value::Bool(true));
    result.insert("reauth_receipt_id".to_owned(), Value::String(reauth.receipt_id));
    result.insert("authentication_source".to_owned(), serde_json::to_value(reauth.authentication_source)
        .map_err(|_| "beichen.settings.work_mode_switch_unconfirmed")?);
    CommandResponseEnvelope::succeeded(trace, request.command_id, Value::Object(result))
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn work_mode_switch_rpc_error(code: &str) -> &'static str {
    match code {
        "beichen.ordinary_request_slots_exhausted" => "beichen.ordinary_request_slots_exhausted",
        // A lost reply cannot distinguish a rejected switch from a committed switch.
        "beichen.request_timed_out" | "beichen.protocol_timed_out" | "beichen.protocol_disconnected" => {
            "beichen.settings.work_mode_switch_unconfirmed"
        }
        _ => "beichen.settings.work_mode_switch_failed",
    }
}

fn validate_command<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn authenticated_settings_person(
    app: &AppHandle,
    identity: &DesktopIdentityState,
) -> Result<String, &'static str> {
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    crate::authenticated_workspace_database_key_for_person(app, &person_id)?;
    crate::ensure_authenticated_resource_store(app, &person_id)?;
    Ok(person_id)
}

fn ensure_postgres_workspace(
    app: &AppHandle,
    person_id: &str,
    postgres: &DesktopPostgresState,
) -> Result<(), &'static str> {
    let expected = crate::authenticated_workspace_database_key_for_person(app, person_id)?;
    if postgres.active_workspace_database_key()?.as_deref() == Some(expected.as_str()) {
        Ok(())
    } else {
        Err("resource.manager_session_interrupted")
    }
}

fn validate_switch_payload(payload: &BeichenWorkModeSwitchRequest) -> Result<(), &'static str> {
    if payload.target_work_mode_id == 0
        || payload.password.is_empty()
        || payload.password.chars().count() > 1_024
    {
        return Err("beichen.settings.work_mode_switch_invalid");
    }
    Ok(())
}

fn work_mode_switch_candidate_sha256(
    actor_person_id: &str,
    target_work_mode_id: u64,
) -> Result<String, &'static str> {
    if actor_person_id.trim().is_empty() || target_work_mode_id == 0 {
        return Err("beichen.settings.work_mode_switch_invalid");
    }
    let candidate = json!({
        "actor_person_id": actor_person_id,
        "candidate_version": WORK_MODE_SWITCH_CANDIDATE_VERSION,
        "target_work_mode_id": target_work_mode_id,
    });
    let encoded =
        serde_json::to_vec(&candidate).map_err(|_| "beichen.settings.work_mode_switch_invalid")?;
    Ok(format!("{:x}", Sha256::digest(encoded)))
}

fn validate_switch_reauth(
    reauth: &VerifiedWorkModeSwitchReauth,
    actor_person_id: &str,
    proposal_id: &str,
    candidate_sha256: &str,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    if reauth.receipt_id.is_empty()
        || reauth.actor_person_id != actor_person_id
        || reauth.proposal_id != proposal_id
        || reauth.candidate_sha256 != candidate_sha256
        || reauth.credential_revision == 0
        || reauth.issued_at_unix_ms == 0
        || reauth.issued_at_unix_ms > now_unix_ms
        || reauth.expires_at_unix_ms < now_unix_ms
        || reauth.expires_at_unix_ms <= reauth.issued_at_unix_ms
    {
        return Err("beichen.settings.work_mode_switch_reauth_failed");
    }
    Ok(())
}

fn validate_work_mode_projection(
    projection: &Value,
    expected_mode_id: Option<u64>,
) -> Result<(), &'static str> {
    let object = projection
        .as_object()
        .ok_or("beichen.settings.work_mode_response_invalid")?;
    let scope_key = object
        .get("scope_key")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or("beichen.settings.work_mode_response_invalid")?;
    let target = object
        .get("target_work_mode_id")
        .and_then(Value::as_u64)
        .filter(|value| *value > 0)
        .ok_or("beichen.settings.work_mode_response_invalid")?;
    if expected_mode_id.is_some_and(|expected| expected != target) {
        return Err("beichen.settings.work_mode_switch_unconfirmed");
    }
    let active_modes = object
        .get("persona")
        .and_then(Value::as_object)
        .and_then(|persona| persona.get("active_work_modes"))
        .and_then(Value::as_object)
        .ok_or("beichen.settings.work_mode_response_invalid")?;
    let active = match active_modes.get(scope_key) {
        Some(value) => value
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or("beichen.settings.work_mode_response_invalid")?,
        None => 1,
    };
    if active != target {
        return Err("beichen.settings.work_mode_response_invalid");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bc01_work_mode_switch_missing_reply_is_not_a_confirmed_failure() {
        for code in ["beichen.request_timed_out", "beichen.protocol_timed_out", "beichen.protocol_disconnected"] {
            assert_eq!(work_mode_switch_rpc_error(code), "beichen.settings.work_mode_switch_unconfirmed");
        }
        assert_eq!(work_mode_switch_rpc_error("sidecar.permission_denied"), "beichen.settings.work_mode_switch_failed");
        assert_eq!(work_mode_switch_rpc_error("beichen.ordinary_request_slots_exhausted"), "beichen.ordinary_request_slots_exhausted");
    }

    #[test]
    fn sequence_monitoring_failure_is_bounded_and_trace_correlated() {
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        let unavailable = "beichen.sequence.monitoring_unavailable";
        let cases = [
            ("beichen.operation_busy", "beichen.operation_busy", "beichen.operation_busy"),
            ("beichen.sequence.monitoring_conflict", "beichen.sequence.monitoring_conflict",
                "beichen.sequence.monitoring_conflict"),
            ("beichen.sequence.monitoring_denied", "beichen.sequence.monitoring_denied",
                "beichen.sequence.monitoring_denied"),
            ("beichen.sequence.monitoring_outcome_unknown", "beichen.sequence.monitoring_outcome_unknown",
                "beichen.sequence.monitoring_outcome_unknown"),
            ("sidecar.handler_failed", unavailable, "sidecar.handler_failed"),
            ("beichen.request_owner_mismatch", unavailable, "beichen.request_owner_mismatch"),
            ("beichen.sequence.monitoring_denied.private", unavailable, unavailable),
            ("I:/private/settings.json", unavailable, unavailable),
        ];
        let (_, capture) = crate::interconnect_debug::capture_records(|| {
            for (code, expected, _) in cases {
                assert_eq!(sequence_monitoring_failure(code, &trace, Duration::from_millis(7)), expected);
            }
        });
        let export: Value = serde_json::from_str(&capture).unwrap();
        let records = export["records"].as_array().unwrap();
        assert_eq!(records.len(), cases.len());
        for (record, (_, _, diagnostic)) in records.iter().zip(cases) {
            assert_eq!(record["stage"], "beichen.sequence.monitoring.failed");
            assert_eq!(record["correlation_id"], trace.trace_id.as_str());
            assert_eq!(record["elapsed_ms"], 7);
            assert_eq!(record["code"], diagnostic);
        }
        assert!(!capture.contains("private"));
    }

    #[test]
    fn sequence_edit_settings_capture_only_main_renderer() {
        let app = tauri::test::mock_app();
        let (main, child) = crate::ipc_caller::mock_main_with_child(&app);
        assert_eq!(sequence_edit_renderer(main.as_ref()), Ok(()));
        assert_eq!(sequence_edit_renderer(&child), Err("beichen.sequence.edit_denied"));
    }

    #[test]
    fn sequence_edit_monitoring_field_is_closed_and_legacy_omission_serializes_unchanged() {
        let mut value = json!({"action":"set_caller_access", "operation_id":"a".repeat(32), "expected_revision":2,
            "target":{"kind":"skill","id":"user.exact_graph"}, "flags":{"beichen":false,"workbench":true}});
        let legacy: SequenceMonitoringRequest = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(legacy).unwrap(), value);
        value["changed_field"] = json!("workbench");
        let single: SequenceMonitoringRequest = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(single).unwrap(), value);
        value["changed_field"] = json!("both");
        assert!(serde_json::from_value::<SequenceMonitoringRequest>(value).is_err());
    }

    #[test]
    fn sequence_skill_reveal_selection_rejects_request_paths_and_wrong_roots() {
        let good = json!({"identity":{"origin":"material","ref_id":"user.tools.skill","version":"1"},
            "content_pin":"a".repeat(64),"ordinal":0,"sha256":"b".repeat(64)});
        let request: SkillRevealRequest = serde_json::from_value(good.clone()).unwrap();
        assert!(validate_skill_reveal(&request).is_ok());
        let mut bad = good.clone();
        bad["identity"]["ref_id"] = json!("../../shared");
        assert_eq!(validate_skill_reveal(&serde_json::from_value(bad).unwrap()), Err(FILE_UNAVAILABLE));
        let mut bad = good;
        bad["path"] = json!("C:/other/secret");
        assert!(serde_json::from_value::<SkillRevealRequest>(bad).is_err());
        let mut locator = SkillRevealLocator { root_kind: SkillRoot::Candidate,
            relative_path: format!("tool_{}/materials/demo/SKILL.md", "c".repeat(64)),
            size_bytes: 1, sha256: "b".repeat(64) };
        assert!(skill_locator_components(&locator).is_ok());
        for path in ["../demo/SKILL.md", "C:/demo/SKILL.md", "demo\\SKILL.md", "data-chart-design/flow.json"] {
            locator.relative_path = path.to_owned();
            assert_eq!(skill_locator_components(&locator), Err(FILE_UNAVAILABLE));
        }
    }

    #[test]
    fn sequence_skill_reveal_admits_only_the_registered_workbench_guide_members() {
        let mut locator = SkillRevealLocator {
            root_kind: SkillRoot::Official,
            relative_path: String::new(),
            size_bytes: 1,
            sha256: "b".repeat(64),
        };
        for leaf in ["SKILL.md", "flow.json"] {
            locator.relative_path = format!("workbench-use/{leaf}");
            assert_eq!(skill_locator_components(&locator), Ok(vec!["workbench-use", leaf]));
        }
        for path in ["workbench-use/README.md", "workbench-use/sub/SKILL.md",
            "workbench-use/../arbitrary/SKILL.md", "workbench-use-extra/SKILL.md", "Workbench-use/SKILL.md"] {
            locator.relative_path = path.to_owned();
            assert_eq!(skill_locator_components(&locator), Err(FILE_UNAVAILABLE));
        }
    }

    #[cfg(windows)]
    #[test]
    fn sequence_skill_reveal_uses_verified_native_member_and_rejects_drift() {
        let root = std::env::temp_dir().join(format!("yichen-skill-reveal-{}", ipc::random_hex(8).unwrap()));
        let package = root.join("data-chart-design");
        std::fs::create_dir_all(&package).unwrap();
        let file = package.join("SKILL.md");
        std::fs::write(&file, b"body").unwrap();
        let mut locator = SkillRevealLocator { root_kind: SkillRoot::Official, relative_path: "data-chart-design/SKILL.md".to_owned(),
            size_bytes: 4, sha256: format!("{:x}", Sha256::digest(b"body")) };
        reveal_verified_skill_file(&root, &locator, |path| {
            assert_eq!(path, file);
            Err("current_scope_revoked")
        }).unwrap_err();
        reveal_verified_skill_file(&root, &locator, |path| { assert_eq!(path, file); Ok(()) }).unwrap();
        locator.sha256 = "1".repeat(64);
        assert_eq!(reveal_verified_skill_file(&root, &locator, |_| panic!("changed bytes reached opener")), Err(FILE_UNAVAILABLE));
        locator.sha256 = format!("{:x}", Sha256::digest(b"body"));
        let alias = package.join("alias.md");
        if std::fs::hard_link(&file, &alias).is_ok() {
            assert_eq!(reveal_verified_skill_file(&root, &locator, |_| panic!("hard link reached opener")), Err(FILE_UNAVAILABLE));
            std::fs::remove_file(alias).unwrap();
        } else {
            eprintln!("Hard link unavailable in this source fixture");
        }
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(package).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    fn receipt(candidate_sha256: String) -> VerifiedWorkModeSwitchReauth {
        VerifiedWorkModeSwitchReauth {
            receipt_id: "receipt-1".to_owned(),
            actor_person_id: "PID_TEST".to_owned(),
            governance_actor_person_id: "PID_TEST".to_owned(),
            proposal_id: format!("workmodeswitch:{}", &candidate_sha256[..32]),
            candidate_sha256,
            credential_revision: 1,
            issued_at_unix_ms: 100,
            expires_at_unix_ms: 200,
            authentication_source: Default::default(),
        }
    }

    #[test]
    fn candidate_binds_actor_and_target_mode() {
        let baseline = work_mode_switch_candidate_sha256("PID_TEST", 2).expect("candidate");
        assert_ne!(
            baseline,
            work_mode_switch_candidate_sha256("PID_TEST", 3).expect("target candidate")
        );
        assert_ne!(
            baseline,
            work_mode_switch_candidate_sha256("PID_OTHER", 2).expect("actor candidate")
        );
    }

    #[test]
    fn receipt_cannot_authorize_a_changed_candidate() {
        let candidate = work_mode_switch_candidate_sha256("PID_TEST", 2).expect("candidate");
        let reauth = receipt(candidate);
        let changed = work_mode_switch_candidate_sha256("PID_TEST", 3).expect("changed");
        assert_eq!(
            validate_switch_reauth(&reauth, "PID_TEST", &reauth.proposal_id, &changed, 150,),
            Err("beichen.settings.work_mode_switch_reauth_failed")
        );
    }

    #[test]
    fn projection_requires_the_active_scope_to_match() {
        let projection = json!({
            "target_work_mode_id": 2,
            "scope_key": "native:desktop-conversation",
            "persona": {"active_work_modes": {"native:desktop-conversation": 2}},
        });
        assert_eq!(validate_work_mode_projection(&projection, Some(2)), Ok(()));
        assert_eq!(
            validate_work_mode_projection(&projection, Some(3)),
            Err("beichen.settings.work_mode_switch_unconfirmed")
        );
    }

    #[test]
    fn switch_payload_requires_a_fresh_password() {
        assert_eq!(
            validate_switch_payload(&BeichenWorkModeSwitchRequest {
                target_work_mode_id: 2,
                password: String::new(),
            }),
            Err("beichen.settings.work_mode_switch_invalid")
        );
        assert_eq!(
            validate_switch_payload(&BeichenWorkModeSwitchRequest {
                target_work_mode_id: 2,
                password: "one-time-password".to_owned(),
            }),
            Ok(())
        );
    }
}
