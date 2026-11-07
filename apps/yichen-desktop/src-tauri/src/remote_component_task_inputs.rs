//! Original component input leases for the finite member task port. A held
//! reservation is not admission or authority; frozen bytes must still verify.
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::remote_component_task_scope::{
    PreparedRemoteComponentTaskScope, REMOTE_COMPONENT_TASK_PORT_REF,
    RemoteComponentTaskOperation as Operation,
};

#[derive(Debug, PartialEq)]
pub(crate) enum RemoteComponentTaskCallOutcome {
    Completed(serde_json::Value),
    RetryableNoDispatch,
}

#[derive(Debug)]
enum InputReservationError {
    Rejected(&'static str),
    RetryableNoDispatch,
}

impl From<&'static str> for InputReservationError {
    fn from(error: &'static str) -> Self {
        Self::Rejected(error)
    }
}

#[derive(Debug)]
pub(super) struct RemoteTaskInputMetadata {
    scope: PreparedRemoteComponentTaskScope,
    submission_fingerprint: String,
    in_flight: AtomicBool,
}

impl PartialEq for RemoteTaskInputMetadata {
    fn eq(&self, other: &Self) -> bool {
        self.scope == other.scope && self.submission_fingerprint == other.submission_fingerprint
    }
}
impl Eq for RemoteTaskInputMetadata {}

struct HeldInputHandoff {
    lease: Arc<ComponentTaskAssetLease>,
    created: bool,
}

impl Drop for HeldInputHandoff {
    fn drop(&mut self) {
        if let Some(remote) = &self.lease.remote {
            remote.in_flight.store(false, Ordering::Release);
        }
    }
}

impl DesktopComponentLlmWorkbenchState {
    fn reserve_remote_inputs(
        &self,
        execution_ref: &str,
        owner: AuthorizedWorkbenchCallerScope,
        job: LlmToolboxJobRef,
        scope: PreparedRemoteComponentTaskScope,
        fingerprint: String,
    ) -> Result<HeldInputHandoff, InputReservationError> {
        if !valid_original_task_ref(execution_ref) {
            return Err(InputReservationError::Rejected(
                "llm.workbench.response_invalid",
            ));
        }
        let requested = ComponentTaskAssetLease {
            owner,
            job,
            remote: Some(Arc::new(RemoteTaskInputMetadata {
                scope,
                submission_fingerprint: fingerprint,
                in_flight: AtomicBool::new(true),
            })),
        };
        let mut leases = self
            .leases
            .lock()
            .map_err(|_| "component.llm_workbench_state_unavailable")?;
        if let Some(existing) = leases.get(execution_ref) {
            if existing.as_ref() != &requested {
                return Err(InputReservationError::Rejected(
                    "component.llm_workbench_state_conflict",
                ));
            }
            let remote = existing
                .remote
                .as_ref()
                .ok_or("component.llm_workbench_state_conflict")?;
            remote
                .in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .map_err(|_| InputReservationError::RetryableNoDispatch)?;
            return Ok(HeldInputHandoff {
                lease: Arc::clone(existing),
                created: false,
            });
        }
        let lease = Arc::new(requested);
        leases.insert(execution_ref.to_owned(), Arc::clone(&lease));
        Ok(HeldInputHandoff {
            lease,
            created: true,
        })
    }

