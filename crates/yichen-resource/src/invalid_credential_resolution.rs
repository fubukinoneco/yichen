use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_MANAGER_INVALID_CREDENTIAL_RESOLUTION_SCHEMA_ID,
    RESOURCE_MANAGER_INVALID_CREDENTIAL_RESOLUTION_SCHEMA_VERSION,
    ResourceManagerCredentialFileStamp, ResourceManagerInvalidCredentialAction,
    ResourceManagerInvalidCredentialReconcileDisposition,
    ResourceManagerInvalidCredentialResolutionIntent,
    ResourceManagerInvalidCredentialTargetProjection, ResourceManagerResourceInfo,
    ResourceManagerScanScope,
};

use crate::manager::{
    ResourceManagerError, ResourceManagerErrorKind, directory_root_package, manager_error,
    package_name_for_directory, read_refreshed_resource_under_credential_lock,
    resource_allows_invalid_credential_delete, resource_allows_invalid_credential_overwrite,
    validate_explicit_credential_target,
};
use crate::{
    CredentialFileLock, ResourceCredentialPackage, existing_backup_path, metadata_is_link_like,
    package_archive_bytes, replace_package, write_and_verify,
};

pub const RESOURCE_INVALID_CREDENTIAL_RESOLUTION_CONFLICT_CODE: &str =
    "resource.invalid_credential_resolution_conflict";
pub const RESOURCE_INVALID_CREDENTIAL_RESOLUTION_PENDING_CODE: &str =
    "resource.invalid_credential_resolution_recovery_pending";
pub const RESOURCE_INVALID_CREDENTIAL_RESOLUTION_FROZEN_FAILED_CODE: &str =
    "resource.invalid_credential_resolution_frozen_failed";

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum ResourceManagerInvalidCredentialFileReconcileResult {
    ReplayFile,
    FinalizeDb {
        replacement_resource: Option<ResourceManagerResourceInfo>,
        applied_file_stamp: Option<ResourceManagerCredentialFileStamp>,
    },
    Conflict,
}

impl ResourceManagerInvalidCredentialFileReconcileResult {
    #[must_use]
    pub const fn disposition(&self) -> ResourceManagerInvalidCredentialReconcileDisposition {
        match self {
            Self::ReplayFile => ResourceManagerInvalidCredentialReconcileDisposition::FreezeFailed,
            Self::FinalizeDb { .. } => {
                ResourceManagerInvalidCredentialReconcileDisposition::FinalizeDb
            }
            Self::Conflict => ResourceManagerInvalidCredentialReconcileDisposition::Conflict,
        }
    }
}

pub fn build_invalid_credential_resolution_intent(
    resource: &ResourceManagerResourceInfo,
    current_scope: &ResourceManagerScanScope,
    action: ResourceManagerInvalidCredentialAction,
    token: String,
    now_unix_ms: u64,
) -> Result<ResourceManagerInvalidCredentialResolutionIntent, ResourceManagerError> {
    resource
        .validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
    current_scope
        .validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
    if now_unix_ms == 0
        || now_unix_ms < current_scope.activated_at_unix_ms
        || token.is_empty()
        || (action == ResourceManagerInvalidCredentialAction::Delete
            && !resource_allows_invalid_credential_delete(resource))
        || (action == ResourceManagerInvalidCredentialAction::ReplaceEmpty
            && !resource_allows_invalid_credential_overwrite(resource))
    {
        return Err(manager_error(
            ResourceManagerErrorKind::CredentialActionNotAllowed,
        ));
    }
    let target = validate_explicit_credential_target(resource)?;
    if existing_backup_path(&target)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialSourceChanged))?
        .is_some()
    {
        return Err(manager_error(
            ResourceManagerErrorKind::CredentialSourceChanged,
        ));
    }
    let old_file_stamp = strong_file_stamp(&target)?;
    if resource.credential_modified_at_unix_ms != old_file_stamp.modified_at_unix_ms
        || resource.credential_size_bytes != Some(old_file_stamp.size_bytes)
    {
        return Err(manager_error(
            ResourceManagerErrorKind::CredentialSourceChanged,
        ));
    }
    current_scope
        .generation
        .checked_add(1)
        .ok_or_else(|| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
    let target_projection = match action {
        ResourceManagerInvalidCredentialAction::Delete => {
            ResourceManagerInvalidCredentialTargetProjection::Delete {
                credential_absolute_path: resource.credential_absolute_path.clone(),
            }
        }
        ResourceManagerInvalidCredentialAction::ReplaceEmpty => {
            let package = replacement_package(resource, now_unix_ms);
            let archive_sha256 = package_sha256(&package)?;
            ResourceManagerInvalidCredentialTargetProjection::ReplaceEmpty {
                credential_absolute_path: resource.credential_absolute_path.clone(),
                resource_id: resource.resource_id,
                package_name: package.credential.display_name.clone(),
                credential_revision: package.credential.credential_revision,
                credential_updated_at_unix_ms: package.credential.updated_at_unix_ms,
                archive_sha256,
            }
        }
    };
    let intent = ResourceManagerInvalidCredentialResolutionIntent {
        schema_id: RESOURCE_MANAGER_INVALID_CREDENTIAL_RESOLUTION_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_MANAGER_INVALID_CREDENTIAL_RESOLUTION_SCHEMA_VERSION,
        token,
        entry_id: resource.entry_id.clone(),
        expected_generation: current_scope.generation,
        expected_record_revision: resource.record_revision,
        action,
        source_resource: resource.clone(),
        old_file_stamp,
        target: target_projection,
        source_scope: current_scope.clone(),
        prepared_at_unix_ms: now_unix_ms,
    };
    intent
        .validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    validate_frozen_replacement(&intent)?;
    Ok(intent)
}

