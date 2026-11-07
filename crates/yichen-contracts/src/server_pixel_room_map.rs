use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, ServerPixelRoomPublishedSource, SERVER_PIXEL_ROOM_WORLD_FRAGMENT_MAX_BYTES,
    SERVER_PIXEL_ROOM_WORLD_MAX_BYTES, SERVER_PIXEL_ROOM_WORLD_MAX_PARTS};

/// Assertions about an authenticated source, never a replacement for its authorization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerPixelRoomMapWriteBinding {
    pub schema_version: u16,
    pub source_epoch: String,
    pub published_workspace_id: String,
    pub member_id: String,
    pub published_source: ServerPixelRoomPublishedSource,
}

impl ServerPixelRoomMapWriteBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != 1 { return Err(invalid_binding()); }
        validate_epoch(&self.source_epoch)?;
        for value in [&self.published_workspace_id, &self.member_id,
            &self.published_source.personal_workspace_id, &self.published_source.owner_member_id] {
            validate_hex(value, 32)?;
        }
        validate_hex(&self.published_source.owner_person_id, 64)?;
        if let Some(actor) = &self.published_source.framework_actor_id { validate_hex(actor, 32)?; }
        Ok(())
    }
}

/// The native reader supplies this public snapshot; it contains no card, credential or signing key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspacePixelRoomMapBinding {
    pub schema_version: u16,
    pub native_epoch: String,
    pub owner_person_id: String,
    pub personal_workspace_id: String,
    pub device_id: String,
    pub connection_sha256: String,
    pub publication: ServerPixelRoomMapWriteBinding,
}

impl WorkspacePixelRoomMapBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != 1 { return Err(invalid_binding()); }
        validate_epoch(&self.native_epoch)?;
        validate_hex(&self.owner_person_id, 64)?;
        validate_hex(&self.personal_workspace_id, 32)?;
        validate_hex(&self.device_id, 32)?;
        validate_hex(&self.connection_sha256, 64)?;
        self.publication.validate()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspacePixelRoomMapBindingReadRequest { pub workspace_id: String }

impl WorkspacePixelRoomMapBindingReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> { validate_hex(&self.workspace_id, 32) }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspacePixelRoomMapWriteRequest {
    pub binding: WorkspacePixelRoomMapBinding,
    pub part: ServerPixelRoomMapWritePart,
}

impl WorkspacePixelRoomMapWriteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.binding.validate()?;
        self.part.validate()?;
        if self.part.expected_binding.as_ref() != Some(&self.binding.publication) { return Err(invalid_binding()); }
        Ok(())
    }
}

/// The authenticated publication supplies authority. Optional expectations can only narrow it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerPixelRoomMapWritePart {
    pub mutation_id: String,
    pub upload_id: String,
    pub map_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub part_index: u16,
    pub part_count: u16,
    pub total_byte_length: usize,
    pub fragment: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub expected_binding: Option<ServerPixelRoomMapWriteBinding>,
}

impl ServerPixelRoomMapWritePart {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_intent(&self.mutation_id, &self.upload_id)?;
        if let Some(binding) = &self.expected_binding { binding.validate()?; }
        if self.map_id.trim().is_empty() || self.map_id.chars().count() > 128
            || self.map_id.chars().any(char::is_control) {
            return Err(ContractValidationError::new("map_id", "must be a bounded visible map identifier"));
        }
        if self.part_count == 0 || self.part_count > SERVER_PIXEL_ROOM_WORLD_MAX_PARTS
            || self.part_index >= self.part_count {
            return Err(ContractValidationError::new("part_index", "must fit the ordered upload"));
        }
        if self.total_byte_length == 0 || self.total_byte_length > SERVER_PIXEL_ROOM_WORLD_MAX_BYTES
            || self.fragment.is_empty() || self.fragment.len() > SERVER_PIXEL_ROOM_WORLD_FRAGMENT_MAX_BYTES {
            return Err(ContractValidationError::new("fragment", "must fit the original world transfer bounds"));
        }
        Ok(())
    }
}

fn invalid_binding() -> ContractValidationError {
    ContractValidationError::new("pixel_room.binding", "must identify the original authenticated map source")
}
fn validate_hex(value: &str, length: usize) -> Result<(), ContractValidationError> {
    if value.len() != length || !value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()) {
        return Err(invalid_binding());
    }
    Ok(())
}
fn validate_epoch(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.len() > 128 || !value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte)) {
        return Err(invalid_binding());
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerPixelRoomMapUploadAbort {
    pub mutation_id: String,
    pub upload_id: String,
}

impl ServerPixelRoomMapUploadAbort {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_intent(&self.mutation_id, &self.upload_id)
    }
}

