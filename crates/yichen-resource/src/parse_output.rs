use std::fmt;
use std::sync::Arc;

use yichen_contracts::{ResourceParseArtifactWriteRequest, ResourceParseArtifactWriteResult};
use yichen_files::{ControlledFileRegistry, FileAccessScope};

use crate::ResourceLocationCache;
use crate::associated_output::{
    AssociatedOutputError, AssociatedOutputRequest, write_associated_output,
};

pub struct ResourceParseArtifactService {
    registry: Arc<ControlledFileRegistry>,
    locations: Arc<ResourceLocationCache>,
}

impl ResourceParseArtifactService {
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
        request: &ResourceParseArtifactWriteRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResourceParseArtifactWriteResult, ResourceParseArtifactError> {
        request
            .validate()
            .map_err(|_| artifact_error(ResourceParseArtifactErrorKind::InvalidRequest))?;
        if now_unix_ms == 0 {
            return Err(artifact_error(
                ResourceParseArtifactErrorKind::InvalidRequest,
            ));
        }
        let output = write_associated_output(
            &self.registry,
            &self.locations,
            &AssociatedOutputRequest {
                resource_id: request.resource_id,
                expected_credential_revision: request.expected_credential_revision,
                association_id: &request.artifact_id,
                relative_ref: &request.relative_ref,
                display_name: &request.display_name,
                relation_type: &request.relation_type,
                media_type: &request.media_type,
                producer: "xingshi.resource_parse",
                schema_ref: request.schema_ref.as_deref(),
                bytes: &request.bytes,
            },
            scope,
            now_unix_ms,
        )
        .map_err(map_artifact_error)?;
        let result = ResourceParseArtifactWriteResult {
            resource_id: request.resource_id,
            credential_revision: output.credential_revision,
            relative_ref: output.relative_ref,
            local_facts: output.local_facts,
        };
        result
            .validate()
            .map_err(|_| artifact_error(ResourceParseArtifactErrorKind::FactsUnavailable))?;
        Ok(result)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceParseArtifactErrorKind {
    InvalidRequest,
    LocationUnavailable,
    CredentialUnavailable,
    RevisionConflict,
    OutputConflict,
    WriteFailed,
    FactsUnavailable,
}

pub struct ResourceParseArtifactError {
    kind: ResourceParseArtifactErrorKind,
}

impl ResourceParseArtifactError {
    #[must_use]
    pub const fn kind(&self) -> ResourceParseArtifactErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceParseArtifactError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceParseArtifactError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceParseArtifactError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen parse artifact error: {:?}", self.kind)
    }
}

impl std::error::Error for ResourceParseArtifactError {}

const fn artifact_error(kind: ResourceParseArtifactErrorKind) -> ResourceParseArtifactError {
    ResourceParseArtifactError { kind }
}

fn map_artifact_error(error: AssociatedOutputError) -> ResourceParseArtifactError {
    artifact_error(match error {
        AssociatedOutputError::InvalidRequest => ResourceParseArtifactErrorKind::InvalidRequest,
        AssociatedOutputError::LocationUnavailable => {
            ResourceParseArtifactErrorKind::LocationUnavailable
        }
        AssociatedOutputError::CredentialUnavailable => {
            ResourceParseArtifactErrorKind::CredentialUnavailable
        }
        AssociatedOutputError::RevisionConflict => ResourceParseArtifactErrorKind::RevisionConflict,
        AssociatedOutputError::OutputConflict => ResourceParseArtifactErrorKind::OutputConflict,
        AssociatedOutputError::WriteFailed => ResourceParseArtifactErrorKind::WriteFailed,
        AssociatedOutputError::FactsUnavailable => ResourceParseArtifactErrorKind::FactsUnavailable,
    })
}
