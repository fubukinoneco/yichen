use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_INFORMATION_PACKAGE_CONTRACT_VERSION, ResourceInformationDataPolicy,
    ResourceInformationPackageDraft, ResourceInformationPackageFile,
    ResourceInformationPackageKind, ResourceInformationPackageUploadDraft,
    ResourceInformationTargetDecisionActor, ResourceInformationTargetHint,
    ResourceInformationTargetMatch, ResourceInformationTargetMatchStatus,
};

#[derive(Default)]
pub struct ResourceInformationPackageBuilder;

impl ResourceInformationPackageBuilder {
    pub fn associated_info_package(
        &self,
        package_id: String,
        target_hint: ResourceInformationTargetHint,
        files: Vec<ResourceInformationPackageFile>,
    ) -> Result<ResourceInformationPackageDraft, ResourceInformationPackageError> {
        build_package(
            package_id,
            ResourceInformationPackageKind::ResourceAssociatedInfo,
            target_hint,
            files,
        )
    }

    pub fn index_data_package(
        &self,
        package_id: String,
        target_hint: ResourceInformationTargetHint,
        files: Vec<ResourceInformationPackageFile>,
    ) -> Result<ResourceInformationPackageDraft, ResourceInformationPackageError> {
        build_package(
            package_id,
            ResourceInformationPackageKind::ResourceIndexData,
            target_hint,
            files,
        )
    }

    pub fn matched_target(
        &self,
        draft: &ResourceInformationPackageDraft,
        local_resource_id: u64,
        local_credential_revision: u64,
        decided_by: ResourceInformationTargetDecisionActor,
        decided_at_unix_ms: u64,
    ) -> Result<ResourceInformationTargetMatch, ResourceInformationPackageError> {
        draft
            .validate()
            .map_err(|_| ResourceInformationPackageError::InvalidPackage)?;
        let target = ResourceInformationTargetMatch {
            package_id: draft.package_id.clone(),
            target_hint: draft.target_hint.clone(),
            status: ResourceInformationTargetMatchStatus::Matched,
            local_resource_id: Some(local_resource_id),
            local_credential_revision: Some(local_credential_revision),
            retained_without_target: false,
            decided_by,
            decided_at_unix_ms,
        };
        target
            .validate()
            .map_err(|_| ResourceInformationPackageError::InvalidTargetMatch)?;
        Ok(target)
    }

    pub fn retain_without_target(
        &self,
        draft: &ResourceInformationPackageDraft,
        decided_by: ResourceInformationTargetDecisionActor,
        decided_at_unix_ms: u64,
    ) -> Result<ResourceInformationTargetMatch, ResourceInformationPackageError> {
        draft
            .validate()
            .map_err(|_| ResourceInformationPackageError::InvalidPackage)?;
        let target = ResourceInformationTargetMatch {
            package_id: draft.package_id.clone(),
            target_hint: draft.target_hint.clone(),
            status: ResourceInformationTargetMatchStatus::NoLocalTarget,
            local_resource_id: None,
            local_credential_revision: None,
            retained_without_target: true,
            decided_by,
            decided_at_unix_ms,
        };
        target
            .validate()
            .map_err(|_| ResourceInformationPackageError::InvalidTargetMatch)?;
        Ok(target)
    }