pub fn invalid_credential_resolution_intent_sha256(
    intent: &ResourceManagerInvalidCredentialResolutionIntent,
) -> Result<String, ResourceManagerError> {
    intent
        .validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
    let payload = serde_json::to_vec(intent)
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    Ok(sha256_hex(&payload))
}

pub fn inspect_invalid_credential_resolution_file(
    intent: &ResourceManagerInvalidCredentialResolutionIntent,
) -> Result<ResourceManagerInvalidCredentialFileReconcileResult, ResourceManagerError> {
    intent
        .validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
    validate_frozen_replacement(intent)?;
    let target = PathBuf::from(&intent.source_resource.credential_absolute_path);
    if target != Path::new(intent.target.credential_absolute_path()) {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }

    let target_state = classify_target_file(intent, &target);
    if intent.action == ResourceManagerInvalidCredentialAction::ReplaceEmpty {
        let Ok(backup) = existing_backup_path(&target) else {
            return Ok(ResourceManagerInvalidCredentialFileReconcileResult::Conflict);
        };
        if let Some(backup) = backup {
            if !strong_file_stamp(&backup).is_ok_and(|stamp| stamp == intent.old_file_stamp) {
                return Ok(ResourceManagerInvalidCredentialFileReconcileResult::Conflict);
            }
            // An exact installed archive proves the file effect even if journal
            // removal was interrupted. Inspection must not remove that journal.
            return Ok(target_reconcile_result(intent, target_state, true));
        }
    }
    Ok(target_reconcile_result(intent, target_state, false))
}

pub fn apply_invalid_credential_resolution_file(
    intent: &ResourceManagerInvalidCredentialResolutionIntent,
) -> Result<ResourceManagerInvalidCredentialFileReconcileResult, ResourceManagerError> {
    let initial = inspect_invalid_credential_resolution_file(intent)?;
    if matches!(
        initial,
        ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb { .. }
    ) {
        return Ok(initial);
    }
    if initial == ResourceManagerInvalidCredentialFileReconcileResult::Conflict {
        return Err(manager_error(
            ResourceManagerErrorKind::CredentialSourceChanged,
        ));
    }
    let target = PathBuf::from(&intent.source_resource.credential_absolute_path);
    let _lock = CredentialFileLock::acquire(&target).map_err(|_| {
        manager_error(match intent.action {
            ResourceManagerInvalidCredentialAction::Delete => {
                ResourceManagerErrorKind::CredentialDeleteFailed
            }
            ResourceManagerInvalidCredentialAction::ReplaceEmpty => {
                ResourceManagerErrorKind::CredentialWriteFailed
            }
        })
    })?;

    if intent.action == ResourceManagerInvalidCredentialAction::ReplaceEmpty {
        if let Some(backup) = existing_backup_path(&target)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialSourceChanged))?
        {
            return apply_journaled_replacement(intent, &target, &backup);
        }
    }
    match target_reconcile_result(intent, classify_target_file(intent, &target), false) {
        ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb {
            replacement_resource,
            applied_file_stamp,
        } => {
            return Ok(
                ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb {
                    replacement_resource,
                    applied_file_stamp,
                },
            );
        }
        ResourceManagerInvalidCredentialFileReconcileResult::Conflict => {
            return Err(manager_error(
                ResourceManagerErrorKind::CredentialSourceChanged,
            ));
        }
        ResourceManagerInvalidCredentialFileReconcileResult::ReplayFile => {}
    }

    match intent.action {
        ResourceManagerInvalidCredentialAction::Delete => fs::remove_file(&target)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialDeleteFailed))?,
        ResourceManagerInvalidCredentialAction::ReplaceEmpty => {
            let package = replacement_package(&intent.source_resource, intent.prepared_at_unix_ms);
            replace_package(&target, &package)
                .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
        }
    }
    match inspect_invalid_credential_resolution_file(intent)? {
        result @ ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb { .. } => {
            Ok(result)
        }
        ResourceManagerInvalidCredentialFileReconcileResult::ReplayFile
        | ResourceManagerInvalidCredentialFileReconcileResult::Conflict => Err(manager_error(
            ResourceManagerErrorKind::ResultIntegrityFailure,
        )),
    }
}

