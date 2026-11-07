// Small native consumer composition. No production UI, provider or bulk claim.
use super::remote_client_fixture::client::OwnedClient;
use super::*;
use std::collections::BTreeSet;
use std::sync::mpsc;
use yichen_contracts::{
    CommandResponseEnvelope, ComponentInstanceCreateRequest, ComponentInstanceRecord,
    LlmToolboxAssetBinding, NativeMemberComponentProjectionSelector, ServerAuthorizationMutation,
    ServerAuthorizationWriteRequest, ServerPermissionGrant, WorkspaceTransferTaskRequest,
};
use yichen_remote_client::owned_component_consumer::{ComponentFacts, OwnedComponentConsumer};

mod scenario;
mod setup;

const COMPONENT: &str = "yichen.entry_wordbook";
const USERDATA_PATH: &str = "small-owned-consumer.json";
const USERDATA_BYTES: &[u8] =
    b"{\"source\":\"owned-component-consumer\",\"ordinary_member_result\":true}";
const UPLOAD_BYTES: usize = 4_097;
const REVOKED_UPLOAD_BYTES: usize = 2_049;

fn succeeded<T>(response: CommandResponseEnvelope<T>, step: &str) -> T {
    match response.outcome {
        CommandOutcome::Succeeded { data } => data,
        CommandOutcome::Failed { error } => panic!("{step}: {}", error.code),
    }
}

fn synthetic_bytes(size: usize) -> Vec<u8> {
    (0..size)
        .map(|index| (index.wrapping_mul(17) % 251) as u8)
        .collect()
}

#[test]
fn small_component_consumer_inputs_use_original_declared_contracts() {
    RegistrationInputs::new();
    let author = yichen_components::embedded_author_manifests()
        .unwrap()
        .into_iter()
        .find(|author| author.component_id == COMPONENT)
        .unwrap();
    let task = author
        .task_types
        .iter()
        .find(|task| task.type_id == "yichen.entry_wordbook.answer")
        .expect("the original live answer task must be declared, not synthesized by this fixture");
    assert_eq!(
        task.owner_adapter,
        crate::component_llm_workbench::COMPONENT_WORKBENCH_TASK_ADAPTER
    );
    assert_eq!(task.type_version, 1);
    assert!(USERDATA_BYTES.len() < 512 && UPLOAD_BYTES < 65_536 && REVOKED_UPLOAD_BYTES < 65_536);
    let request = yichen_contracts::SystemFilePickerRequest {
        request_id: "owned-selection".into(),
        mode: yichen_contracts::SystemFilePickerMode::Files,
        multiple: false,
        recursive: false,
        title: None,
        filters: vec![],
        purpose: "owned_component.small_input".into(),
    };
    request.validate().unwrap();
}

#[test]
#[ignore = "owned Windows Wry/PG/current normal ABI/TLS, actual thin finite consumer and synthetic roots; no OS dialog, UI or model; Task admission remains a separately gated stage"]
fn real_small_component_consumers_keep_original_transfer_when_display_retires() {
    small_component_consumer_inputs_use_original_declared_contracts();
    scenario::run();
}
