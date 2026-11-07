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
        .map_err(|_| "beichen.settings.work_mode_read_failed")?;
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
        .map_err(|_| "beichen.settings.work_mode_switch_failed")?;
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