    fn release_held_remote_inputs(
        &self,
        execution_ref: &str,
        held: &HeldInputHandoff,
        assets: &DesktopWorkbenchAssetState,
    ) -> Result<(), &'static str> {
        self.release_held_remote_inputs_with(execution_ref, held, || {
            assets.release_job_inputs(&held.lease.owner, &held.lease.job)
        })
    }

    fn release_held_remote_inputs_with(
        &self,
        execution_ref: &str,
        held: &HeldInputHandoff,
        release_pins: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        {
            let leases = self
                .leases
                .lock()
                .map_err(|_| "component.llm_workbench_state_unavailable")?;
            if !leases
                .get(execution_ref)
                .is_some_and(|current| Arc::ptr_eq(current, &held.lease))
            {
                return Err("component.llm_workbench_state_conflict");
            }
        }
        // Keep the held entry in the original map while releasing pins. A retry
        // observes pending before any byte I/O/pin, not a replaceable vacancy.
        release_pins()?;
        let mut leases = self
            .leases
            .lock()
            .map_err(|_| "component.llm_workbench_state_unavailable")?;
        if leases
            .get(execution_ref)
            .is_some_and(|current| Arc::ptr_eq(current, &held.lease))
        {
            leases.remove(execution_ref);
            Ok(())
        } else {
            Err("component.llm_workbench_state_conflict")
        }
    }

    pub(super) fn release_remote_terminal(
        &self,
        execution_ref: &str,
        lease: Arc<ComponentTaskAssetLease>,
        assets: &DesktopWorkbenchAssetState,
    ) -> Result<(), &'static str> {
        let held = {
            let leases = self
                .leases
                .lock()
                .map_err(|_| "component.llm_workbench_state_unavailable")?;
            if !leases
                .get(execution_ref)
                .is_some_and(|current| Arc::ptr_eq(current, &lease))
            {
                return Err("component.llm_workbench_state_conflict");
            }
            lease
                .remote
                .as_ref()
                .ok_or("component.llm_workbench_state_conflict")?
                .in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .map_err(|_| "remote.operation_pending")?;
            HeldInputHandoff {
                lease,
                created: false,
            }
        };
        self.release_held_remote_inputs(execution_ref, &held, assets)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn remote_component_task_call(
    identity: &DesktopIdentityState,
    workbench: &DesktopLlmWorkbenchState,
    assets: &DesktopWorkbenchAssetState,
    state: &DesktopComponentLlmWorkbenchState,
    scope: &PreparedRemoteComponentTaskScope,
    operation: Operation,
    trace: TraceContext,
    args: serde_json::Value,
) -> Result<RemoteComponentTaskCallOutcome, &'static str> {
    if operation != Operation::Submit {
        let task = remote_component_task_payload(scope, operation, args)?;
        let response =
            workbench.remote_component_task_request(identity, scope, operation, trace, task)?;
        release_terminal_assets(state, assets, &response);
        return Ok(RemoteComponentTaskCallOutcome::Completed(response));
    }
    let request: ComponentTaskSubmitRequest =
        serde_json::from_value(args.clone()).map_err(|_| "llm.workbench.request_invalid")?;
    if request.asset_bindings.is_empty() {
        let task = remote_component_task_payload(scope, operation, args)?;
        return validate_submit_result(
            workbench.remote_component_task_request(identity, scope, operation, trace, task),
            &request.caller_idempotency_key,
            None,
        )
        .map(RemoteComponentTaskCallOutcome::Completed);
    }
    if request
        .task_type_id
        .as_ref()
        .is_some_and(|type_id| type_id != &scope.producer_binding().type_id)
    {
        return Err("component.task_type_unknown");
    }
    let status_task = remote_component_task_payload(
        scope,
        Operation::AdmissionStatus,
        serde_json::json!({ "caller_idempotency_key": request.caller_idempotency_key }),
    )?;
    let preflight = workbench.remote_component_task_request(
        identity,
        scope,
        Operation::AdmissionStatus,
        trace.clone(),
        status_task.clone(),
    )?;
    let execution_ref = status_ref(&preflight, &request.caller_idempotency_key)
        .ok_or("llm.workbench.response_invalid")?
        .to_owned();
    submit_with_remote_inputs(
        assets,
        state,
        scope,
        &request,
        &execution_ref,
        |lease| {
            start_terminal_reconciler(
                state.clone(),
                workbench.runtime_bridge(),
                assets.clone(),
                lease.owner.clone(),
                lease.job.clone(),
                execution_ref.clone(),
                trace.clone(),
                Some(scope.clone()),
            )
        },
        |task| {
            workbench.remote_component_task_request(identity, scope, operation, trace.clone(), task)
        },
        || {
            workbench.remote_component_task_request(
                identity,
                scope,
                Operation::AdmissionStatus,
                trace.clone(),
                status_task,
            )
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn submit_with_remote_inputs(
    assets: &DesktopWorkbenchAssetState,
    state: &DesktopComponentLlmWorkbenchState,
    scope: &PreparedRemoteComponentTaskScope,
    request: &ComponentTaskSubmitRequest,
    execution_ref: &str,
    reconcile: impl FnOnce(&ComponentTaskAssetLease) -> Result<(), &'static str>,
    submit: impl FnOnce(serde_json::Value) -> Result<serde_json::Value, &'static str>,
    observe_status: impl FnOnce() -> Result<serde_json::Value, &'static str>,
) -> Result<RemoteComponentTaskCallOutcome, &'static str> {
    let owner = scope.asset_owner_scope()?;
    let job = component_asset_job(&request.caller_idempotency_key);
    // Compare the same typed wire sent to the original port, not renderer JSON
    // spelling. Metadata alone is not permission to read or pin an input.
    let task = remote_submit_wire(request, &component_asset_metadata(&request.asset_bindings));
    let fingerprint = crate::remote_component_instances::fingerprint(&task)?;
    let held =
        match state.reserve_remote_inputs(execution_ref, owner, job, scope.clone(), fingerprint) {
            Ok(held) => held,
            Err(InputReservationError::RetryableNoDispatch) => {
                return Ok(RemoteComponentTaskCallOutcome::RetryableNoDispatch);
            }
            Err(InputReservationError::Rejected(error)) => return Err(error),
        };
    if let Err(error) = resolve_component_assets(
        assets,
        &held.lease.owner,
        &held.lease.job,
        &request.asset_bindings,
    ) {
        if held.created {
            state.release_held_remote_inputs(execution_ref, &held, assets)?;
        }
        return Err(error);
    }
    if let Err(error) = reconcile(&held.lease) {
        if held.created {
            state.release_held_remote_inputs(execution_ref, &held, assets)?;
        }
        return Err(error);
    }
    let result = validate_submit_result(
        submit(task),
        &request.caller_idempotency_key,
        Some(execution_ref),
    );
    let no_effect = result.as_ref().is_ok_and(|response| {
        submit_proves_known_rejection_for_port(
            response,
            &request.caller_idempotency_key,
            REMOTE_COMPONENT_TASK_PORT_REF,
        )
    }) || result.as_ref().is_err_and(|error| {
        matches!(
            *error,
            "llm.workbench.identity_changed"
                | "llm.workbench.state_unavailable"
                | "llm.workbench.runtime_unavailable"
                | "llm.workbench.request_invalid"
        )
    });
    if held.created && no_effect {
        state.release_held_remote_inputs(execution_ref, &held, assets)?;
    } else if held.created && result.is_err() {
        let observed = observe_status();
        if observed.as_ref().is_ok_and(|status| {
            status_ref(status, &request.caller_idempotency_key) == Some(execution_ref)
                && admission_proves_no_worker_for_port(
                    status,
                    &request.caller_idempotency_key,
                    REMOTE_COMPONENT_TASK_PORT_REF,
                )
        }) {
            state.release_held_remote_inputs(execution_ref, &held, assets)?;
        }
    }
    result.map(RemoteComponentTaskCallOutcome::Completed)
}

fn remote_submit_wire(
    request: &ComponentTaskSubmitRequest,
    standard_assets: &[StandardAssetBinding],
) -> serde_json::Value {
    serde_json::json!({ "schema_version": "2.0", "operation": Operation::Submit.standard_operation(),
        "caller_idempotency_key": request.caller_idempotency_key, "external_task_ref": request.external_task_ref,
        "task_port_ref": REMOTE_COMPONENT_TASK_PORT_REF, "goal": request.goal,
        "acceptance_contract": request.acceptance_contract, "context": request.context,
        "asset_bindings": standard_assets, "business_input": request.business_input })
}

fn validate_submit_result(
    result: Result<serde_json::Value, &'static str>,
    key: &str,
    expected_ref: Option<&str>,
) -> Result<serde_json::Value, &'static str> {
    let response = result?;
    if submit_proves_known_rejection_for_port(&response, key, REMOTE_COMPONENT_TASK_PORT_REF) {
        return Ok(response);
    }
    let display_valid = response.get("display").is_some_and(|display| {
        matches!(
            display
                .get("display_locale")
                .and_then(serde_json::Value::as_str),
            Some("zh-CN" | "en")
        ) && [("display_name", 160), ("display_title", 768)]
            .iter()
            .all(|(field, limit)| {
                display
                    .get(*field)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|value| {
                        !value.is_empty()
                            && value.chars().count() <= *limit
                            && !value.chars().any(char::is_control)
                    })
            })
    });
    let accepted = response
        .get("schema_version")
        .and_then(serde_json::Value::as_str)
        == Some("2.0")
        && response
            .get("operation")
            .and_then(serde_json::Value::as_str)
            == Some("llm.task.submit.result")
        && response
            .get("caller_idempotency_key")
            .and_then(serde_json::Value::as_str)
            == Some(key)
        && response
            .get("task_port_ref")
            .and_then(serde_json::Value::as_str)
            == Some(REMOTE_COMPONENT_TASK_PORT_REF)
        && response
            .get("disposition")
            .and_then(serde_json::Value::as_str)
            == Some("admitted")
        && response
            .get("admitted")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        && response
            .get("retryable")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
        && response.get("retry_after_unix_ms") == Some(&serde_json::Value::Null)
        && response
            .get("lifecycle_state")
            .and_then(serde_json::Value::as_str)
            == Some("queued")
        && response.get("error") == Some(&serde_json::Value::Null)
        && response
            .get("execution_ref")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| {
                valid_original_task_ref(value)
                    && expected_ref.is_none_or(|expected| value == expected)
            })
        && display_valid;
    if accepted {
        Ok(response)
    } else {
        Err("remote.mutation_effect_uncertain")
    }
}

