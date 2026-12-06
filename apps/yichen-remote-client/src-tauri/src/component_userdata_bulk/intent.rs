//! One original ToolIntent's typed body. Transport retries and durable byte
//! ownership remain in the existing upload/download drivers and receiver.
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{ComponentUserDataDownloadOperation, TransferActor, TransferEnqueueRequest, TransferObjectRef,
    TransferResourceRequest};
use yichen_interconnect::client::{ClientError, random_hex};

use crate::{component_projection::PortLease, native_files::{NativeFileConfig, NativeUploadCompletion, NativeUploadIntent, NativeUserDataReader},
    state::NativeWork};
use super::{CapturedUserDataCall, HeldUserDataUpload, OwnedByteStage, UserDataBulkKind, UserDataStageReference,
    USER_DATA_BRIDGE_BYTES, USER_DATA_BULK_DOMAIN, VerifiedUserDataResult, CapturedUserDataDownload};

pub(crate) struct UserDataToolIntent { body: IntentBody }
enum IntentBody {
    Replace(ReplaceBody),
    Download(DownloadBody),
}
enum ReplaceBody {
    Staging(Option<OwnedByteStage<()>>),
    Held { upload: HeldUserDataUpload, intent: NativeUploadIntent },
    Applied { call: CapturedUserDataCall, reference: UserDataStageReference },
}
struct DownloadBody {
    call: CapturedUserDataCall,
    result_id: String,
    dispatched: bool,
    result: Option<VerifiedUserDataResult>,
    reader: Option<NativeUserDataReader>,
    missing: bool,
    released: bool,
}

impl UserDataToolIntent {
    fn capture(port: &Arc<PortLease>, call_id: &str, path: &str, kind: UserDataBulkKind)
        -> Result<CapturedUserDataCall, ClientError> {
        let (_, scope, session) = port.native_file_context();
        let actor = TransferActor::ServerMember { member_id: session.member_id.clone().ok_or("remote.component_access_denied")?,
            device_id: session.device_id.clone() };
        // Terminal native metadata may retire after its verified reply. A lost
        // local ACK still maps this same call to the original canonical key.
        // Path/body are deliberately absent: retargeting must conflict.
        let encoded = serde_json::to_vec(&("yichen.component.user-data.operation.v1", &port.id,
            port.client_session_nonce(), &scope.workspace_id, &actor, call_id))
            .map_err(|_| "component.user_data_binding_invalid")?;
        let operation_id = format!("{:x}", Sha256::digest(encoded));
        CapturedUserDataCall::capture(port, call_id, &operation_id[..32], path, kind, &actor)
    }

    pub(crate) fn new_replace(port: &Arc<PortLease>, call_id: &str, path: &str, size: u32) -> Result<Self, ClientError> {
        let call = Self::capture(port, call_id, path, UserDataBulkKind::AtomicReplace)?;
        let stage = OwnedByteStage::new(call, random_hex::<32>()?, size as usize, ())?;
        Ok(Self { body: IntentBody::Replace(ReplaceBody::Staging(Some(stage))) })
    }

    pub(crate) fn new_download(port: &Arc<PortLease>, call_id: &str, path: &str, kind: UserDataBulkKind)
        -> Result<Self, ClientError> {
        if kind == UserDataBulkKind::AtomicReplace { return Err("component.port_request_invalid".into()); }
        let call = Self::capture(port, call_id, path, kind)?;
        let result_id = call.receiver_result_id()?;
        Ok(Self { body: IntentBody::Download(DownloadBody { call, result_id, dispatched: false,
            result: None, reader: None, missing: false, released: false }) })
    }

    pub(crate) fn is_complete(&self) -> bool {
        matches!(&self.body, IntentBody::Replace(ReplaceBody::Applied { .. }))
            || matches!(&self.body, IntentBody::Download(download) if download.missing || download.released)
    }

    pub(crate) fn begin_reply(&self) -> Result<Value, ClientError> {
        let IntentBody::Replace(replace) = &self.body else { return Err("component.user_data_stage_invalid".into()); };
        let stage_ref = match replace {
            ReplaceBody::Staging(Some(stage)) => { stage.call().check_before_dispatch()?; stage.stage_ref() },
            ReplaceBody::Held { upload, .. } => { upload.call().check_after_dispatch()?; &upload.reference().stage_ref },
            ReplaceBody::Applied { call, reference } => { call.check_after_dispatch()?; &reference.stage_ref },
            ReplaceBody::Staging(None) => return Err("component.user_data_stage_unavailable".into()),
        };
        Ok(json!({"stage_ref":stage_ref,"next_offset":0}))
    }

    pub(crate) fn append(&mut self, stage_ref: &str, offset: u32, bytes: &[u8]) -> Result<Value, ClientError> {
        let IntentBody::Replace(ReplaceBody::Staging(Some(stage))) = &mut self.body
            else { return Err("component.user_data_stage_sealed".into()); };
        Ok(json!({"next_offset":stage.append_current(stage_ref, offset, bytes)?}))
    }

