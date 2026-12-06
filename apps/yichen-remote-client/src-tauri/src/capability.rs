use serde_json::Value;
use yichen_contracts::{RemoteAuthenticatedSession, RemoteRequestEffect, RemoteWireRequest, Retryability,
    WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult};
use yichen_interconnect::client::*;

use crate::{FeedbackStage, state::{ConnectionStatus, RemoteClient, Scope}};

pub(crate) enum Module { Conversation, Forum, PixelRoom }

impl Module {
    fn capability(&self, request: &WorkspaceRemoteCapabilityInvokeRequest) -> &'static str {
        match (self, request.effect) {
            (Self::Conversation, RemoteRequestEffect::ReadOnly) => "conversation.read",
            (Self::Conversation, RemoteRequestEffect::Mutation) => "conversation.write",
            (Self::Forum, RemoteRequestEffect::ReadOnly) => "forum.read",
            (Self::Forum, RemoteRequestEffect::Mutation) => "forum.write",
            (Self::PixelRoom, _) if request.action == "pixel_room.world_presence_update" => "pixel_room.presence",
            (Self::PixelRoom, _) => "pixel_room.read",
        }
    }

    fn stage(&self) -> FeedbackStage {
        match self { Self::Conversation => FeedbackStage::Conversation, Self::Forum => FeedbackStage::Forum,
            Self::PixelRoom => FeedbackStage::PixelRoom }
    }

    fn allows(&self, request: &WorkspaceRemoteCapabilityInvokeRequest) -> bool {
        match (self, request.content_id.as_str(), request.action.as_str(), request.effect) {
            (Self::Conversation, "server.conversation", "conversation.directory" | "conversation.threads_list"
                | "conversation.messages_list", RemoteRequestEffect::ReadOnly)
            | (Self::Conversation, "server.conversation", "conversation.message_send" | "conversation.read_update", RemoteRequestEffect::Mutation)
            | (Self::Forum, "server.forum", "forum.thread_create" | "forum.reply_create", RemoteRequestEffect::Mutation)
            | (Self::PixelRoom, "server.pixel_room", "pixel_room.world_read" | "pixel_room.world_presence_list", RemoteRequestEffect::ReadOnly)
            | (Self::PixelRoom, "server.pixel_room", "pixel_room.map_write_part" | "pixel_room.map_upload_abort"
                | "pixel_room.world_presence_update", RemoteRequestEffect::Mutation) => true,
            _ => false,
        }
    }
}

