//! Finite native userdata consumer over the original durable receiver. The
//! caller supplies its captured tool scope and already-admitted native work.
use yichen_contracts::{ComponentUserDataDownloadOperation, RemoteAuthenticatedSession, TransferCommitReceipt,
    TransferEnqueueRequest, TransferObjectRef, TransferReceiverIntent, TransferResourceRequest, UnifiedTransferDescriptor};
use yichen_interconnect::client::ClientError;
use yichen_transfer::core::CoreError;

use crate::{RemoteClient, state::{NativeWork, Scope}};
use super::{client_picker::choice_scope, completed::{CompletedBody, CompletedExpectation, CompletedUserDataExpectation},
    download_driver::{DownloadCompletion, DownloadDriver, core_error}, picker::HeldDestination,
    platform::NativeFileConfig, preparation::{ReceiverRequest, prepare_held, resume_original_if_present},
    receiver_expectation::PublishedSourceExpectation, record::ResumeOwner, recovery::DestinationPurpose};
pub(crate) use super::completed::NativeUserDataReader;

pub(crate) struct UserDataReceive<'a> {
    pub operation_id: &'a str,
    pub result_id: &'a str,
    pub component_id: &'a str,
    pub instance_id: &'a str,
    pub client_session_id: &'a str,
    pub relative_path: &'a str,
    pub operation: ComponentUserDataDownloadOperation,
}

pub(crate) enum NativeUserDataResult {
    Missing { resources_draining: bool },
    Ready { descriptor: UnifiedTransferDescriptor, receiver: TransferReceiverIntent,
        host_prepared_fingerprint: String, record_id: String, receipt: TransferCommitReceipt,
        entity_fingerprint: String, resources_draining: bool, reader: Option<NativeUserDataReader> },
}

pub(crate) struct CompletedUserDataRequest<'a> {
    pub result_id: &'a str,
    pub component_id: &'a str,
    pub relative_path: &'a str,
    pub operation: ComponentUserDataDownloadOperation,
    pub host_prepared_fingerprint: &'a str,
    pub record_id: &'a str,
    pub receipt: &'a TransferCommitReceipt,
    pub entity_fingerprint: &'a str,
    pub source: &'a TransferObjectRef,
    pub total_bytes: u64,
    pub sha256: &'a str,
}

