use super::*;

pub const PIXEL_AI_APPEARANCE_MAX_BYTES: u64 = 12 * 1024 * 1024;
pub const PIXEL_AI_APPEARANCE_MAX_ASSETS: usize = 512;
pub const PIXEL_AI_APPEARANCE_MAX_CHARACTER_BYTES: usize = 128 * 1024;

/// Rendering content has one version regardless of its authenticated channel owner.
pub fn compute_pixel_ai_appearance_version(
    character: &Value,
    assets: &[ServerPixelRoomAssetMetadata],
) -> Result<String, ServerPixelRoomError> {
    validate_pixel_ai_appearance(character, assets)?;
    appearance_content_version(character, &assets.iter().map(personal_asset_content).collect::<Vec<_>>())
}

pub fn compute_personal_pixel_ai_appearance_version(
    character: &Value,
    assets: &[yichen_contracts::PersonalAppearanceTransferAsset],
) -> Result<String, ServerPixelRoomError> {
    validate_personal_pixel_ai_appearance(character, assets)?;
    appearance_content_version(character, assets)
}

fn personal_asset_content(asset: &ServerPixelRoomAssetMetadata) -> yichen_contracts::PersonalAppearanceTransferAsset {
    yichen_contracts::PersonalAppearanceTransferAsset { asset_id: asset.asset_id.clone(),
        sha256: asset.sha256.clone(), byte_length: asset.byte_length, mime_type: asset.mime_type.clone() }
}

fn appearance_content_version(character: &Value, assets: &[yichen_contracts::PersonalAppearanceTransferAsset])
    -> Result<String, ServerPixelRoomError> {
    let mut character = character.clone();
    character
        .as_object_mut()
        .ok_or_else(ServerPixelRoomError::invalid)?
        .remove("ownerId");
    let mut assets: Vec<_> = assets
        .iter()
        .map(|asset| {
            json!({
                "asset_id": asset.asset_id, "sha256": asset.sha256,
                "byte_length": asset.byte_length, "mime_type": asset.mime_type,
            })
        })
        .collect();
    assets.sort_by(|a, b| a["asset_id"].as_str().cmp(&b["asset_id"].as_str()));
    let encoded = serde_json::to_vec(&json!({"character": character, "assets": assets}))
        .map_err(|_| ServerPixelRoomError::invalid())?;
    Ok(Sha256::digest(encoded)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub fn validate_pixel_ai_appearance(
    character: &Value,
    assets: &[ServerPixelRoomAssetMetadata],
) -> Result<BTreeSet<String>, ServerPixelRoomError> {
    for asset in assets {
        asset.validate().map_err(|_| ServerPixelRoomError::invalid())?;
        if asset.asset_kind != ServerPixelRoomAssetKind::Image
            || asset.mime_type != "image/png" || asset.state != ServerPixelRoomAssetState::Ready {
            return Err(ServerPixelRoomError::invalid());
        }
    }
    validate_personal_pixel_ai_appearance(character, &assets.iter().map(personal_asset_content).collect::<Vec<_>>())
}

pub fn validate_personal_pixel_ai_appearance(character: &Value,
    assets: &[yichen_contracts::PersonalAppearanceTransferAsset]) -> Result<BTreeSet<String>, ServerPixelRoomError> {
    identifier(character, "id")?;
    visible(character, "ownerId", 256)?;
    visible(character, "name", 128)?;
    validate_image(&character["image"])?;
    validate_character_presentation(character)?;
    if serde_json::to_vec(character)
        .map_err(|_| ServerPixelRoomError::invalid())?
        .len()
        > PIXEL_AI_APPEARANCE_MAX_CHARACTER_BYTES
        || assets.len() > PIXEL_AI_APPEARANCE_MAX_ASSETS
    {
        return Err(ServerPixelRoomError::invalid());
    }
    let mut references = BTreeSet::new();
    collect_images(character, &mut references)?;
    let mut declared = BTreeSet::new();
    let mut bytes = 0u64;
    for asset in assets {
        asset
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        if !declared.insert(asset.asset_id.clone())
        {
            return Err(ServerPixelRoomError::invalid());
        }
        bytes = bytes
            .checked_add(asset.byte_length)
            .ok_or_else(ServerPixelRoomError::invalid)?;
    }
    if bytes > PIXEL_AI_APPEARANCE_MAX_BYTES || references != declared {
        return Err(ServerPixelRoomError::invalid());
    }
    Ok(references)
}

fn collect_images(
    value: &Value,
    references: &mut BTreeSet<String>,
) -> Result<(), ServerPixelRoomError> {
    match value {
        Value::Object(fields) => {
            if fields.contains_key("kind") {
                if value["kind"] != "asset" {
                    return Err(ServerPixelRoomError::invalid());
                }
                validate_image(value)?;
                references.insert(identifier(value, "assetRef")?.to_owned());
            }
            for value in fields.values() {
                collect_images(value, references)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_images(value, references)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Value, Vec<ServerPixelRoomAssetMetadata>) {
        let asset = ServerPixelRoomAssetMetadata {
            asset_id: "a".repeat(32),
            owner_member_id: "b".repeat(32),
            purpose: ServerPixelRoomAssetPurpose::Material,
            asset_kind: ServerPixelRoomAssetKind::Image,
            mime_type: "image/png".to_owned(),
            display_name: "avatar.png".to_owned(),
            byte_length: 100,
            sha256: "c".repeat(64),
            state: ServerPixelRoomAssetState::Ready,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        (
            json!({"id":"test","ownerId":"d".repeat(64),"name":"Avatar",
            "image":{"kind":"asset","assetRef":asset.asset_id,"width":128,"height":128}}),
            vec![asset],
        )
    }
    #[test]
    fn appearance_version_tracks_rendering_not_channel_identity_or_timestamps() {
        let (mut character, mut assets) = fixture();
        let version =
            compute_pixel_ai_appearance_version(&character, &assets).expect("valid shape");
        character["ownerId"] = json!("e".repeat(64));
        assets[0].owner_member_id = "f".repeat(32);
        assets[0].display_name = "same bytes.png".to_owned();
        assets[0].updated_at_unix_ms = 2;
        assert_eq!(
            version,
            compute_pixel_ai_appearance_version(&character, &assets).expect("other channel")
        );
        assets[0].sha256 = "1".repeat(64);
        assert_ne!(
            version,
            compute_pixel_ai_appearance_version(&character, &assets).expect("changed pixels")
        );
    }
    #[test]
    fn appearance_is_a_bounded_png_asset_closure_not_an_external_url_or_extra_private_asset() {
        let (mut character, mut assets) = fixture();
        character["image"] = json!({"kind":"atlas","url":"/pixel-room/secret.png","width":128,"height":128,"columns":1,"rows":1,"column":0,"row":0});
        assert!(validate_pixel_ai_appearance(&character, &assets).is_err());
        let (character, _) = fixture();
        assets.push(ServerPixelRoomAssetMetadata {
            asset_id: "1".repeat(32),
            ..assets[0].clone()
        });
        assert!(validate_pixel_ai_appearance(&character, &assets).is_err());
    }
}
