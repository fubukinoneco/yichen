use serde::{Serialize, de::DeserializeOwned};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ConversationSessionAuthorityV1,
    ConversationSessionCloseRequestV1, ConversationSessionCreateRequestV1,
    ConversationSessionListRequestV1, ConversationSessionMutationReceiptV1,
    ConversationSessionPageV1, ConversationSessionRefV1, ConversationSessionRenameRequestV1,
    ConversationSessionStateV1, ConversationSessionSummaryV1, ConversationSessionTargetV1,
};

use crate::{
    DesktopBeichenState, DesktopIdentityState, DesktopModeState, DesktopWorkspaceState,
    ensure_personal_beichen_available, ipc,
};

const INVALID: &str = "beichen.conversation_session_invalid";
const DENIED: &str = "beichen.conversation_session_denied";
const RESPONSE_INVALID: &str = "beichen.conversation_session_response_invalid";
const SOURCE_UNAVAILABLE: &str = "beichen.conversation_session_source_unavailable";

#[tauri::command]
pub(crate) async fn beichen_conversation_session_list(
    app: AppHandle,
    request: CommandEnvelope<ConversationSessionListRequestV1>,
) -> Result<CommandResponseEnvelope<ConversationSessionPageV1>, &'static str> {
    dispatch(
        app,
        "session_list",
        request,
        |_, _| Ok(()),
        |request, result: &ConversationSessionPageV1, source| {
            if result.sessions.len() > 30 {
                return Err(RESPONSE_INVALID);
            }
            for session in &result.sessions {
                verify_summary(session, source, request.state)?;
            }
            Ok(())
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn beichen_conversation_session_create(
    app: AppHandle,
    request: CommandEnvelope<ConversationSessionCreateRequestV1>,
) -> Result<CommandResponseEnvelope<ConversationSessionMutationReceiptV1>, &'static str> {
    dispatch(
        app,
        "session_create",
        request,
        |request, _| {
            request.validate().map_err(|_| INVALID)?;
            if request.target != ConversationSessionTargetV1::Beichen {
                return Err(INVALID);
            }
            Ok(())
        },
        |request, receipt: &ConversationSessionMutationReceiptV1, source| {
            verify_summary(&receipt.session, source, ConversationSessionStateV1::Open)?;
            if receipt.mutation_id != request.mutation_id
                || receipt.session.revision != 1
                || receipt.session.title != request.title.trim()
            {
                return Err(RESPONSE_INVALID);
            }
            Ok(())
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn beichen_conversation_session_rename(
    app: AppHandle,
    request: CommandEnvelope<ConversationSessionRenameRequestV1>,
) -> Result<CommandResponseEnvelope<ConversationSessionMutationReceiptV1>, &'static str> {
    dispatch(
        app,
        "session_rename",
        request,
        |request, source| {
            request.validate().map_err(|_| INVALID)?;
            validate_source(&request.session, source)
        },
        |request, receipt: &ConversationSessionMutationReceiptV1, source| {
            verify_summary(&receipt.session, source, ConversationSessionStateV1::Open)?;
            if receipt.mutation_id != request.mutation_id
                || receipt.session.session != request.session
                || receipt.session.revision != request.expected_revision + 1
                || receipt.session.title != request.title.trim()
            {
                return Err(RESPONSE_INVALID);
            }
            Ok(())
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn beichen_conversation_session_close(
    app: AppHandle,
    request: CommandEnvelope<ConversationSessionCloseRequestV1>,
) -> Result<CommandResponseEnvelope<ConversationSessionMutationReceiptV1>, &'static str> {
    dispatch(
        app,
        "session_close",
        request,
        |request, source| {
            request.validate().map_err(|_| INVALID)?;
            validate_source(&request.session, source)
        },
        |request, receipt: &ConversationSessionMutationReceiptV1, source| {
            verify_summary(&receipt.session, source, ConversationSessionStateV1::Closed)?;
            if receipt.mutation_id != request.mutation_id
                || receipt.session.session != request.session
                || receipt.session.revision != request.expected_revision + 1
            {
                return Err(RESPONSE_INVALID);
            }
            Ok(())
        },
    )
    .await
}

async fn dispatch<Req: Serialize + Send + 'static, Res: DeserializeOwned + Send + 'static>(
    app: AppHandle,
    operation: &'static str,
    request: CommandEnvelope<Req>,
    validate: impl FnOnce(&Req, &str) -> Result<(), &'static str> + Send + 'static,
    verify: impl FnOnce(&Req, &Res, &str) -> Result<(), &'static str> + Send + 'static,
) -> Result<CommandResponseEnvelope<Res>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != format!("beichen.conversation_{operation}") {
            return Err("desktop.invalid_command_name");
        }
        let identity = app.state::<DesktopIdentityState>();
        let native = identity
            .authenticated_native_identity_context()?
            .ok_or("identity.authentication_required")?;
        let source = &native.personal_workspace_id;
        ensure_personal_beichen_available(&app.state::<DesktopModeState>())?;
        app.state::<DesktopWorkspaceState>()
            .resolve_page(source, source)?;
        validate(&request.payload, source)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let value = app
            .state::<DesktopBeichenState>()
            .native_conversation_session(
                &native.owner_person_id,
                source,
                &format!("conversation.{operation}"),
                trace.clone(),
                serde_json::to_value(&request.payload).map_err(|_| INVALID)?,
            )?;
        if !identity
            .authenticated_native_identity_context()?
            .is_some_and(|current| {
                current.native_principal_id == native.native_principal_id
                    && current.personal_workspace_id == *source
            })
        {
            return Err(DENIED);
        }
        let result = serde_json::from_value(value).map_err(|_| RESPONSE_INVALID)?;
        verify(&request.payload, &result, source)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| SOURCE_UNAVAILABLE)?
}

fn validate_source(session: &ConversationSessionRefV1, source: &str) -> Result<(), &'static str> {
    if session.authority != ConversationSessionAuthorityV1::Native
        || session.source_workspace_id != source
    {
        return Err(DENIED);
    }
    Ok(())
}

fn verify_summary(
    summary: &ConversationSessionSummaryV1,
    source: &str,
    expected_state: ConversationSessionStateV1,
) -> Result<(), &'static str> {
    let open = expected_state == ConversationSessionStateV1::Open;
    if validate_source(&summary.session, source).is_err()
        || summary.session.validate().is_err()
        || summary.target != ConversationSessionTargetV1::Beichen
        || summary.state != expected_state
        || summary.revision == 0
        || summary.updated_at_unix_ms < summary.created_at_unix_ms
        || summary.capabilities.send != open
        || summary.capabilities.rename != open
        || summary.capabilities.close != open
    {
        return Err(RESPONSE_INVALID);
    }
    Ok(())
}
