#![forbid(unsafe_code)]

#[cfg(test)]
#[path = "../../../../apps/yichen-desktop/src-tauri/src/profile_avatar_image.rs"]
mod profile_avatar_image;

#[cfg(test)]
mod tests {
    use yichen_contracts::{VisualAssetAvatarCrop, VisualAssetImportRequest, VisualAssetOwnerKind};

    fn request(crop: Option<VisualAssetAvatarCrop>) -> VisualAssetImportRequest {
        VisualAssetImportRequest {
            owner_kind: VisualAssetOwnerKind::Global,
            owner_id: format!("profile.avatar:{}", "a".repeat(64)),
            item_ref: "selected-file-01".to_owned(),
            avatar_crop: crop,
        }
    }

    fn crop() -> VisualAssetAvatarCrop {
        VisualAssetAvatarCrop {
            source_width: 12,
            source_height: 8,
            x: 4,
            y: 0,
            size: 8,
        }
    }

    #[test]
    fn real_import_contract_keeps_legacy_wire_and_round_trips_optional_crop() {
        let old_wire = serde_json::json!({
            "owner_kind": "global",
            "owner_id": format!("profile.avatar:{}", "a".repeat(64)),
            "item_ref": "selected-file-01"
        });
        let old: VisualAssetImportRequest =
            serde_json::from_value(old_wire.clone()).expect("old request");
        assert_eq!(old.avatar_crop, None);
        assert_eq!(serde_json::to_value(old).expect("old wire"), old_wire);
        let cropped = request(Some(crop()));
        assert!(cropped.validate().is_ok());
        assert_eq!(
            serde_json::from_value::<VisualAssetImportRequest>(
                serde_json::to_value(&cropped).expect("cropped wire")
            )
            .expect("cropped request"),
            cropped
        );
        let path_request = VisualAssetImportRequest {
            item_ref: "C:\\private\\photo.png".to_owned(),
            ..cropped
        };
        assert!(path_request.validate().is_err());
    }

    #[test]
    fn real_crop_contract_rejects_non_integer_and_unknown_inputs() {
        let valid = serde_json::to_value(crop()).expect("crop wire");
        for invalid in [
            serde_json::json!(-1),
            serde_json::json!(0.5),
            serde_json::json!(4_294_967_296_u64),
            serde_json::json!("4"),
        ] {
            let mut wire = valid.clone();
            wire["x"] = invalid;
            assert!(serde_json::from_value::<VisualAssetAvatarCrop>(wire).is_err());
        }
        let mut wire = valid;
        wire["path"] = serde_json::json!("private.png");
        assert!(serde_json::from_value::<VisualAssetAvatarCrop>(wire).is_err());
    }

    #[test]
    fn real_import_contract_bounds_geometry_and_excludes_non_avatar_owners() {
        let crop = crop();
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
            assert!(request(Some(invalid)).validate().is_err());
        }
        for (owner_kind, owner_id) in [
            (VisualAssetOwnerKind::Global, "desktop"),
            (VisualAssetOwnerKind::Global, "profile.avatar:"),
            (VisualAssetOwnerKind::Instance, "profile.avatar:person"),
        ] {
            let request = VisualAssetImportRequest {
                owner_kind,
                owner_id: owner_id.to_owned(),
                ..request(Some(crop))
            };
            assert!(request.validate().is_err());
        }
    }
}