fn validate_intent(mutation: &str, upload: &str) -> Result<(), ContractValidationError> {
    for (field, value) in [("mutation_id", mutation), ("upload_id", upload)] {
        if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()) {
            return Err(ContractValidationError::new(field, "must be 32 lowercase hexadecimal characters"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part() -> ServerPixelRoomMapWritePart {
        ServerPixelRoomMapWritePart { mutation_id: "1".repeat(32), upload_id: "2".repeat(32),
            map_id: "member-room".into(), expected_revision: 7, part_index: 0, part_count: 1,
            total_byte_length: 2, fragment: "{}".into(), expected_binding: None }
    }

    fn binding() -> WorkspacePixelRoomMapBinding {
        WorkspacePixelRoomMapBinding { schema_version: 1, native_epoch: "native-session-1".into(),
            owner_person_id: "a".repeat(64), personal_workspace_id: "b".repeat(32), device_id: "c".repeat(32),
            connection_sha256: "d".repeat(64), publication: ServerPixelRoomMapWriteBinding {
                schema_version: 1, source_epoch: "source-session-1".into(), published_workspace_id: "e".repeat(32),
                member_id: "f".repeat(32), published_source: ServerPixelRoomPublishedSource {
                    owner_person_id: "1".repeat(64), personal_workspace_id: "2".repeat(32),
                    owner_member_id: "3".repeat(32), framework_actor_id: None } } }
    }

    #[test]
    fn guarded_desktop_parts_require_exact_publication_and_keep_legacy_parts_compatible() {
        let legacy = serde_json::to_value(part()).unwrap();
        assert!(legacy.get("expected_binding").is_none());
        let mut request = WorkspacePixelRoomMapWriteRequest { binding: binding(), part: part() };
        assert!(request.validate().is_err());
        request.part.expected_binding = Some(request.binding.publication.clone());
        assert!(request.validate().is_ok());
        request.part.expected_binding.as_mut().unwrap().member_id = "4".repeat(32);
        assert!(request.validate().is_err());
        for field in ["role", "credential", "member_card", "native_core"] {
            let mut forged = serde_json::to_value(binding()).unwrap();
            forged[field] = serde_json::json!("not authority");
            assert!(serde_json::from_value::<WorkspacePixelRoomMapBinding>(forged).is_err());
        }
        let mut unsupported = binding(); unsupported.publication.schema_version = 2;
        assert!(unsupported.validate().is_err());
        unsupported = binding(); unsupported.native_epoch = String::new();
        assert!(unsupported.validate().is_err());
    }

    #[test]
    fn map_fragment_keeps_original_utf8_and_order_bounds() {
        let mut part = part();
        part.fragment = "界".repeat(SERVER_PIXEL_ROOM_WORLD_FRAGMENT_MAX_BYTES / 3);
        part.total_byte_length = part.fragment.len();
        assert!(part.validate().is_ok());
        part.fragment.push('界');
        assert!(part.validate().is_err());
        part.fragment = "{}".into();
        part.total_byte_length = SERVER_PIXEL_ROOM_WORLD_MAX_BYTES + 1;
        assert!(part.validate().is_err());
        part.total_byte_length = 2;
        part.part_index = part.part_count;
        assert!(part.validate().is_err());
    }

    #[test]
    fn map_arguments_never_accept_actor_role_or_source_claims() {
        let original = serde_json::to_value(part()).unwrap();
        for field in ["actor_id", "member_id", "workspace_id", "native_core", "role", "mode"] {
            let mut value = original.clone();
            value.as_object_mut().unwrap().insert(field.into(), serde_json::json!("forged"));
            assert!(serde_json::from_value::<ServerPixelRoomMapWritePart>(value).is_err());
        }
        let mut abort = ServerPixelRoomMapUploadAbort { mutation_id: "a".repeat(32), upload_id: "b".repeat(32) };
        assert!(abort.validate().is_ok());
        abort.upload_id = "B".repeat(32);
        assert!(abort.validate().is_err());
        assert!(serde_json::from_value::<ServerPixelRoomMapUploadAbort>(serde_json::json!({
            "mutation_id": "a".repeat(32), "upload_id": "b".repeat(32), "member_id": "c".repeat(32)
        })).is_err());
    }
}