fn apply_journaled_replacement(
    intent: &ResourceManagerInvalidCredentialResolutionIntent,
    target: &Path,
    backup: &Path,
) -> Result<ResourceManagerInvalidCredentialFileReconcileResult, ResourceManagerError> {
    if strong_file_stamp(backup)? != intent.old_file_stamp {
        return Err(manager_error(
            ResourceManagerErrorKind::CredentialSourceChanged,
        ));
    }
    match classify_target_file(intent, target) {
        TargetFileState::Missing => {}
        applied @ TargetFileState::Applied { .. } => {
            return Ok(target_reconcile_result(intent, applied, true));
        }
        TargetFileState::Old | TargetFileState::Other => {
            return Err(manager_error(
                ResourceManagerErrorKind::CredentialSourceChanged,
            ));
        }
    }
    // The old bytes already occupy the journal. Install only into a vacant
    // destination; the generic recovery helper could delete an unrelated file.
    let package = replacement_package(&intent.source_resource, intent.prepared_at_unix_ms);
    write_and_verify(target, &package)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?
        .persist_noclobber(target)
        .map_err(|failure| {
            manager_error(if failure.error.kind() == std::io::ErrorKind::AlreadyExists {
                ResourceManagerErrorKind::CredentialSourceChanged
            } else {
                ResourceManagerErrorKind::CredentialWriteFailed
            })
        })?;
    if matches!(
        inspect_invalid_credential_resolution_file(intent)?,
        ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb { .. }
    ) {
        if strong_file_stamp(backup).is_ok_and(|stamp| stamp == intent.old_file_stamp) {
            let _ = fs::remove_file(backup);
        }
        // Unlinking a journal updates the directory metadata used by the catalog.
        if let result @ ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb { .. } =
            inspect_invalid_credential_resolution_file(intent)?
        {
            return Ok(result);
        }
    }
    Err(manager_error(
        ResourceManagerErrorKind::CredentialSourceChanged,
    ))
}

fn target_reconcile_result(
    intent: &ResourceManagerInvalidCredentialResolutionIntent,
    target_state: TargetFileState,
    has_journal: bool,
) -> ResourceManagerInvalidCredentialFileReconcileResult {
    match target_state {
        TargetFileState::Old if !has_journal => {
            ResourceManagerInvalidCredentialFileReconcileResult::ReplayFile
        }
        TargetFileState::Missing if has_journal => {
            ResourceManagerInvalidCredentialFileReconcileResult::ReplayFile
        }
        TargetFileState::Missing
            if intent.action == ResourceManagerInvalidCredentialAction::Delete =>
        {
            ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb {
                replacement_resource: None,
                applied_file_stamp: None,
            }
        }
        TargetFileState::Applied {
            replacement_resource,
            applied_file_stamp,
        } if intent.action == ResourceManagerInvalidCredentialAction::ReplaceEmpty => {
            ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb {
                replacement_resource: Some(replacement_resource),
                applied_file_stamp: Some(applied_file_stamp),
            }
        }
        TargetFileState::Old
        | TargetFileState::Missing
        | TargetFileState::Applied { .. }
        | TargetFileState::Other => {
            ResourceManagerInvalidCredentialFileReconcileResult::Conflict
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum TargetFileState {
    Old,
    Missing,
    Applied {
        replacement_resource: ResourceManagerResourceInfo,
        applied_file_stamp: ResourceManagerCredentialFileStamp,
    },
    Other,
}

fn classify_target_file(
    intent: &ResourceManagerInvalidCredentialResolutionIntent,
    target: &Path,
) -> TargetFileState {
    match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.is_file() && !metadata_is_link_like(&metadata) => {}
        Ok(_) => return TargetFileState::Other,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return TargetFileState::Missing;
        }
        Err(_) => return TargetFileState::Other,
    }
    let stamp = match strong_file_stamp(target) {
        Ok(stamp) => stamp,
        Err(_) => return TargetFileState::Other,
    };
    if stamp == intent.old_file_stamp {
        return TargetFileState::Old;
    }
    let ResourceManagerInvalidCredentialTargetProjection::ReplaceEmpty { archive_sha256, .. } =
        &intent.target
    else {
        return TargetFileState::Other;
    };
    if stamp.sha256 != *archive_sha256 {
        return TargetFileState::Other;
    }
    let replacement = match read_refreshed_resource_under_credential_lock(
        &intent.source_resource,
        target,
        intent.prepared_at_unix_ms,
    ) {
        Ok(resource) => resource,
        Err(_) => return TargetFileState::Other,
    };
    if replacement_matches_target(intent, &replacement, &stamp) {
        TargetFileState::Applied {
            replacement_resource: replacement,
            applied_file_stamp: stamp,
        }
    } else {
        TargetFileState::Other
    }
}

fn strong_file_stamp(
    path: &Path,
) -> Result<ResourceManagerCredentialFileStamp, ResourceManagerError> {
    let before = fs::symlink_metadata(path)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialSourceChanged))?;
    if !before.is_file() || metadata_is_link_like(&before) || before.len() == 0 {
        return Err(manager_error(
            ResourceManagerErrorKind::CredentialSourceChanged,
        ));
    }
    let bytes = fs::read(path)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialSourceChanged))?;
    let after = fs::symlink_metadata(path)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialSourceChanged))?;
    let before_modified = modified_at_unix_ms(&before);
    if !after.is_file()
        || metadata_is_link_like(&after)
        || before.len() != after.len()
        || before_modified != modified_at_unix_ms(&after)
        || bytes.len() as u64 != after.len()
    {
        return Err(manager_error(
            ResourceManagerErrorKind::CredentialSourceChanged,
        ));
    }
    Ok(ResourceManagerCredentialFileStamp {
        modified_at_unix_ms: before_modified,
        size_bytes: after.len(),
        sha256: sha256_hex(&bytes),
    })
}