fn status_ref<'a>(status: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    if status
        .get("schema_version")
        .and_then(serde_json::Value::as_str)
        != Some("2.0")
        || status.get("operation").and_then(serde_json::Value::as_str)
            != Some("llm.task.admission-status.result")
        || status
            .get("caller_idempotency_key")
            .and_then(serde_json::Value::as_str)
            != Some(key)
        || status
            .get("task_port_ref")
            .and_then(serde_json::Value::as_str)
            != Some(REMOTE_COMPONENT_TASK_PORT_REF)
        || !matches!(
            status.get("state").and_then(serde_json::Value::as_str),
            Some("not_found" | "current" | "historical" | "unavailable" | "unknown")
        )
        || !matches!(
            status
                .get("dispatch_phase")
                .and_then(serde_json::Value::as_str),
            Some("not_attempted" | "attempted" | "submitted" | "unknown")
        )
        || !status
            .get("worker_submitted")
            .is_some_and(|value| value.is_null() || value.is_boolean())
    {
        return None;
    }
    status
        .get("execution_ref")
        .and_then(serde_json::Value::as_str)
        .filter(|value| valid_original_task_ref(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;
    use std::path::{Path, PathBuf};
    use yichen_contracts::{
        TransferActor, TransferCommitReceipt, TransferCommitStatus, TransferObjectRef,
        UnifiedTransferIdentity,
    };
    use yichen_files::ControlledFileRegistry;
    use yichen_runtime::DataRootLayout;
    use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};

    struct CanonicalBytes {
        snapshot: SourceSnapshot,
        bytes: Vec<u8>,
    }

    impl TransferSource for CanonicalBytes {
        fn describe(&self) -> Result<SourceSnapshot, CoreError> {
            Ok(self.snapshot.clone())
        }

        fn read_chunk(
            &mut self,
            object: &TransferObjectRef,
            offset: u64,
            length: u32,
        ) -> Result<Vec<u8>, CoreError> {
            if object != &self.snapshot.object || length == 0 || length > 65_536 {
                return Err(CoreError::Integrity);
            }
            let start =
                usize::try_from(offset).map_err(|_| CoreError::Integrity)?;
            let end = start
                .checked_add(length as usize)
                .ok_or(CoreError::Integrity)?;
            self.bytes
                .get(start..end)
                .map(<[u8]>::to_vec)
                .ok_or(CoreError::Integrity)
        }
    }

    struct Fixture {
        validation_root: PathBuf,
        root: PathBuf,
        assets: DesktopWorkbenchAssetState,
        state: DesktopComponentLlmWorkbenchState,
        scope: PreparedRemoteComponentTaskScope,
        binding: LlmToolboxAssetBinding,
    }

    impl Fixture {
        fn new() -> Self {
            let validation_root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../..")
                .join(".validation")
                .canonicalize()
                .unwrap();
            let root = validation_root.join(format!(
                "j2-remote-task-inputs-{}",
                ipc::random_hex(12).unwrap()
            ));
            fs::create_dir_all(&root).unwrap();
            let executable = root.join("yichen.exe");
            fs::write(&executable, b"owned-test").unwrap();
            let layout = DataRootLayout::initialize(&executable, Some(&root.join("data"))).unwrap();
            let assets = DesktopWorkbenchAssetState::new(
                layout,
                Arc::new(ControlledFileRegistry::default()),
            )
            .unwrap();
            let (native, owner, producer) = crate::remote_component_task_scope::tests::fixture();
            let scope = PreparedRemoteComponentTaskScope::prepare(
                &native,
                &owner,
                "current-instance",
                producer,
            )
            .unwrap();
            let bytes = b"Member component canonical input".to_vec();
            let object = TransferObjectRef {
                domain: "component.file_asset".into(),
                object_id: "member-input".into(),
                version: "held-input-v1".into(),
                binding_generation: 1,
            };
            let receipt = TransferCommitReceipt {
                identity: UnifiedTransferIdentity {
                    protocol_version: 1,
                    source_id: "host-workspace".into(),
                    transfer_id: "member-transfer".into(),
                    idempotency_key: "member-transfer-key".into(),
                },
                status: TransferCommitStatus::Committed,
                object: object.clone(),
                storage_owner: "host-person".into(),
                actor: TransferActor::ServerMember {
                    member_id: "a".repeat(32),
                    device_id: "member-device".into(),
                },
                size_bytes: bytes.len() as u64,
                sha256: hex::encode(Sha256::digest(&bytes)),
                receipt_id: "member-receipt".into(),
            };
            let mut source = CanonicalBytes {
                snapshot: SourceSnapshot {
                    object,
                    total_bytes: receipt.size_bytes,
                },
                bytes,
            };
            let binding = assets
                .prepare_canonical_component_input(
                    &scope.asset_owner_scope().unwrap(),
                    "member-input",
                    "member-input.txt",
                    &receipt,
                    &mut source,
                )
                .unwrap();
            Self {
                validation_root,
                root,
                assets,
                state: DesktopComponentLlmWorkbenchState::default(),
                scope,
                binding,
            }
        }

        fn request_value(&self, key: &str) -> serde_json::Value {
            serde_json::json!({ "caller_idempotency_key": key, "goal": "Answer the question",
                "acceptance_contract": { "summary": "Answer", "criteria": ["Respond"], "forbidden_outcomes": [] },
                "asset_bindings": [self.binding] })
        }

        fn request(&self, key: &str) -> ComponentTaskSubmitRequest {
            serde_json::from_value(self.request_value(key)).unwrap()
        }

        fn input(&self, key: &str) -> Result<serde_json::Value, &'static str> {
            self.assets.resolve_component_task_input(
                &self.scope.asset_owner_scope().unwrap(),
                &component_asset_job(key),
                &format!("asset:{}", self.binding.handle.handle_id),
                ExpectedAssetMetadata {
                    kind: "file",
                    media_type: &self.binding.handle.mime_type,
                    size_bytes: self.binding.handle.size_bytes,
                    sha256: &self.binding.handle.sha256,
                    display_name: Some(&self.binding.handle.display_name),
                },
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            assert!(self.root.starts_with(&self.validation_root));
            assert!(
                self.root
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("j2-remote-task-inputs-")
            );
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    fn task_ref(character: char) -> String {
        format!("task:{}", character.to_string().repeat(64))
    }

    fn accepted(key: &str, execution_ref: &str) -> serde_json::Value {
        serde_json::json!({ "schema_version": "2.0", "operation": "llm.task.submit.result",
            "caller_idempotency_key": key, "task_port_ref": REMOTE_COMPONENT_TASK_PORT_REF,
            "disposition": "admitted", "admitted": true, "retryable": false, "retry_after_unix_ms": null,
            "execution_ref": execution_ref, "lifecycle_state": "queued",
            "display": { "display_locale": "en", "display_name": "Member task", "display_title": "Answer" }, "error": null })
    }

    fn rejection(key: &str) -> serde_json::Value {
        serde_json::json!({ "schema_version": "2.0", "operation": "llm.task.submit.result",
            "caller_idempotency_key": key, "task_port_ref": REMOTE_COMPONENT_TASK_PORT_REF,
            "disposition": "agent_name_pool_exhausted", "admitted": false, "retryable": true,
            "retry_after_unix_ms": 1, "execution_ref": null, "lifecycle_state": null, "display": null,
            "error": { "code": "agent_name_pool_exhausted", "message": "Unavailable", "retryable": true } })
    }

    fn status(key: &str, execution_ref: &str, state: &str, phase: &str) -> serde_json::Value {
        serde_json::json!({ "schema_version": "2.0", "operation": "llm.task.admission-status.result",
            "caller_idempotency_key": key, "task_port_ref": REMOTE_COMPONENT_TASK_PORT_REF, "execution_ref": execution_ref,
            "state": state, "dispatch_phase": phase, "worker_submitted": false, "error": null })
    }

    #[test]
    fn remote_inputs_verify_real_pin_before_submit_and_compare_original_typed_wire() {
        let fixture = Fixture::new();
        let key = "original-key";
        let execution_ref = task_ref('c');
        let calls = Cell::new(0);
        let request = fixture.request(key);
        let run = |request: &ComponentTaskSubmitRequest| {
            submit_with_remote_inputs(
                &fixture.assets,
                &fixture.state,
                &fixture.scope,
                request,
                &execution_ref,
                |_| {
                    assert!(fixture.state.leases.try_lock().is_ok());
                    assert!(fixture.input(key).is_ok());
                    Ok(())
                },
                |wire| {
                    assert!(fixture.input(key).is_ok());
                    assert_eq!(
                        wire["asset_bindings"][0]["asset_ref"],
                        format!("asset:{}", fixture.binding.handle.handle_id)
                    );
                    assert!(wire.get("caller_scope").is_none());
                    assert!(wire.to_string().find("source_path").is_none());
                    calls.set(calls.get() + 1);
                    Ok(accepted(key, &execution_ref))
                },
                || panic!("accepted response does not poll admission"),
            )
        };
        assert!(run(&request).is_ok());
        let mut explicit = fixture.request_value(key);
        explicit["task_type_id"] = serde_json::json!(fixture.scope.producer_binding().type_id);
        explicit["external_task_ref"] = serde_json::Value::Null;
        explicit["context"] = serde_json::json!({});
        explicit["business_input"] = serde_json::json!({});
        assert!(run(&serde_json::from_value(explicit).unwrap()).is_ok());
        assert_eq!(
            calls.get(),
            2,
            "retries use the original port; worker dedup belongs to that owner"
        );
        let mut different = request.clone();
        different.goal.push_str(" differently");
        assert_eq!(
            run(&different),
            Err("component.llm_workbench_state_conflict")
        );
        assert_eq!(calls.get(), 2);
        let mut invalid = fixture.request_value(key);
        invalid["caller_scope"] = serde_json::json!({ "person_id": "owner" });
        assert!(serde_json::from_value::<ComponentTaskSubmitRequest>(invalid).is_err());
        assert!(fixture.input(key).is_ok());
        fixture
            .state
            .release(&execution_ref, &fixture.assets)
            .unwrap();
        assert_eq!(
            fixture.input(key),
            Err("llm.workbench.component_input_not_bound")
        );
    }

    #[test]
    fn remote_input_handoff_is_try_only_other_keys_continue_and_panic_releases_the_guard() {
        let fixture = Fixture::new();
        let key = "held-key";
        let execution_ref = task_ref('c');
        let request = fixture.request(key);
        let wire = remote_submit_wire(&request, &component_asset_metadata(&request.asset_bindings));
        let fingerprint = crate::remote_component_instances::fingerprint(&wire).unwrap();
        let held = fixture
            .state
            .reserve_remote_inputs(
                &execution_ref,
                fixture.scope.asset_owner_scope().unwrap(),
                component_asset_job(key),
                fixture.scope.clone(),
                fingerprint.clone(),
            )
            .unwrap();
        resolve_component_assets(
            &fixture.assets,
            &held.lease.owner,
            &held.lease.job,
            &request.asset_bindings,
        )
        .unwrap();
        std::thread::scope(|threads| {
            assert_eq!(
                threads
                    .spawn(|| submit_with_remote_inputs(
                        &fixture.assets,
                        &fixture.state,
                        &fixture.scope,
                        &request,
                        &execution_ref,
                        |_| panic!("pending cannot touch pins"),
                        |_| panic!("pending cannot dispatch"),
                        || panic!("pending cannot poll")
                    ))
                    .join()
                    .unwrap(),
                Ok(RemoteComponentTaskCallOutcome::RetryableNoDispatch)
            );
        });
        let other_ref = task_ref('d');
        let other = fixture.request("other-key");
        assert!(
            submit_with_remote_inputs(
                &fixture.assets,
                &fixture.state,
                &fixture.scope,
                &other,
                &other_ref,
                |_| Ok(()),
                |_| Ok(accepted("other-key", &other_ref)),
                || panic!("no poll")
            )
            .is_ok()
        );
        fixture.state.release(&other_ref, &fixture.assets).unwrap();
        assert!(fixture.input(key).is_ok());
        drop(held);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let retry = fixture
                .state
                .reserve_remote_inputs(
                    &execution_ref,
                    fixture.scope.asset_owner_scope().unwrap(),
                    component_asset_job(key),
                    fixture.scope.clone(),
                    fingerprint.clone(),
                )
                .unwrap();
            assert!(!retry.created);
            panic!("simulated consumer unwind after the held reservation");
        }));
        assert!(panic.is_err());
        let retry = fixture
            .state
            .reserve_remote_inputs(
                &execution_ref,
                fixture.scope.asset_owner_scope().unwrap(),
                component_asset_job(key),
                fixture.scope.clone(),
                fingerprint,
            )
            .unwrap();
        assert!(!retry.created);
        assert!(fixture.input(key).is_ok());
        drop(retry);
        fixture
            .state
            .release(&execution_ref, &fixture.assets)
            .unwrap();
    }

    #[test]
    fn remote_input_release_needs_original_no_effect_proof_and_never_releases_a_reused_lease() {
        let fixture = Fixture::new();
        let execution_ref = task_ref('c');
        let key = "rejected-key";
        assert!(
            submit_with_remote_inputs(
                &fixture.assets,
                &fixture.state,
                &fixture.scope,
                &fixture.request(key),
                &execution_ref,
                |_| Ok(()),
                |_| Ok(rejection(key)),
                || panic!("known reject needs no status")
            )
            .is_ok()
        );
        assert!(fixture.state.leases.lock().unwrap().is_empty());
        assert_eq!(
            fixture.input(key),
            Err("llm.workbench.component_input_not_bound")
        );
        let key = "accepted-key";
        assert!(
            submit_with_remote_inputs(
                &fixture.assets,
                &fixture.state,
                &fixture.scope,
                &fixture.request(key),
                &execution_ref,
                |_| Ok(()),
                |_| Ok(accepted(key, &execution_ref)),
                || panic!("no status")
            )
            .is_ok()
        );
        assert!(
            submit_with_remote_inputs(
                &fixture.assets,
                &fixture.state,
                &fixture.scope,
                &fixture.request(key),
                &execution_ref,
                |_| Ok(()),
                |_| Ok(rejection(key)),
                || panic!("no status")
            )
            .is_ok()
        );
        assert!(
            fixture.input(key).is_ok(),
            "a later reject does not release the original accepted input"
        );
        fixture
            .state
            .release(&execution_ref, &fixture.assets)
            .unwrap();
        for (index, response) in [
            serde_json::json!({ "admitted": false }),
            accepted("uncertain-key", &task_ref('d')),
            rejection("wrong-key"),
            serde_json::json!({ "RetryableNoDispatch": true, "error": { "code": "remote.operation_pending" } }),
        ]
        .into_iter()
        .enumerate()
        {
            let key = "uncertain-key";
            let result = submit_with_remote_inputs(
                &fixture.assets,
                &fixture.state,
                &fixture.scope,
                &fixture.request(key),
                &execution_ref,
                |_| Ok(()),
                |_| Ok(response),
                || Ok(status(key, &execution_ref, "unknown", "attempted")),
            );
            assert_eq!(
                result,
                Err("remote.mutation_effect_uncertain"),
                "case {index}"
            );
            assert!(fixture.input(key).is_ok());
            fixture
                .state
                .release(&execution_ref, &fixture.assets)
                .unwrap();
        }
        let key = "confirmed-no-worker";
        assert_eq!(
            submit_with_remote_inputs(
                &fixture.assets,
                &fixture.state,
                &fixture.scope,
                &fixture.request(key),
                &execution_ref,
                |_| Ok(()),
                |_| Err("remote.mutation_effect_uncertain"),
                || Ok(status(key, &execution_ref, "unavailable", "not_attempted"))
            ),
            Err("remote.mutation_effect_uncertain")
        );
        assert!(fixture.state.leases.lock().unwrap().is_empty());
        assert_eq!(
            fixture.input(key),
            Err("llm.workbench.component_input_not_bound")
        );
        let key = "changed-before-rpc";
        assert_eq!(
            submit_with_remote_inputs(
                &fixture.assets,
                &fixture.state,
                &fixture.scope,
                &fixture.request(key),
                &execution_ref,
                |_| Ok(()),
                |_| Err("llm.workbench.identity_changed"),
                || panic!("zero RPC needs no query")
            ),
            Err("llm.workbench.identity_changed")
        );
        assert!(fixture.state.leases.lock().unwrap().is_empty());
    }

    #[test]
    fn remote_input_pin_release_keeps_same_ref_pending_and_cannot_remove_a_replacement() {
        let fixture = Fixture::new();
        let key = "release-race";
        let execution_ref = task_ref('c');
        let request = fixture.request(key);
        let fingerprint = crate::remote_component_instances::fingerprint(&remote_submit_wire(
            &request,
            &component_asset_metadata(&request.asset_bindings),
        ))
        .unwrap();
        let reserve = || {
            fixture.state.reserve_remote_inputs(
                &execution_ref,
                fixture.scope.asset_owner_scope().unwrap(),
                component_asset_job(key),
                fixture.scope.clone(),
                fingerprint.clone(),
            )
        };
        let held = reserve().unwrap();
        resolve_component_assets(
            &fixture.assets,
            &held.lease.owner,
            &held.lease.job,
            &request.asset_bindings,
        )
        .unwrap();
        fixture
            .state
            .release_held_remote_inputs_with(&execution_ref, &held, || {
                assert!(
                    fixture.state.leases.try_lock().is_ok(),
                    "map lock cannot span pin release"
                );
                fixture
                    .assets
                    .release_job_inputs(&held.lease.owner, &held.lease.job)?;
                std::thread::scope(|threads| {
                    let retry = threads.spawn(reserve).join().unwrap();
                    assert!(
                        matches!(retry, Err(InputReservationError::RetryableNoDispatch)),
                        "released pins are not a replaceable vacancy"
                    );
                });
                Ok(())
            })
            .unwrap();
        let replacement = reserve().unwrap();
        assert!(replacement.created);
        resolve_component_assets(
            &fixture.assets,
            &replacement.lease.owner,
            &replacement.lease.job,
            &request.asset_bindings,
        )
        .unwrap();
        assert_eq!(
            fixture
                .state
                .release_held_remote_inputs_with(&execution_ref, &held, || panic!(
                    "old lease cannot release the replacement's pins"
                )),
            Err("component.llm_workbench_state_conflict")
        );
        drop(held);
        assert!(
            replacement
                .lease
                .remote
                .as_ref()
                .unwrap()
                .in_flight
                .load(Ordering::Acquire)
        );
        assert!(fixture.input(key).is_ok());
        drop(replacement);
        fixture
            .state
            .release(&execution_ref, &fixture.assets)
            .unwrap();
    }

    #[test]
    fn remote_inputs_require_actual_frozen_bytes_and_valid_original_status_before_dispatch() {
        let fixture = Fixture::new();
        let key = "changed-input";
        let request = fixture.request(key);
        let owner = fixture.scope.asset_owner_scope().unwrap();
        let job = component_asset_job(key);
        resolve_component_assets(&fixture.assets, &owner, &job, &request.asset_bindings).unwrap();
        let private = fixture.input(key).unwrap();
        let path = Path::new(private["source_path"].as_str().unwrap());
        assert!(path.starts_with(&fixture.root));
        fixture.assets.release_job_inputs(&owner, &job).unwrap();
        fs::write(path, b"changed bytes").unwrap();
        let result = submit_with_remote_inputs(
            &fixture.assets,
            &fixture.state,
            &fixture.scope,
            &request,
            &task_ref('c'),
            |_| panic!("invalid bytes cannot reconcile"),
            |_| panic!("invalid bytes cannot submit"),
            || panic!("no status"),
        );
        assert!(result.is_err());
        assert!(fixture.state.leases.lock().unwrap().is_empty());
        assert_eq!(
            fixture.input(key),
            Err("llm.workbench.component_input_not_bound")
        );
        let valid = status(key, &task_ref('c'), "not_found", "not_attempted");
        assert_eq!(status_ref(&valid, key), Some(task_ref('c').as_str()));
        for field in [
            "schema_version",
            "operation",
            "caller_idempotency_key",
            "task_port_ref",
            "state",
            "dispatch_phase",
            "worker_submitted",
        ] {
            let mut malformed = valid.clone();
            malformed.as_object_mut().unwrap().remove(field);
            assert!(status_ref(&malformed, key).is_none(), "{field}");
        }
    }
}