impl RemoteClient {
    fn check_module(&self, scope: &Scope, module: &Module) -> Result<(), &'static str> {
        let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Self::check_locked(&inner, scope)?;
        let source = inner.sources.get(&scope.workspace_id).ok_or("remote.request_context_changed")?;
        let available = match module {
            Module::Conversation => source.record.conversation_available(),
            Module::Forum => source.record.forum_available(),
            Module::PixelRoom => source.record.pixel_room_available(),
        };
        if !available { return Err("remote.content_unavailable"); }
        Ok(())
    }

    fn record_capability<T>(&self, scope: &Scope, module: &Module, started: std::time::Instant,
        result: &Result<T, ClientError>) {
        if let Err(error) = result && !is_verified_mutation_conflict(error) { self.record_failure(scope, error.code()); }
        self.core.diagnostics.record(module.stage(), result.as_ref().map(|_| ()).map_err(|error| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
    }

    pub(crate) fn fixed_read(&self, scope: &Scope, module: Module,
        build: impl Fn(&RemoteAuthenticatedSession, u64) -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str>,
        validate: impl Fn(&Value, &RemoteAuthenticatedSession) -> Result<Value, &'static str>,
    ) -> Result<WorkspaceRemoteCapabilityInvokeResult, ClientError> {
        let started = std::time::Instant::now();
        let result = read_with_reauthentication(
            || self.authenticated_session(scope, None),
            |session| {
                self.check_module(scope, &module)?;
                let invocation = build(session, unix_time_ms()?)?;
                if invocation.workspace_id != scope.workspace_id || !module.allows(&invocation) { return Err("remote.capability_forbidden".into()); }
                let request = capability_request(&invocation, session, module.capability(&invocation), unix_time_ms()?)?;
                let mut connection = self.checkout(scope, session)?;
                self.check(scope)?;
                let response = exchange(&mut connection, RemoteWireRequest::Session { request: Box::new(request.clone()) })?;
                let mut result = capability_result(&request, &invocation, response)?;
                result.data = validate(&result.data, session)?;
                self.publish_capability_success(scope, session)?;
                connection.finish_success();
                Ok(result)
            },
            |session| { self.check(scope)?; if self.core.sessions.invalidate_if_current(session)? {
                self.core.pool.invalidate_source(&scope.workspace_id);
            } Ok(()) },
        );
        self.record_capability(scope, &module, started, &result);
        result
    }

    pub(crate) fn fixed_mutation(&self, scope: &Scope, module: Module,
        build: impl FnOnce(&RemoteAuthenticatedSession, u64) -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str>,
        validate: impl FnOnce(&Value, &RemoteAuthenticatedSession) -> Result<(), &'static str>,
    ) -> Result<WorkspaceRemoteCapabilityInvokeResult, ClientError> {
        let started = std::time::Instant::now();
        let result: Result<WorkspaceRemoteCapabilityInvokeResult, ClientError> = (|| {
            let session = self.authenticated_session(scope, None)?;
            self.check_module(scope, &module)?;
            let invocation = build(&session, unix_time_ms()?)?;
            if invocation.workspace_id != scope.workspace_id || !module.allows(&invocation) { return Err("remote.capability_forbidden".into()); }
            let request = capability_request(&invocation, &session, module.capability(&invocation), unix_time_ms()?)?;
            let mut connection = self.checkout(scope, &session)?;
            self.check(scope)?;
            // There is one physical send. No read-only reauthentication/retry wrapper is used here.
            let response = exchange(&mut connection, RemoteWireRequest::Session { request: Box::new(request.clone()) });
            let verified = response.and_then(|response| {
                let result = capability_result(&request, &invocation, response)?;
                validate(&result.data, &session)?;
                Ok(result)
            });
            if let Err(error) = &verified {
                self.core.diagnostics.record(module.stage(), Err(error.code()),
                    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
                if session_requires_authentication(error.code()) && self.check(scope).is_ok() {
                    if self.core.sessions.invalidate_if_current(&session).unwrap_or(false) {
                        self.core.pool.invalidate_source(&scope.workspace_id);
                    }
                }
            }
            let result = mutation_result(verified)?;
            // A local race/cache failure after send is not a pre-send rejection.
            mutation_result(self.publish_capability_success(scope, &session).map_err(ClientError::from))?;
            connection.finish_success();
            Ok(result)
        })();
        // An uncertain item is not a logout, and does not retire the connection or block other sends.
        if !result.as_ref().is_err_and(|error| error.code() == "remote.mutation_outcome_unknown") {
            self.record_capability(scope, &module, started, &result);
        } else {
            self.core.diagnostics.record(module.stage(), Err("remote.mutation_outcome_unknown"),
                started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        }
        result
    }

    pub(crate) fn publish_capability_success(&self, scope: &Scope, session: &RemoteAuthenticatedSession) -> Result<(), &'static str> {
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Self::check_locked(&inner, scope)?;
        let at = unix_time_ms()?;
        self.core.sessions.mark_success(session, at)?;
        if let Some(source) = inner.sources.get_mut(&scope.workspace_id) { source.status = ConnectionStatus::Connected; }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if let Some(fact) = Self::receiver_reconnect_success_locked(&inner, scope, session, at) {
            self.core.native_file_owner.receiver_reconnects().note(fact);
        }
        Ok(())
    }
}

// Only this verified server rejection is terminal for the new attempt, not for the key's earlier effect.
pub(crate) fn mutation_result<T>(verified: Result<T, ClientError>) -> Result<T, ClientError> {
    verified.map_err(|error| if is_verified_mutation_conflict(&error) { error }
        else { "remote.mutation_outcome_unknown".into() })
}

fn is_verified_mutation_conflict(error: &ClientError) -> bool {
    matches!(error, ClientError::Remote(failure) if failure.code == "remote.idempotency_conflict"
        && failure.retryability == Retryability::Never)
}

#[cfg(test)]
mod pixel_tests {
    use super::*;

    #[test]
    fn pixel_qualification_is_not_readonly_effect_or_delegated_write_permission() {
        let mut request = WorkspaceRemoteCapabilityInvokeRequest { workspace_id:"1".repeat(32), content_id:"server.pixel_room".into(),
            action:"pixel_room.map_write_part".into(), effect:RemoteRequestEffect::Mutation,
            idempotency_key:Some("2".repeat(32)), arguments:serde_json::json!({}) };
        assert!(Module::PixelRoom.allows(&request));
        assert_eq!(Module::PixelRoom.capability(&request), "pixel_room.read");
        request.effect = RemoteRequestEffect::ReadOnly;
        assert!(!Module::PixelRoom.allows(&request));
        request.effect = RemoteRequestEffect::Mutation;
        for action in ["pixel_room.world_write_part", "pixel_room.world_upload_abort", "pixel_room.document_update",
            "pixel_room.asset_upload_begin", "pixel_room.content_upsert", "pixel_room.structure.write"] {
            request.action = action.into();
            assert!(!Module::PixelRoom.allows(&request));
        }
        request.action = "pixel_room.world_presence_update".into();
        assert!(Module::PixelRoom.allows(&request));
        assert_eq!(Module::PixelRoom.capability(&request), "pixel_room.presence");
        request.content_id = "system.pixel_room".into();
        assert!(!Module::PixelRoom.allows(&request));
    }
}
