use super::{MOVE_TASK_PROVIDER, MOVE_TASK_TYPE};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use yichen_contracts::{StandardTaskReference, UnifiedTransferIdentity};
use yichen_jobs::StandardTaskProviderError;

pub(super) struct MoveLocator {
    source_hint: String,
    transfer_id: String,
    operation_id: String,
}

pub(super) fn encode(
    identity: &UnifiedTransferIdentity,
) -> Result<String, StandardTaskProviderError> {
    identity
        .validate()
        .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    Ok(format!(
        "m1:{}:{}",
        source_hint(&identity.source_id),
        URL_SAFE_NO_PAD.encode(identity.idempotency_key.as_bytes())
    ))
}

pub(super) fn reference_locator(
    reference: &StandardTaskReference,
) -> Result<MoveLocator, StandardTaskProviderError> {
    reference
        .validate()
        .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
    if reference.provider_id != MOVE_TASK_PROVIDER || reference.type_id != MOVE_TASK_TYPE {
        return Err(StandardTaskProviderError::InvalidRequest);
    }
    let mut parts = reference
        .owner_locator
        .as_deref()
        .ok_or(StandardTaskProviderError::InvalidRequest)?
        .split(':');
    let version = parts.next();
    let hint = parts
        .next()
        .ok_or(StandardTaskProviderError::InvalidRequest)?;
    let encoded_operation = parts
        .next()
        .ok_or(StandardTaskProviderError::InvalidRequest)?;
    if version != Some("m1")
        || parts.next().is_some()
        || hint.len() != 64
        || !hint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(StandardTaskProviderError::InvalidRequest);
    }
    let operation_id = String::from_utf8(
        URL_SAFE_NO_PAD
            .decode(encoded_operation)
            .map_err(|_| StandardTaskProviderError::InvalidRequest)?,
    )
    .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
    if URL_SAFE_NO_PAD.encode(operation_id.as_bytes()) != encoded_operation {
        return Err(StandardTaskProviderError::InvalidRequest);
    }
    // Use the original UTF-8 byte/identifier contract before any source query.
    // This hint is only a locator; it never supplies a journal source identity.
    UnifiedTransferIdentity {
        protocol_version: 1,
        source_id: hint.into(),
        transfer_id: reference.task_ref.clone(),
        idempotency_key: operation_id.clone(),
    }
    .validate()
    .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
    Ok(MoveLocator {
        source_hint: hint.into(),
        transfer_id: reference.task_ref.clone(),
        operation_id,
    })
}

impl MoveLocator {
    pub(super) fn for_source(
        &self,
        captured_source_id: &str,
    ) -> Result<Option<UnifiedTransferIdentity>, StandardTaskProviderError> {
        if self.source_hint != source_hint(captured_source_id) {
            return Ok(None);
        }
        let identity = UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: captured_source_id.into(),
            transfer_id: self.transfer_id.clone(),
            idempotency_key: self.operation_id.clone(),
        };
        identity
            .validate()
            .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        Ok(Some(identity))
    }
}

fn source_hint(source_id: &str) -> String {
    hex::encode(Sha256::digest(source_id.as_bytes()))
}