pub(crate) fn receive_userdata(client: &RemoteClient, scope: &Scope, session: &RemoteAuthenticatedSession,
    request: UserDataReceive<'_>, work: NativeWork, config: NativeFileConfig, explicit_resume: bool)
    -> Result<NativeUserDataResult, ClientError> {
    client.check_transfer_session(scope, session)?;
    let expected = PublishedSourceExpectation::UserData { component_id: request.component_id.into(),
        instance_id: request.instance_id.into(), client_session_id: request.client_session_id.into(),
        relative_path: request.relative_path.into(), operation: request.operation, operation_id: request.operation_id.into() };
    expected.validate().map_err(core_error)?;
    let actor = choice_scope(scope, session)?.actor;
    let storage_owner = scope.material.identity.identity().person_id().as_str();
    let bulk = client.core.native_file_owner.begin_bulk()?;
    let native = client.core.native_file_owner.acquire(&client.core.root, config).map_err(|_| "transfer.storage_unavailable")?;
    let receive = || ReceiverRequest { source_id: &scope.workspace_id, actor: &actor, storage_owner,
        operation_id: request.operation_id, source: None, published_source: Some(&expected), total_bytes: None, expected_sha256: None };
    // Deterministic original-record recovery wins before any new owned stage.
    let prepared = match resume_original_if_present(&native, receive()).map_err(core_error)? {
        Some(prepared) => prepared,
        None => {
            let destination = HeldDestination::private_userdata(&native, storage_owner, request.result_id,
                request.component_id, request.relative_path, request.operation).map_err(|_| "transfer.storage_unavailable")?;
            prepare_held(&native, receive(), destination).map_err(core_error)?
        }
    };
    if !matches!(&prepared.preparation().purpose, DestinationPurpose::PrivateUserDataResult {
        result_id, component_id, relative_path, operation }
        if result_id == request.result_id && component_id == request.component_id
            && relative_path == request.relative_path && *operation == request.operation) {
        return Err("transfer.conflict".into());
    }
    let enqueue = TransferEnqueueRequest { operation_id: request.operation_id.into(), chunk_bytes: 32_768,
        resource: TransferResourceRequest::ComponentUserDataDownload { component_id: request.component_id.into(),
            instance_id: request.instance_id.into(), client_session_id: request.client_session_id.into(),
            relative_path: request.relative_path.into(), operation: request.operation, receiver: prepared.preparation().receiver.clone() } };
    client.check_transfer_session(scope, session)?;
    let result = DownloadDriver::new(client.clone(), scope.clone(), session.clone(), work, bulk)
        .run(prepared, Some(enqueue), explicit_resume, &native);
    let completion = result.outcome?;
    client.check_transfer_session(scope, session)?;
    match completion {
        DownloadCompletion::UserDataMissing => Ok(NativeUserDataResult::Missing { resources_draining: result.resources_draining }),
        DownloadCompletion::PrivateUserData { descriptor, receiver, host_prepared_fingerprint, record_id, receipt, entity_fingerprint, reader } =>
            Ok(NativeUserDataResult::Ready { descriptor, receiver, host_prepared_fingerprint, record_id, receipt, entity_fingerprint,
                resources_draining: result.resources_draining, reader }),
        _ => Err("transfer.conflict".into()),
    }
}

pub(crate) fn read_userdata_result(client: &RemoteClient, scope: &Scope, session: &RemoteAuthenticatedSession,
    request: CompletedUserDataRequest<'_>, offset: u64, max_bytes: u32, config: NativeFileConfig, work: &NativeWork,
    reader: Option<&NativeUserDataReader>)
    -> Result<Vec<u8>, ClientError> {
    if max_bytes == 0 || max_bytes > 32_768 || offset > request.total_bytes { return Err("transfer.limited".into()); }
    let length = (request.total_bytes - offset).min(u64::from(max_bytes)) as u32;
    if let Some(reader) = reader {
        client.check_transfer_session(scope, session)?;
        if request.total_bytes > request.operation.max_bytes() { return Err("transfer.limited".into()); }
        let actor = choice_scope(scope, session)?.actor;
        let output = reader.read(ResumeOwner { record_id: request.record_id, source_id: &scope.workspace_id,
            actor: &actor, storage_owner: scope.material.identity.identity().person_id().as_str() }, request.receipt,
            request.entity_fingerprint, CompletedExpectation { source: request.source, total_bytes: request.total_bytes, sha256: request.sha256 },
            CompletedUserDataExpectation { result_id: request.result_id, component_id: request.component_id,
                relative_path: request.relative_path, operation: request.operation, host_prepared_fingerprint: request.host_prepared_fingerprint },
            offset, length).map_err(core_error)?;
        client.check_transfer_session(scope, session)?;
        return Ok(output);
    }
    with_completed(client, scope, session, request, config, work, false, |body| {
        if length == 0 { body.inspect()?; Ok(Vec::new()) } else { body.read_range(offset, length) }
    })
}

pub(crate) fn release_userdata_result(client: &RemoteClient, scope: &Scope, session: &RemoteAuthenticatedSession,
    request: CompletedUserDataRequest<'_>, config: NativeFileConfig, work: &NativeWork,
    reader: Option<&NativeUserDataReader>) -> Result<(), ClientError> {
    if let Some(reader) = reader {
        client.check_transfer_session(scope, session)?;
        let actor = choice_scope(scope, session)?.actor;
        reader.release(ResumeOwner { record_id: request.record_id, source_id: &scope.workspace_id,
            actor: &actor, storage_owner: scope.material.identity.identity().person_id().as_str() }, request.receipt,
            request.entity_fingerprint, CompletedExpectation { source: request.source, total_bytes: request.total_bytes, sha256: request.sha256 },
            CompletedUserDataExpectation { result_id: request.result_id, component_id: request.component_id,
                relative_path: request.relative_path, operation: request.operation, host_prepared_fingerprint: request.host_prepared_fingerprint },
            || {
                let native = client.core.native_file_owner.acquire(&client.core.root, config).map_err(|_| CoreError::StorageUnavailable)?;
                native.userdata_parent(scope.material.identity.identity().person_id().as_str(), false)
                    .map(|(_, private, _)| private).map_err(|_| CoreError::StorageUnavailable)
            }, || client.check_transfer_session(scope, session).map_err(|_| CoreError::Revoked))
                .map_err(core_error)?;
        client.check_transfer_session(scope, session).map_err(|_| ClientError::from("transfer.effect_uncertain"))?;
        return Ok(());
    }
    with_completed(client, scope, session, request, config, work, true, CompletedBody::remove_owned)
}

fn with_completed<T>(client: &RemoteClient, scope: &Scope, session: &RemoteAuthenticatedSession,
    request: CompletedUserDataRequest<'_>, config: NativeFileConfig, _work: &NativeWork, mutation: bool,
    operation: impl FnOnce(CompletedBody) -> Result<T, CoreError>) -> Result<T, ClientError> {
    client.check_transfer_session(scope, session)?;
    if request.total_bytes > request.operation.max_bytes() { return Err("transfer.limited".into()); }
    let actor = choice_scope(scope, session)?.actor;
    let native = client.core.native_file_owner.acquire(&client.core.root, config).map_err(|_| "transfer.storage_unavailable")?;
    let body = CompletedBody::open_userdata(&native, ResumeOwner { record_id: request.record_id,
        source_id: &scope.workspace_id, actor: &actor, storage_owner: scope.material.identity.identity().person_id().as_str() },
        request.receipt, request.entity_fingerprint, CompletedExpectation { source: request.source,
            total_bytes: request.total_bytes, sha256: request.sha256 },
        CompletedUserDataExpectation { result_id: request.result_id, component_id: request.component_id,
            relative_path: request.relative_path, operation: request.operation,
            host_prepared_fingerprint: request.host_prepared_fingerprint }).map_err(core_error)?;
    client.check_transfer_session(scope, session)?;
    let result = operation(body).map_err(core_error)?;
    if let Err(error) = client.check_transfer_session(scope, session) {
        return Err(if mutation { "transfer.effect_uncertain".into() } else { error.into() });
    }
    Ok(result)
}
