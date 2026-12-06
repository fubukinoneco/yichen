use std::collections::BTreeMap;
use std::path::Path;

use yichen_contracts::{
    FileWriteRequest, ResourceAssociatedFile, ResourceBoundaryEntry, ResourceBoundaryEntryKind,
    ResourceLocalFacts,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope, FileReferenceLifetime, FileService};

use crate::{
    ResourceAccessService, ResourceCredentialReadStatus, ResourceCredentialService,
    ResourceLocalFactExtractor, ResourceLocationCache,
};

const REFERENCE_LIFETIME_MS: u64 = 600_000;

pub(crate) struct AssociatedOutputRequest<'a> {
    pub resource_id: u64,
    pub expected_credential_revision: u64,
    pub association_id: &'a str,
    pub relative_ref: &'a str,
    pub display_name: &'a str,
    pub relation_type: &'a str,
    pub media_type: &'a str,
    pub producer: &'a str,
    pub schema_ref: Option<&'a str>,
    pub bytes: &'a [u8],
}

pub(crate) struct AssociatedOutputResult {
    pub credential_revision: u64,
    pub relative_ref: String,
    pub local_facts: ResourceLocalFacts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AssociatedOutputError {
    InvalidRequest,
    LocationUnavailable,
    CredentialUnavailable,
    RevisionConflict,
    OutputConflict,
    WriteFailed,
    FactsUnavailable,
}

pub(crate) fn write_associated_output(
    registry: &ControlledFileRegistry,
    locations: &ResourceLocationCache,
    request: &AssociatedOutputRequest<'_>,
    scope: &FileAccessScope,
    now_unix_ms: u64,
) -> Result<AssociatedOutputResult, AssociatedOutputError> {
    let expires_at_unix_ms = now_unix_ms
        .checked_add(REFERENCE_LIFETIME_MS)
        .ok_or(AssociatedOutputError::InvalidRequest)?;
    let lifetime = FileReferenceLifetime::Session { expires_at_unix_ms };
    let location = locations
        .location_by_resource_id(request.resource_id)
        .map_err(|_| AssociatedOutputError::LocationUnavailable)?;
    let access = ResourceAccessService::new(registry, locations);
    let read_reference = access
        .issue_descendant(
            &location,
            &location.credential_relative_path,
            scope,
            now_unix_ms,
        )
        .map_err(|_| AssociatedOutputError::CredentialUnavailable)?;
    let credential_service = ResourceCredentialService::new(registry);
    let report = credential_service
        .inspect(&read_reference.reference_id, scope, now_unix_ms)
        .map_err(|_| AssociatedOutputError::CredentialUnavailable)?;
    if report.status != ResourceCredentialReadStatus::Valid {
        return Err(AssociatedOutputError::CredentialUnavailable);
    }
    let mut package = report
        .package
        .ok_or(AssociatedOutputError::CredentialUnavailable)?;
    if package.credential.credential_revision != request.expected_credential_revision
        || package
            .manifest
            .entries
            .iter()
            .any(|entry| entry.relative_ref == request.relative_ref)
        || package.manifest.associated_files.iter().any(|item| {
            item.association_id == request.association_id
                || item.relative_ref == request.relative_ref
        })
    {
        return Err(AssociatedOutputError::RevisionConflict);
    }
    let next_revision = request
        .expected_credential_revision
        .checked_add(1)
        .ok_or(AssociatedOutputError::InvalidRequest)?;
    package.credential.credential_revision = next_revision;
    package.credential.updated_at_unix_ms = now_unix_ms;
    package.manifest.credential_revision = next_revision;
    package.manifest.entries.push(ResourceBoundaryEntry {
        relative_ref: request.relative_ref.to_owned(),
        kind: ResourceBoundaryEntryKind::File,
        media_type: Some(request.media_type.to_owned()),
        size_bytes: Some(request.bytes.len() as u64),
        modified_at_unix_ms: Some(now_unix_ms),
    });
    package
        .manifest
        .entries
        .sort_by(|left, right| left.relative_ref.cmp(&right.relative_ref));
    package
        .manifest
        .associated_files
        .push(ResourceAssociatedFile {
            association_id: request.association_id.to_owned(),
            relation_type: request.relation_type.to_owned(),
            relative_ref: request.relative_ref.to_owned(),
            media_type: request.media_type.to_owned(),
            display_name: request.display_name.to_owned(),
            created_at_unix_ms: now_unix_ms,
            updated_at_unix_ms: now_unix_ms,
            producer: request.producer.to_owned(),
            schema_ref: request.schema_ref.map(str::to_owned),
            extensions: BTreeMap::new(),
        });
    package
        .manifest
        .associated_files
        .sort_by(|left, right| left.association_id.cmp(&right.association_id));
    let credential_write = registry
        .issue_confirmed_write_descendant(
            &location.root_reference_id,
            scope,
            &location.credential_relative_path,
            lifetime,
            now_unix_ms,
        )
        .map_err(|_| AssociatedOutputError::CredentialUnavailable)?;
    let container = location
        .credential_relative_path
        .parent()
        .unwrap_or_else(|| Path::new(""));
    let output_relative = container.join(Path::new(request.relative_ref));
    let target = registry
        .issue_confirmed_new_file_descendant(
            &location.root_reference_id,
            scope,
            &output_relative,
            lifetime,
            now_unix_ms,
        )
        .map_err(|_| AssociatedOutputError::OutputConflict)?;
    FileService::new(registry)
        .write(
            &FileWriteRequest {
                target_reference_id: target.reference_id,
                bytes: request.bytes.to_vec(),
            },
            scope,
            now_unix_ms,
        )
        .map_err(|_| AssociatedOutputError::WriteFailed)?;
    credential_service
        .revise(
            &credential_write.reference_id,
            scope,
            request.expected_credential_revision,
            &package,
            now_unix_ms,
        )
        .map_err(|_| AssociatedOutputError::CredentialUnavailable)?;
    let refreshed_credential = access
        .issue_descendant(
            &location,
            &location.credential_relative_path,
            scope,
            now_unix_ms,
        )
        .map_err(|_| AssociatedOutputError::CredentialUnavailable)?;
    let local_facts = ResourceLocalFactExtractor::new(registry)
        .extract(&refreshed_credential.reference_id, scope, now_unix_ms)
        .map_err(|_| AssociatedOutputError::FactsUnavailable)?;
    Ok(AssociatedOutputResult {
        credential_revision: next_revision,
        relative_ref: request.relative_ref.to_owned(),
        local_facts,
    })
}