fn modified_at_unix_ms(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

fn replacement_package(
    resource: &ResourceManagerResourceInfo,
    now_unix_ms: u64,
) -> ResourceCredentialPackage {
    directory_root_package(
        resource.resource_id,
        package_name_for_directory(Path::new(&resource.absolute_folder_path)),
        now_unix_ms,
    )
}

fn package_sha256(package: &ResourceCredentialPackage) -> Result<String, ResourceManagerError> {
    package_archive_bytes(package)
        .map(|bytes| sha256_hex(&bytes))
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))
}

fn validate_frozen_replacement(
    intent: &ResourceManagerInvalidCredentialResolutionIntent,
) -> Result<(), ResourceManagerError> {
    if let ResourceManagerInvalidCredentialTargetProjection::ReplaceEmpty {
        resource_id,
        package_name,
        credential_revision,
        credential_updated_at_unix_ms,
        archive_sha256,
        ..
    } = &intent.target
    {
        let package = replacement_package(&intent.source_resource, intent.prepared_at_unix_ms);
        if package.credential.resource_id != *resource_id
            || package.credential.display_name != *package_name
            || package.credential.credential_revision != *credential_revision
            || package.credential.updated_at_unix_ms != *credential_updated_at_unix_ms
            || package_sha256(&package)? != *archive_sha256
        {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }
    }
    Ok(())
}

fn replacement_matches_target(
    intent: &ResourceManagerInvalidCredentialResolutionIntent,
    replacement: &ResourceManagerResourceInfo,
    stamp: &ResourceManagerCredentialFileStamp,
) -> bool {
    let ResourceManagerInvalidCredentialTargetProjection::ReplaceEmpty {
        credential_absolute_path,
        resource_id,
        package_name,
        credential_revision,
        credential_updated_at_unix_ms,
        archive_sha256,
    } = &intent.target
    else {
        return false;
    };
    replacement.entry_id == intent.entry_id
        && replacement.resource_id == *resource_id
        && replacement.record_revision == intent.expected_record_revision.saturating_add(1)
        && replacement.package_name == *package_name
        && replacement.credential_absolute_path == *credential_absolute_path
        && replacement.credential_revision == *credential_revision
        && replacement.credential_updated_at_unix_ms == *credential_updated_at_unix_ms
        && replacement.credential_modified_at_unix_ms == stamp.modified_at_unix_ms
        && replacement.credential_size_bytes == Some(stamp.size_bytes)
        && stamp.sha256 == *archive_sha256
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

trait InvalidCredentialTargetPath {
    fn credential_absolute_path(&self) -> &str;
}

impl InvalidCredentialTargetPath for ResourceManagerInvalidCredentialTargetProjection {
    fn credential_absolute_path(&self) -> &str {
        match self {
            Self::Delete {
                credential_absolute_path,
            }
            | Self::ReplaceEmpty {
                credential_absolute_path,
                ..
            } => credential_absolute_path,
        }
    }
}
