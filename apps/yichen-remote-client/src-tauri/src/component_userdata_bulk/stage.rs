use std::sync::Arc;

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::TransferObjectRef;
use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};

use super::consumer::{CallBinding, lower_hex};
use super::{
    CapturedUserDataCall, USER_DATA_BRIDGE_BYTES, USER_DATA_BULK_DOMAIN, USER_DATA_MAX_BYTES,
    UserDataBulkKind,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UserDataStageReference {
    pub(crate) stage_ref: String,
    pub(crate) size_bytes: u32,
    pub(crate) sha256: String,
    pub(crate) prepared_fingerprint: String,
}

/// Exactly one original call's local IPC input. Its original bounded intent
/// slot admits allocation; B must not retain a global execution permit.
pub(crate) struct OwnedByteStage<B> {
    call: CapturedUserDataCall,
    stage_ref: String,
    expected_bytes: usize,
    bytes: Vec<u8>,
    hash: Sha256,
    sealed: Option<UserDataStageReference>,
    budget: B,
}

impl<B> OwnedByteStage<B> {
    pub(crate) fn new(
        call: CapturedUserDataCall,
        native_stage_ref: String,
        expected_bytes: usize,
        budget: B,
    ) -> Result<Self, &'static str> {
        if call.binding.kind != UserDataBulkKind::AtomicReplace || !lower_hex(&native_stage_ref, 64)
        {
            return Err("component.user_data_stage_invalid");
        }
        if expected_bytes > USER_DATA_MAX_BYTES {
            return Err("component.user_data_file_too_large");
        }
        Ok(Self {
            call,
            stage_ref: native_stage_ref,
            expected_bytes,
            bytes: Vec::with_capacity(expected_bytes),
            hash: Sha256::new(),
            sealed: None,
            budget,
        })
    }

    pub(crate) fn call(&self) -> &CapturedUserDataCall {
        &self.call
    }

    pub(crate) fn stage_ref(&self) -> &str {
        &self.stage_ref
    }

    pub(crate) fn next_offset(&self) -> u32 {
        self.bytes.len() as u32
    }

    pub(crate) fn sealed_reference(&self) -> Option<&UserDataStageReference> { self.sealed.as_ref() }

    /// Used only by the attachment to the original native ToolIntent. The
    /// renderer supplies no binding facts and cannot reconstruct another call.
    pub(crate) fn append_current(
        &mut self,
        stage_ref: &str,
        offset: u32,
        bytes: &[u8],
    ) -> Result<u32, yichen_interconnect::client::ClientError> {
        self.call.check_before_dispatch()?;
        if self.stage_ref != stage_ref {
            return Err("component.user_data_stage_invalid".into());
        }
        self.append_qualified(offset, bytes).map_err(Into::into)
    }

    pub(crate) fn append(
        &mut self,
        call: &CapturedUserDataCall,
        stage_ref: &str,
        offset: u32,
        bytes: &[u8],
    ) -> Result<u32, &'static str> {
        self.qualify(&call.binding, stage_ref)?;
        self.append_qualified(offset, bytes)
    }

    fn append_qualified(&mut self, offset: u32, bytes: &[u8]) -> Result<u32, &'static str> {
        if self.sealed.is_some() {
            return Err("component.user_data_stage_sealed");
        }
        if bytes.is_empty() || bytes.len() > USER_DATA_BRIDGE_BYTES {
            return Err("component.user_data_stage_chunk_invalid");
        }
        let start = offset as usize;
        let end = start
            .checked_add(bytes.len())
            .ok_or("component.user_data_stage_chunk_invalid")?;
        if end > self.expected_bytes {
            return Err("component.user_data_stage_chunk_invalid");
        }
        if start < self.bytes.len() {
            // A lost local acknowledgement repeats only the identical chunk.
            if self.bytes.get(start..end) != Some(bytes) {
                return Err("remote.idempotency_conflict");
            }
            return Ok(self.bytes.len() as u32);
        }
        if start != self.bytes.len() {
            return Err("component.user_data_stage_chunk_invalid");
        }
        self.hash.update(bytes);
        self.bytes.extend_from_slice(bytes);
        Ok(self.bytes.len() as u32)
    }

    pub(crate) fn seal(
        &mut self,
        call: &CapturedUserDataCall,
        stage_ref: &str,
    ) -> Result<&UserDataStageReference, &'static str> {
        self.qualify(&call.binding, stage_ref)?;
        self.seal_qualified()
    }

    pub(crate) fn seal_current(
        &mut self,
        stage_ref: &str,
    ) -> Result<&UserDataStageReference, yichen_interconnect::client::ClientError> {
        self.call.check_before_dispatch()?;
        if self.stage_ref != stage_ref {
            return Err("component.user_data_stage_invalid".into());
        }
        self.seal_qualified().map_err(Into::into)
    }

    fn seal_qualified(&mut self) -> Result<&UserDataStageReference, &'static str> {
        if self.bytes.len() != self.expected_bytes {
            return Err("component.user_data_stage_incomplete");
        }
        if self.sealed.is_none() {
            let sha256 = format!("{:x}", self.hash.clone().finalize());
            let source = TransferObjectRef {
                domain: USER_DATA_BULK_DOMAIN.into(),
                object_id: self.stage_ref.clone(),
                version: sha256.clone(),
                binding_generation: 1,
            };
            source
                .validate()
                .map_err(|_| "component.user_data_stage_invalid")?;
            let prepared_fingerprint = fingerprint(&(
                &self.call.binding,
                &source,
                self.expected_bytes as u64,
                &sha256,
            ))?;
            self.sealed = Some(UserDataStageReference {
                stage_ref: self.stage_ref.clone(),
                size_bytes: self.expected_bytes as u32,
                sha256,
                prepared_fingerprint,
            });
        }
        Ok(self.sealed.as_ref().expect("sealed above"))
    }

    pub(crate) fn into_sealed(self) -> Result<SealedOwnedBytes<B>, Self> {
        let Some(reference) = self.sealed.clone() else {
            return Err(self);
        };
        let source = TransferObjectRef {
            domain: USER_DATA_BULK_DOMAIN.into(),
            object_id: self.stage_ref.clone(),
            version: reference.sha256.clone(),
            binding_generation: 1,
        };
        Ok(SealedOwnedBytes {
            call: self.call,
            source,
            bytes: Arc::new(self.bytes),
            reference,
            budget: self.budget,
        })
    }

    fn qualify(&self, call: &CallBinding, stage_ref: &str) -> Result<(), &'static str> {
        if &self.call.binding != call || self.stage_ref != stage_ref {
            return Err("component.user_data_stage_invalid");
        }
        Ok(())
    }
}