    pub fn upload_draft(
        &self,
        draft: &ResourceInformationPackageDraft,
        repository_id: String,
        zip_sha256: String,
        zip_size_bytes: u64,
    ) -> Result<ResourceInformationPackageUploadDraft, ResourceInformationPackageError> {
        draft
            .validate()
            .map_err(|_| ResourceInformationPackageError::InvalidPackage)?;
        let upload = ResourceInformationPackageUploadDraft {
            contract_version: RESOURCE_INFORMATION_PACKAGE_CONTRACT_VERSION,
            package_id: draft.package_id.clone(),
            repository_id,
            package_kind: draft.package_kind,
            zip_sha256,
            zip_size_bytes,
            requires_llm_review: true,
            requires_user_confirmation: true,
        };
        upload
            .validate()
            .map_err(|_| ResourceInformationPackageError::InvalidPackage)?;
        Ok(upload)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceInformationPackageError {
    InvalidPackage,
    InvalidTargetMatch,
    SerializationFailed,
}

fn build_package(
    package_id: String,
    package_kind: ResourceInformationPackageKind,
    target_hint: ResourceInformationTargetHint,
    files: Vec<ResourceInformationPackageFile>,
) -> Result<ResourceInformationPackageDraft, ResourceInformationPackageError> {
    let sorted = sorted_files(files);
    let content_hash = hash_json(&json!({
        "package_id": package_id,
        "package_kind": package_kind,
        "target_hint": target_hint,
        "files": sorted,
    }))?;
    let draft = ResourceInformationPackageDraft {
        contract_version: RESOURCE_INFORMATION_PACKAGE_CONTRACT_VERSION,
        package_id,
        package_kind,
        target_hint,
        data_policy: ResourceInformationDataPolicy::shareable_information_only(),
        files: sorted,
        content_hash,
    };
    draft
        .validate()
        .map_err(|_| ResourceInformationPackageError::InvalidPackage)?;
    Ok(draft)
}

fn sorted_files(
    mut files: Vec<ResourceInformationPackageFile>,
) -> Vec<ResourceInformationPackageFile> {
    files.sort_by(|left, right| left.path.cmp(&right.path));
    files
}

fn hash_json(value: &serde_json::Value) -> Result<String, ResourceInformationPackageError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| ResourceInformationPackageError::SerializationFailed)?;
    let digest = Sha256::digest(&bytes);
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{ResourceBoundaryKind, ResourceInformationTargetDecisionActor};

    fn target_hint() -> ResourceInformationTargetHint {
        ResourceInformationTargetHint {
            display_name: "Shared Book Notes".to_owned(),
            resource_kind: ResourceBoundaryKind::SingleFile,
            primary_entry_name: Some("book.txt".to_owned()),
            aliases: vec!["book-notes".to_owned()],
        }
    }

    fn package_file() -> ResourceInformationPackageFile {
        ResourceInformationPackageFile {
            path: "items/notes.md".to_owned(),
            relation_type: "resource.commentary".to_owned(),
            media_type: "text/markdown".to_owned(),
            display_name: "Commentary".to_owned(),
            content: "# Notes\n".to_owned(),
        }
    }

    #[test]
    fn associated_info_package_is_shareable_information_only() {
        let builder = ResourceInformationPackageBuilder;
        let draft = builder
            .associated_info_package(
                "resource_info.book_notes.0_1_0".to_owned(),
                target_hint(),
                vec![package_file()],
            )
            .expect("resource information package");

        assert_eq!(
            draft.package_kind,
            ResourceInformationPackageKind::ResourceAssociatedInfo
        );
        assert!(!draft.data_policy.contains_original_resource);
        assert!(!draft.data_policy.contains_executable_code);
        assert!(draft.files[0].path.starts_with("items/"));
    }

    #[test]
    fn missing_local_target_is_retained_for_later_llm_guided_install() {
        let builder = ResourceInformationPackageBuilder;
        let draft = builder
            .index_data_package(
                "resource_info.book_index.0_1_0".to_owned(),
                target_hint(),
                vec![ResourceInformationPackageFile {
                    relation_type: "xingshi.index_output".to_owned(),
                    media_type: "application/json".to_owned(),
                    content: "{}".to_owned(),
                    ..package_file()
                }],
            )
            .expect("resource index package");
        let retained = builder
            .retain_without_target(&draft, ResourceInformationTargetDecisionActor::Llm, 1)
            .expect("retained target state");

        assert_eq!(
            retained.status,
            ResourceInformationTargetMatchStatus::NoLocalTarget
        );
        assert!(retained.retained_without_target);
        assert!(retained.local_resource_id.is_none());
    }

    #[test]
    fn uploads_still_require_llm_review_and_user_confirmation() {
        let builder = ResourceInformationPackageBuilder;
        let draft = builder
            .associated_info_package(
                "resource_info.book_notes.0_1_0".to_owned(),
                target_hint(),
                vec![package_file()],
            )
            .expect("resource information package");
        let upload = builder
            .upload_draft(&draft, "official.default".to_owned(), "b".repeat(64), 10)
            .expect("upload draft");

        assert!(upload.requires_llm_review);
        assert!(upload.requires_user_confirmation);
    }
}
