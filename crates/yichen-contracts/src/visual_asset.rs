use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const VISUAL_ASSET_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const VISUAL_ASSET_DIRECTORY_MAX_FILES: u16 = 32;
pub const VISUAL_ASSET_DIRECTORY_MAX_ENTRIES: usize = 4_096;
pub const VISUAL_ASSET_DIRECTORY_MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
pub const VISUAL_ASSET_IMPORT_COMMAND: &str = "visual_asset.import";
pub const VISUAL_ASSET_IMPORT_DIRECTORY_COMMAND: &str = "visual_asset.import_directory";
pub const VISUAL_ASSET_DELETE_COMMAND: &str = "visual_asset.delete";
pub const VISUAL_ASSET_DELETE_OWNER_COMMAND: &str = "visual_asset.delete_owner";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum VisualAssetOwnerKind {
    Global,
    Instance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct VisualAssetAvatarCrop {
    pub source_width: u32,
    pub source_height: u32,
    pub x: u32,
    pub y: u32,
    pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct VisualAssetImportRequest {
    pub owner_kind: VisualAssetOwnerKind,
    pub owner_id: String,
    pub item_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub avatar_crop: Option<VisualAssetAvatarCrop>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct VisualAssetImportDirectoryRequest {
    pub owner_kind: VisualAssetOwnerKind,
    pub owner_id: String,
    pub item_ref: String,
    pub max_assets: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct VisualAssetDeleteRequest {
    pub owner_kind: VisualAssetOwnerKind,
    pub owner_id: String,
    pub asset_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct VisualAssetDeleteOwnerRequest {
    pub owner_kind: VisualAssetOwnerKind,
    pub owner_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct VisualAssetDescriptor {
    pub asset_id: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct VisualAssetImportDirectoryResult {
    pub assets: Vec<VisualAssetDescriptor>,
    pub direct_children_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct VisualAssetDeleteResult {
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct VisualAssetDeleteOwnerResult {
    pub deleted_count: u32,
}

impl VisualAssetAvatarCrop {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.source_width == 0
            || self.source_height == 0
            || self.size == 0
            || !self
                .x
                .checked_add(self.size)
                .is_some_and(|right| right <= self.source_width)
            || !self
                .y
                .checked_add(self.size)
                .is_some_and(|bottom| bottom <= self.source_height)
        {
            return Err(ContractValidationError::new(
                "avatar_crop",
                "must be a nonempty square inside the oriented source image",
            ));
        }
        Ok(())
    }
}

impl VisualAssetImportRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_owner_id(&self.owner_id)?;
        validate_item_ref(&self.item_ref)?;
        if let Some(crop) = &self.avatar_crop {
            if self.owner_kind != VisualAssetOwnerKind::Global
                || !self
                    .owner_id
                    .strip_prefix("profile.avatar:")
                    .is_some_and(|person_id| !person_id.is_empty())
            {
                return Err(ContractValidationError::new(
                    "avatar_crop",
                    "must target a global profile avatar owner",
                ));
            }
            crop.validate()?;
        }
        Ok(())
    }
}

impl VisualAssetImportDirectoryRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_owner_id(&self.owner_id)?;
        validate_item_ref(&self.item_ref)?;
        if self.max_assets == 0 || self.max_assets > VISUAL_ASSET_DIRECTORY_MAX_FILES {
            return Err(ContractValidationError::new(
                "max_assets",
                "must fit the visual asset directory import limit",
            ));
        }
        Ok(())
    }
}

impl VisualAssetDeleteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_owner_id(&self.owner_id)?;
        validate_asset_id(&self.asset_id)
    }
}

impl VisualAssetDeleteOwnerRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_owner_id(&self.owner_id)
    }
}

impl VisualAssetDescriptor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_asset_id(&self.asset_id)?;
        if !matches!(
            self.mime_type.as_str(),
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        ) {
            return Err(ContractValidationError::new(
                "mime_type",
                "must be a supported image MIME type",
            ));
        }
        if self.size_bytes == 0 || self.size_bytes > VISUAL_ASSET_MAX_BYTES {
            return Err(ContractValidationError::new(
                "size_bytes",
                "must fit the visual asset size limit",
            ));
        }
        if self.display_name.trim().is_empty()
            || self.display_name.len() > 255
            || self.display_name.chars().any(char::is_control)
        {
            return Err(ContractValidationError::new(
                "display_name",
                "must be a short printable name",
            ));
        }
        Ok(())
    }
}

impl VisualAssetImportDirectoryResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if !self.direct_children_only
            || self.assets.is_empty()
            || self.assets.len() > usize::from(VISUAL_ASSET_DIRECTORY_MAX_FILES)
        {
            return Err(ContractValidationError::new(
                "assets",
                "must contain a bounded direct-child image import",
            ));
        }
        for asset in &self.assets {
            asset.validate()?;
        }
        Ok(())
    }
}

fn validate_owner_id(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 320
        || !value.is_ascii()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        return Err(ContractValidationError::new(
            "owner_id",
            "must be an opaque ASCII owner identifier",
        ));
    }
    Ok(())
}

