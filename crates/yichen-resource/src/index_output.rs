use std::fmt;
use std::sync::Arc;

use yichen_contracts::{ResourceIndexOutputWriteRequest, ResourceIndexOutputWriteResult};
use yichen_files::{ControlledFileRegistry, FileAccessScope};

use crate::ResourceLocationCache;
use crate::associated_output::{
    AssociatedOutputError, AssociatedOutputRequest, write_associated_output,
};

pub struct ResourceIndexOutputService {
    registry: Arc<ControlledFileRegistry>,
    locations: Arc<ResourceLocationCache>,
}

impl ResourceIndexOutputService {
    #[must_use]
    pub const fn new(
        registry: Arc<ControlledFileRegistry>,
        locations: Arc<ResourceLocationCache>,
    ) -> Self {
        Self {
            registry,
            locations,
        }
    }

    pub fn write(
        &self,
        request: &ResourceIndexOutputWriteRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResourceIndexOutputWriteResult, ResourceIndexOutputError> {
        request
            .validate()
            .map_err(|_| output_error(ResourceIndexOutputErrorKind::InvalidRequest))?;
        if now_unix_ms == 0
            || !serde_json::from_slice::<serde_json::Value>(&request.bytes)
                .is_ok_and(|value| value.is_object())
        {
            return Err(output_error(ResourceIndexOutputErrorKind::InvalidRequest));
        }
        let output = write_associated_output(
            &self.registry,
            &self.locations,
            &AssociatedOutputRequest {
                resource_id: request.resource_id,
                expected_credential_revision: request.expected_credential_revision,
                association_id: &request.association_id,
                relative_ref: &request.relative_ref,
                display_name: &request.display_name,
                relation_type: "xingshi.index_output",
                media_type: "application/json",
                producer: "xingshi.resource_index",
                schema_ref: Some("yichen.xingshi.resource_index_result.v1"),
                bytes: &request.bytes,
            },
            scope,
            now_unix_ms,
        )
        .map_err(map_output_error)?;
        let result = ResourceIndexOutputWriteResult {
            resource_id: request.resource_id,
            credential_revision: output.credential_revision,
            relative_ref: output.relative_ref,
            local_facts: output.local_facts,
        };
        result
            .validate()
            .map_err(|_| output_error(ResourceIndexOutputErrorKind::FactsUnavailable))?;
        Ok(result)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexOutputErrorKind {
    InvalidRequest,
    LocationUnavailable,
    CredentialUnavailable,
    RevisionConflict,
    OutputConflict,
    WriteFailed,
    FactsUnavailable,
}

pub struct ResourceIndexOutputError {
    kind: ResourceIndexOutputErrorKind,
}

impl ResourceIndexOutputError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexOutputErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceIndexOutputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceIndexOutputError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceIndexOutputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen resource index output error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexOutputError {}

const fn output_error(kind: ResourceIndexOutputErrorKind) -> ResourceIndexOutputError {
    ResourceIndexOutputError { kind }
}

fn map_output_error(error: AssociatedOutputError) -> ResourceIndexOutputError {
    output_error(match error {
        AssociatedOutputError::InvalidRequest => ResourceIndexOutputErrorKind::InvalidRequest,
        AssociatedOutputError::LocationUnavailable => {
            ResourceIndexOutputErrorKind::LocationUnavailable
        }
        AssociatedOutputError::CredentialUnavailable => {
            ResourceIndexOutputErrorKind::CredentialUnavailable
        }
        AssociatedOutputError::RevisionConflict => ResourceIndexOutputErrorKind::RevisionConflict,
        AssociatedOutputError::OutputConflict => ResourceIndexOutputErrorKind::OutputConflict,
        AssociatedOutputError::WriteFailed => ResourceIndexOutputErrorKind::WriteFailed,
        AssociatedOutputError::FactsUnavailable => ResourceIndexOutputErrorKind::FactsUnavailable,
    })
}
