//! First-binding expectations are not fabricated source objects. Only the
//! authenticated original Enqueue reply can freeze an actual Host descriptor.
use serde::{Deserialize, Serialize};
use yichen_contracts::{ComponentUserDataDownloadOperation, TransferEnqueueRequest, TransferObjectRef, TransferResourceRequest};
use yichen_transfer::core::CoreError;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum PublishedSourceExpectation {
    File { entry_ref: String, expected_revision: String, total_bytes: u64 },
    UserData { component_id: String, instance_id: String, client_session_id: String,
        relative_path: String, operation: ComponentUserDataDownloadOperation, operation_id: String },
}

impl PublishedSourceExpectation {
    pub(super) fn validate(&self) -> Result<(), CoreError> {
        match self {
            Self::File { entry_ref, expected_revision, total_bytes } => {
                // Reuse the actual public file contract rather than a second
                // naming or revision grammar. The choice here is native-only.
                yichen_contracts::WorkspaceTransferDownloadRequest { workspace_id: "source".into(),
                    entry_ref: entry_ref.clone(), expected_revision: expected_revision.clone(),
                    expected_total_bytes: *total_bytes, destination_item_ref: "choice".into(),
                    destination_choice: None, name: "file".into(), operation_id: "operation".into() }
                    .validate().map_err(|_| CoreError::InvalidContract)
            }
            Self::UserData { component_id, instance_id, client_session_id, relative_path, operation, operation_id } => {
                for instance in [instance_id, client_session_id, operation_id] {
                    yichen_contracts::SystemFilePickerComponentScope { component_id: component_id.clone(),
                        instance_id: instance.clone() }.validate().map_err(|_| CoreError::InvalidContract)?;
                }
                yichen_contracts::validate_component_user_data_transfer_path(relative_path,
                    *operation == ComponentUserDataDownloadOperation::List).map_err(|_| CoreError::InvalidContract)
            }
        }
    }

    pub(super) fn max_bytes(&self) -> u64 {
        match self { Self::File { total_bytes, .. } => *total_bytes,
            Self::UserData { operation, .. } => operation.max_bytes() }
    }

    pub(super) fn matches_request(&self, request: &TransferEnqueueRequest) -> bool {
        match (self, &request.resource) {
            (Self::File { entry_ref: expected_entry, expected_revision: expected_version, .. },
                TransferResourceRequest::FileDownload { entry_ref, expected_revision, .. }) =>
                entry_ref == expected_entry && expected_revision == expected_version,
            (Self::UserData { component_id: component, instance_id: instance, client_session_id: session,
                relative_path: path, operation: kind, operation_id },
                TransferResourceRequest::ComponentUserDataDownload { component_id, instance_id, client_session_id,
                    relative_path, operation, .. }) => component == component_id && instance == instance_id
                    && session == client_session_id && path == relative_path && kind == operation
                    && operation_id == &request.operation_id,
            _ => false,
        }
    }

    pub(super) fn matches_source(&self, source: &TransferObjectRef, total_bytes: u64,
        expected_sha256: Option<&str>) -> bool {
        if source.validate().is_err() { return false; }
        match self {
            Self::File { entry_ref, expected_revision, total_bytes: expected_total } =>
                source.domain == "system.local_file_manager" && &source.object_id == entry_ref
                    && &source.version == expected_revision && total_bytes == *expected_total
                    && expected_sha256.is_none(),
            Self::UserData { operation, .. } => source.domain == yichen_contracts::COMPONENT_USER_DATA_TRANSFER_DOMAIN
                && total_bytes <= operation.max_bytes() && expected_sha256 == Some(source.version.as_str())
                && source.version.len() == 64 && source.version.bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        }
    }

    pub(super) fn matches_userdata_purpose(&self, component_id: &str, relative_path: &str,
        operation: ComponentUserDataDownloadOperation) -> bool {
        matches!(self, Self::UserData { component_id: component, relative_path: path, operation: kind, .. }
            if component == component_id && path == relative_path && *kind == operation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_file_binding_uses_the_real_host_generation_and_exact_published_object() {
        let expected = PublishedSourceExpectation::File { entry_ref: "a".repeat(64),
            expected_revision: "real-revision".into(), total_bytes: 0 };
        expected.validate().unwrap();
        let mut source = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "a".repeat(64),
            version: "real-revision".into(), binding_generation: 19 };
        assert!(expected.matches_source(&source, 0, None));
        source.binding_generation = 0;
        assert!(!expected.matches_source(&source, 0, None));
        source.binding_generation = 19; source.version = "other-revision".into();
        assert!(!expected.matches_source(&source, 0, None));
        source.version = "real-revision".into(); source.object_id = "b".repeat(64);
        assert!(!expected.matches_source(&source, 0, None));
        source.object_id = "a".repeat(64); source.domain = "pixel.appearance".into();
        assert!(!expected.matches_source(&source, 0, None));
    }
}