    pub(crate) fn seal(&mut self, stage_ref: &str) -> Result<Value, ClientError> {
        let IntentBody::Replace(replace) = &mut self.body else { return Err("component.user_data_stage_invalid".into()); };
        let reference = match replace {
            ReplaceBody::Staging(Some(stage)) => stage.seal_current(stage_ref)?,
            ReplaceBody::Held { upload, .. } => { upload.call().check_after_dispatch()?; upload.reference() },
            ReplaceBody::Applied { call, reference } => { call.check_after_dispatch()?; &*reference },
            ReplaceBody::Staging(None) => return Err("component.user_data_stage_unavailable".into()),
        };
        if reference.stage_ref != stage_ref { return Err("component.user_data_stage_invalid".into()); }
        serde_json::to_value(reference).map_err(|_| "component.user_data_stage_invalid".into())
    }

    pub(crate) fn replace(&mut self, stage_ref: &str, prepared_fingerprint: &str, work: &mut Option<NativeWork>,
        finalize: impl FnOnce(&Arc<PortLease>, &CapturedUserDataCall, &UserDataStageReference, &NativeUploadCompletion)
            -> Result<Value, ClientError>) -> Result<Value, ClientError> {
        let IntentBody::Replace(replace) = &mut self.body else { return Err("component.user_data_stage_invalid".into()); };
        if let ReplaceBody::Staging(stage) = replace {
            let held = stage.as_ref().ok_or("component.user_data_stage_unavailable")?;
            held.call().check_before_dispatch()?;
            let reference = held.sealed_reference().ok_or("component.user_data_stage_incomplete")?;
            qualify(reference, stage_ref, prepared_fingerprint)?;
            let call = held.call();
            let intent = NativeUploadIntent::new(TransferEnqueueRequest { operation_id: call.operation_id().to_owned(),
                chunk_bytes: USER_DATA_BRIDGE_BYTES as u32,
                resource: TransferResourceRequest::ComponentUserDataAtomicReplaceUpload {
                    component_id: call.component_id().to_owned(), instance_id: call.instance_id().to_owned(),
                    client_session_id: call.client_session_id().to_owned(), relative_path: call.relative_path().to_owned(),
                    source: TransferObjectRef { domain: USER_DATA_BULK_DOMAIN.into(), object_id: reference.stage_ref.clone(),
                        version: reference.sha256.clone(), binding_generation: 1 },
                    total_bytes: u64::from(reference.size_bytes), sha256: reference.sha256.clone() } })?;
            let staged = stage.take().expect("same original stage above");
            let sealed = match staged.into_sealed() {
                Ok(sealed) => sealed,
                Err(original) => { *stage = Some(original); return Err("component.user_data_stage_incomplete".into()); },
            };
            *replace = ReplaceBody::Held { upload: HeldUserDataUpload::from_sealed(sealed), intent };
        }
        match replace {
            ReplaceBody::Held { upload, intent } => {
                qualify(upload.reference(), stage_ref, prepared_fingerprint)?;
                let result = upload.run_original(intent, work, true, finalize);
                let value = result.outcome?;
                let reference = upload.reference().clone();
                let call = upload.call().clone();
                *replace = ReplaceBody::Applied { call, reference };
                Ok(value)
            }
            ReplaceBody::Applied { call, reference } => {
                qualify(reference, stage_ref, prepared_fingerprint)?;
                call.check_after_dispatch()?;
                Ok(json!({"applied":true}))
            }
            ReplaceBody::Staging(_) => Err("component.user_data_stage_incomplete".into()),
        }
    }