/// Owned by an attachment to the original ToolIntent. No clone, Deserialize,
/// path access, global registry or second dispatch key is provided.
pub(crate) struct SealedOwnedBytes<B> {
    call: CapturedUserDataCall,
    source: TransferObjectRef,
    bytes: Arc<Vec<u8>>,
    reference: UserDataStageReference,
    budget: B,
}

impl<B> SealedOwnedBytes<B> {
    pub(crate) fn call(&self) -> &CapturedUserDataCall {
        &self.call
    }
    pub(crate) fn reference(&self) -> &UserDataStageReference {
        &self.reference
    }

    pub(crate) fn into_driver_parts(
        self,
    ) -> (
        OwnedByteBody,
        CapturedUserDataCall,
        UserDataStageReference,
        B,
    ) {
        (
            OwnedByteBody {
                source: self.source,
                bytes: self.bytes,
            },
            self.call,
            self.reference,
            self.budget,
        )
    }
}

pub(crate) struct OwnedByteBody {
    source: TransferObjectRef,
    bytes: Arc<Vec<u8>>,
}

impl TransferSource for OwnedByteBody {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot {
            object: self.source.clone(),
            total_bytes: self.bytes.len() as u64,
        })
    }

    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if object != &self.source || length > yichen_contracts::TRANSFER_CHUNK_BYTES {
            return Err(CoreError::Conflict);
        }
        let start = usize::try_from(offset).map_err(|_| CoreError::InvalidContract)?;
        let end = start
            .checked_add(length as usize)
            .ok_or(CoreError::InvalidContract)?;
        self.bytes
            .get(start..end)
            .map(<[u8]>::to_vec)
            .ok_or(CoreError::InvalidContract)
    }
}

fn fingerprint(value: &impl Serialize) -> Result<String, &'static str> {
    let bytes = serde_json::to_vec(&("yichen.component.user-data.local-stage.v1", value))
        .map_err(|_| "component.user_data_stage_invalid")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