fn validate_item_ref(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
        || value.contains(['/', '\\'])
    {
        return Err(ContractValidationError::new(
            "item_ref",
            "must be an opaque file reference",
        ));
    }
    Ok(())
}

fn validate_asset_id(value: &str) -> Result<(), ContractValidationError> {
    let Some(suffix) = value.strip_prefix("visual-") else {
        return Err(ContractValidationError::new(
            "asset_id",
            "must be a visual asset identifier",
        ));
    };
    if suffix.len() != 32
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContractValidationError::new(
            "asset_id",
            "must contain 32 hexadecimal characters",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_request_rejects_paths_and_accepts_opaque_references() {
        let valid = VisualAssetImportRequest {
            owner_kind: VisualAssetOwnerKind::Instance,
            owner_id: "0123456789abcdef.component:journal-01".to_owned(),
            item_ref: "selected-file-01".to_owned(),
            avatar_crop: None,
        };
        assert!(valid.validate().is_ok());
        assert!(
            VisualAssetImportRequest {
                item_ref: "C:\\private\\photo.png".to_owned(),
                ..valid
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn avatar_crop_is_optional_and_uses_a_strict_integer_rectangle() {
        let wire = serde_json::json!({
            "owner_kind": "global",
            "owner_id": "profile.avatar:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "item_ref": "selected-file-01"
        });
        let mut request: VisualAssetImportRequest =
            serde_json::from_value(wire.clone()).expect("existing request");
        assert_eq!(request.avatar_crop, None);
        assert_eq!(serde_json::to_value(&request).expect("wire"), wire);

        let crop = VisualAssetAvatarCrop {
            source_width: 1200,
            source_height: 800,
            x: 400,
            y: 0,
            size: 800,
        };
        request.avatar_crop = Some(crop);
        assert!(request.validate().is_ok());
        assert_eq!(
            serde_json::from_value::<VisualAssetImportRequest>(
                serde_json::to_value(&request).expect("cropped wire")
            )
            .expect("cropped request"),
            request
        );
        let valid_crop = serde_json::to_value(crop).expect("crop wire");
        for invalid in [
            serde_json::json!(-1),
            serde_json::json!(0.5),
            serde_json::json!(4_294_967_296_u64),
            serde_json::json!("400"),
        ] {
            let mut wire = valid_crop.clone();
            wire["x"] = invalid;
            assert!(serde_json::from_value::<VisualAssetAvatarCrop>(wire).is_err());
        }
        let mut extra_field = valid_crop;
        extra_field["path"] = serde_json::json!("private.png");
        assert!(serde_json::from_value::<VisualAssetAvatarCrop>(extra_field).is_err());
    }

    #[test]
    fn avatar_crop_rejects_empty_outside_overflowing_and_non_avatar_requests() {
        let crop = VisualAssetAvatarCrop {
            source_width: 12,
            source_height: 8,
            x: 4,
            y: 0,
            size: 8,
        };
        assert!(crop.validate().is_ok());
        for invalid in [
            VisualAssetAvatarCrop { size: 0, ..crop },
            VisualAssetAvatarCrop { x: 5, ..crop },
            VisualAssetAvatarCrop { y: 1, ..crop },
            VisualAssetAvatarCrop {
                x: u32::MAX,
                ..crop
            },
            VisualAssetAvatarCrop {
                y: u32::MAX,
                ..crop
            },
            VisualAssetAvatarCrop {
                source_width: 0,
                ..crop
            },
            VisualAssetAvatarCrop {
                source_height: 0,
                ..crop
            },
        ] {
            assert!(invalid.validate().is_err());
        }
        for (owner_kind, owner_id) in [
            (VisualAssetOwnerKind::Global, "desktop"),
            (VisualAssetOwnerKind::Global, "profile.avatar:"),
            (VisualAssetOwnerKind::Instance, "profile.avatar:person"),
        ] {
            let request = VisualAssetImportRequest {
                owner_kind,
                owner_id: owner_id.to_owned(),
                item_ref: "selected-file-01".to_owned(),
                avatar_crop: Some(crop),
            };
            assert!(request.validate().is_err());
        }
    }

    #[test]
    fn asset_identifier_shape_is_strict() {
        assert!(validate_asset_id("visual-0123456789abcdef0123456789abcdef").is_ok());
        assert!(validate_asset_id("visual-0123456789ABCDEF0123456789ABCDEF").is_err());
        assert!(validate_asset_id("visual-../../private").is_err());
    }

    #[test]
    fn directory_import_is_bounded_and_uses_an_opaque_reference() {
        let valid = VisualAssetImportDirectoryRequest {
            owner_kind: VisualAssetOwnerKind::Instance,
            owner_id: "0123456789abcdef.component:journal-01".to_owned(),
            item_ref: "selected-directory-01".to_owned(),
            max_assets: VISUAL_ASSET_DIRECTORY_MAX_FILES,
        };
        assert!(valid.validate().is_ok());
        assert!(
            VisualAssetImportDirectoryRequest {
                max_assets: 0,
                ..valid.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            VisualAssetImportDirectoryRequest {
                item_ref: "C:\\private\\photos".to_owned(),
                ..valid
            }
            .validate()
            .is_err()
        );
    }
}