    pub(crate) fn download(&mut self, work: &mut Option<NativeWork>, config: NativeFileConfig)
        -> Result<Value, ClientError> {
        use crate::native_files::{NativeUserDataResult, UserDataReceive, receive_userdata};
        let IntentBody::Download(download) = &mut self.body else { return Err("component.user_data_result_invalid".into()); };
        let port = if download.dispatched { download.call.check_after_dispatch()? } else { download.call.check_before_dispatch()? };
        if download.missing { return Ok(Value::Null); }
        if download.released { return Err("component.user_data_result_released".into()); }
        if let Some(result) = &download.result {
            return serde_json::to_value(result.reference()).map_err(|_| "component.user_data_result_invalid".into());
        }
        let (client, scope, session) = port.native_file_context();
        let request = UserDataReceive { operation_id: download.call.operation_id(), result_id: &download.result_id,
            component_id: download.call.component_id(), instance_id: download.call.instance_id(),
            client_session_id: download.call.client_session_id(), relative_path: download.call.relative_path(),
            operation: match download.call.kind() {
                UserDataBulkKind::Read => ComponentUserDataDownloadOperation::Read,
                UserDataBulkKind::List => ComponentUserDataDownloadOperation::List,
                UserDataBulkKind::AtomicReplace => return Err("transfer.conflict".into()),
            } };
        let admitted = work.take().ok_or("remote.control_busy")?;
        download.dispatched = true;
        let received = receive_userdata(client, scope, session, request, admitted, config, true)?;
        download.call.check_after_dispatch()?;
        match received {
            NativeUserDataResult::Missing { .. } => {
                if download.call.kind() != UserDataBulkKind::Read { return Err("transfer.conflict".into()); }
                download.missing = true;
                Ok(Value::Null)
            }
            NativeUserDataResult::Ready { descriptor, receiver, host_prepared_fingerprint, record_id, receipt, entity_fingerprint, reader, .. } => {
                let source = yichen_transfer::core::SourceSnapshot { object: descriptor.source.clone(), total_bytes: descriptor.total_bytes };
                let sha256 = descriptor.expected_sha256.clone().ok_or("transfer.conflict")?;
                let prepared = CapturedUserDataDownload::new(download.call.clone(), source, sha256, host_prepared_fingerprint)?;
                if prepared.result_id() != download.result_id { return Err("transfer.conflict".into()); }
                let verified = VerifiedUserDataResult::from_original_completion(prepared, descriptor, receiver, receipt, record_id, entity_fingerprint)?;
                let value = serde_json::to_value(verified.reference()).map_err(|_| "component.user_data_result_invalid")?;
                download.result = Some(verified);
                download.reader = reader;
                Ok(value)
            }
        }
    }

    pub(crate) fn read_result(&self, result_ref: &str, offset: u32, max_bytes: u32, config: NativeFileConfig,
        work: &Option<NativeWork>) -> Result<Value, ClientError> {
        let IntentBody::Download(download) = &self.body else { return Err("component.user_data_result_invalid".into()); };
        if download.released { return Err("component.user_data_result_released".into()); }
        let result = download.result.as_ref().ok_or("component.user_data_result_unavailable")?;
        let port = result.prepared().call().check_after_dispatch()?;
        result.check_read(result_ref, offset, max_bytes)?;
        let (client, scope, session) = port.native_file_context();
        let bytes = crate::native_files::read_userdata_result(client, scope, session, completed_request(result),
            u64::from(offset), max_bytes, config, work.as_ref().ok_or("remote.control_busy")?, download.reader.as_ref())?;
        result.prepared().call().check_after_dispatch()?;
        let chunk = result.completed_chunk(result_ref, offset, max_bytes, bytes)?;
        serde_json::to_value(chunk).map_err(|_| "component.user_data_result_invalid".into())
    }

    pub(crate) fn release_result(&mut self, result_ref: &str, config: NativeFileConfig,
        work: &Option<NativeWork>) -> Result<(), ClientError> {
        let IntentBody::Download(download) = &mut self.body else { return Err("component.user_data_result_invalid".into()); };
        let result = download.result.as_ref().ok_or("component.user_data_result_unavailable")?;
        let port = result.prepared().call().check_after_dispatch()?;
        if result.reference().result_ref != result_ref { return Err("component.user_data_result_invalid".into()); }
        if download.released { return Ok(()); }
        let (client, scope, session) = port.native_file_context();
        crate::native_files::release_userdata_result(client, scope, session, completed_request(result), config,
            work.as_ref().ok_or("remote.control_busy")?, download.reader.as_ref())?;
        result.prepared().call().check_after_dispatch()?;
        download.released = true;
        Ok(())
    }
}

fn completed_request(result: &VerifiedUserDataResult) -> crate::native_files::CompletedUserDataRequest<'_> {
    let call = result.prepared().call();
    let operation = match call.kind() {
        UserDataBulkKind::Read => ComponentUserDataDownloadOperation::Read,
        UserDataBulkKind::List => ComponentUserDataDownloadOperation::List,
        UserDataBulkKind::AtomicReplace => unreachable!("verified download rejects mutation kind"),
    };
    crate::native_files::CompletedUserDataRequest { result_id: result.prepared().result_id(), record_id: result.record_id(),
        component_id: call.component_id(), relative_path: call.relative_path(), operation,
        host_prepared_fingerprint: result.prepared().host_prepared_fingerprint(),
        receipt: result.receipt(), entity_fingerprint: result.entity_fingerprint(), source: &result.prepared().source().object,
        total_bytes: result.prepared().source().total_bytes, sha256: result.prepared().sha256() }
}

fn qualify(reference: &UserDataStageReference, stage_ref: &str, fingerprint: &str) -> Result<(), ClientError> {
    if reference.stage_ref != stage_ref || reference.prepared_fingerprint != fingerprint {
        return Err("remote.idempotency_conflict".into());
    }
    Ok(())
}
