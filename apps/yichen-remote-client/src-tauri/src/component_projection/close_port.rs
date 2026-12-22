//! One native Close intent on the original captured route. Unknown delivery
//! retains that exact invocation; no renderer callback or replacement key.
use std::sync::Mutex;
use std::time::Instant;

use serde::Deserialize;
use yichen_contracts::{ComponentInstanceStatusGetRequest, WorkspaceRemoteCapabilityInvokeRequest};
use yichen_interconnect::client::ClientError;

use super::transport::Route;

#[derive(Default)]
pub(super) struct ClosePortState { original: Mutex<CloseProgress> }
#[derive(Default)]
struct CloseProgress {
    invocation: Option<WorkspaceRemoteCapabilityInvokeRequest>,
    confirmed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloseReply { instance_id: String, closed: bool }

impl ClosePortState {
    pub(super) fn close(&self, route: &Route, instance_id: &str, deadline: Option<Instant>) -> Result<(), ClientError> {
        if self.confirmed() { return Ok(()); }
        let _work = route.client.try_admit()?;
        self.with_original(|| {
            let request = ComponentInstanceStatusGetRequest { instance_id: instance_id.into() };
            route.prepare("component.instance_close", Some(serde_json::to_value(request)
                .map_err(|_| "component.port_request_invalid")?))
        }, |invocation| {
            let reply: CloseReply = route.invoke_prepared_until(invocation, deadline, || Ok(()))?;
            confirm_reply(reply, instance_id)
        })
    }

    fn with_original(&self, prepare: impl FnOnce() -> Result<WorkspaceRemoteCapabilityInvokeRequest, ClientError>,
        invoke: impl FnOnce(&WorkspaceRemoteCapabilityInvokeRequest) -> Result<(), ClientError>) -> Result<(), ClientError> {
        // Only this exact Close is locked, never the view map or route owner.
        let mut original = self.original.try_lock().map_err(|_| "remote.control_busy")?;
        if original.confirmed { return Ok(()); }
        if original.invocation.is_none() { original.invocation = Some(prepare()?); }
        invoke(original.invocation.as_ref().expect("reserved original Close"))?;
        original.confirmed = true;
        Ok(())
    }

    pub(super) fn confirmed(&self) -> bool {
        self.original.try_lock().is_ok_and(|original| original.confirmed)
    }
}

fn confirm_reply(reply: CloseReply, instance_id: &str) -> Result<(), ClientError> {
    if !reply.closed || reply.instance_id != instance_id { return Err("remote.mutation_effect_uncertain".into()); }
    // Receipt belongs only to the admitted original Close, not to any new local session.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use serde_json::json;
    use yichen_contracts::RemoteRequestEffect;

    #[test]
    fn unknown_close_reuses_original_nonce_key_sequence_and_only_one_native_intent() {
        let state = ClosePortState::default();
        let prepared = Cell::new(0); let seen = RefCell::new(Vec::new());
        let prepare = || {
            prepared.set(prepared.get() + 1);
            Ok(WorkspaceRemoteCapabilityInvokeRequest { workspace_id: "source".into(), content_id: "component".into(),
                action: "component.instance_close".into(), effect: RemoteRequestEffect::Mutation, idempotency_key: Some("original-key".into()),
                arguments: json!({"client_session_id":"original-nonce","mutation_sequence":7,"request":{"instance_id":"old-instance"}}) })
        };
        let error = state.with_original(prepare, |invocation| {
            seen.borrow_mut().push(invocation.clone()); Err("remote.mutation_effect_uncertain".into())
        }).unwrap_err();
        assert_eq!(error.code(), "remote.mutation_effect_uncertain"); assert!(!state.confirmed());
        state.with_original(prepare, |invocation| { seen.borrow_mut().push(invocation.clone()); Ok(()) }).unwrap();
        assert_eq!(prepared.get(), 1); assert_eq!(seen.borrow()[0], seen.borrow()[1]); assert!(state.confirmed());
        state.with_original(|| panic!("confirmed Close cannot prepare again"), |_| panic!("confirmed Close cannot send again")).unwrap();
    }

    #[test]
    fn exact_original_close_receipt_is_independent_of_later_local_session() {
        let state = ClosePortState::default();
        let session_live = Cell::new(true);
        let request = || Ok(WorkspaceRemoteCapabilityInvokeRequest { workspace_id: "source".into(), content_id: "component".into(),
            action: "component.instance_close".into(), effect: RemoteRequestEffect::Mutation, idempotency_key: Some("original-key".into()),
            arguments: json!({"client_session_id":"old-nonce","mutation_sequence":7,"request":{"instance_id":"old-instance"}}) });
        let first = state.with_original(request, |_| {
            confirm_reply(CloseReply { instance_id: "same-account-new-instance".into(), closed: true }, "old-instance")
        });
        assert_eq!(first.unwrap_err().code(), "remote.mutation_effect_uncertain");
        assert!(!state.confirmed());
        state.with_original(request, |original| {
            assert_eq!(original.arguments["client_session_id"], "old-nonce");
            assert!(session_live.replace(false), "the original in-flight effect completes during retirement");
            confirm_reply(CloseReply { instance_id: "old-instance".into(), closed: true }, "old-instance")
        }).unwrap();
        assert!(state.confirmed() && !session_live.get());
    }
}
