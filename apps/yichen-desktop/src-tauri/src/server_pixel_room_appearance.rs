use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use yichen_contracts::TransferObjectRef;
use yichen_identity::IdentityLocalProfile;
use yichen_transfer::core::{CoreError, TransferSource};

use crate::auth::DesktopIdentityState;
use crate::personal_pixel_room::{
    NativePixelAiAppearance, default_pixel_ai_appearance_for_profile,
    pixel_ai_appearance_for_profile,
};
use crate::pixel_ai_appearance_cache::{AppearanceCache, AppearanceManifest, PART_BYTES, hex_id};

pub(crate) fn original_server_transfer_context(epoch:&str,session:&yichen_contracts::ServerSessionEstablished)
    ->Result<yichen_contracts::AuthenticatedTransferContext,CoreError>{
    use sha2::Digest;
    session.validate().map_err(|_|CoreError::InvalidContract)?;
    let digest=sha2::Sha256::digest(epoch.as_bytes());let mut bytes=[0u8;8];bytes.copy_from_slice(&digest[..8]);
    let context=yichen_contracts::AuthenticatedTransferContext {source_id:session.workspace_id.clone(),
        actor:yichen_contracts::TransferActor::ServerMember {member_id:session.member_id.clone(),device_id:session.device_id.clone()},
        session_binding:session.session_id.clone(),connection_epoch:u64::from_be_bytes(bytes).max(1)};
    context.validate().map_err(|_|CoreError::InvalidContract)?;Ok(context)
}

#[path = "appearance_transfer_source.rs"]
mod transfer_source;
pub(crate) use transfer_source::{NativeAppearanceTransferSource, NativePersonalAppearanceTransferSource, PublishedAppearanceBlobSource};
pub(crate) fn transfer_source_error(error: &'static str) -> CoreError { transfer_source::map_error(error) }

pub(crate) const DESCRIBE: &str = "pixel_room.appearance.describe";
pub(crate) const MANIFEST_READ: &str = "pixel_room.appearance.manifest.read";
pub(crate) const ASSET_READ: &str = "pixel_room.appearance.asset.read";
pub(crate) const PUBLISH_PART: &str = "pixel_room.appearance.publish.part";
pub(crate) const PUBLISH_CHUNK: &str = "pixel_room.appearance.publish.chunk";
pub(crate) const PUBLISH_COMMIT: &str = "pixel_room.appearance.publish.commit";
pub(crate) const OWN_PROBE: &str = "pixel_room.appearance.own_probe";

pub(crate) type AppearanceProvider =
    Arc<dyn Fn(&str) -> Result<AppearanceHost, &'static str> + Send + Sync>;
pub(crate) struct AppearanceHost {
    pub selected: Arc<NativePixelAiAppearance>,
    pub default: Arc<NativePixelAiAppearance>,
    pub cache: AppearanceCache,
    pub personal_sources:crate::personal_pixel_room::PersonalAppearanceProjectionProvider,
    pub personal_projection:crate::personal_pixel_room::PersonalPixelProjectionProvider,
}

pub(crate) fn appearance_provider(app: AppHandle) -> AppearanceProvider {
    Arc::new(move |owner| {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        if scope.native.owner_person_id != owner || scope.profile.person_id().as_str() != owner {
            return Err("pixel_room.source_owner_mismatch");
        }
        let selected = pixel_ai_appearance_for_profile(&scope.profile, owner)?;
        let default = default_pixel_ai_appearance_for_profile(&scope.profile, owner)?;
        let cache = cache_for_profile(&scope.profile)?;
        identity.check_interconnect_scope(&scope)?;
        Ok(AppearanceHost {
            selected,
            default,
            cache,
            personal_sources:crate::personal_pixel_room::personal_appearance_projection_provider(app.clone()),
            personal_projection:crate::personal_pixel_room::personal_pixel_projection_provider(app.clone()),
        })
    })
}

pub(crate) fn cache_for_profile(
    profile: &IdentityLocalProfile,
) -> Result<AppearanceCache, &'static str> {
    AppearanceCache::new(
        &profile
            .paths()
            .personal_workspace_directory()
            .join("pixel-ai-appearance-cache"),
    )
}

pub(crate) fn selected_manifest(
    selected: &NativePixelAiAppearance,
    person: &str,
    member: &str,
) -> Result<AppearanceManifest, &'static str> {
    let mut character = selected.character.clone();
    character["ownerId"] = Value::String(person.to_owned());
    let assets = selected
        .asset_ids()
        .iter()
        .map(|id| selected.describe_asset(id, member))
        .collect::<Result<_, _>>()?;
    let manifest = AppearanceManifest { character, assets };
    manifest.validate(&selected.content_version, person)?;
    Ok(manifest)
}

impl AppearanceHost {
    /// Domain bytes only. Network composition must independently fence the
    /// captured native source and the requesting session at every safety point.
    pub(crate) fn transfer_asset_source(
        &self,
        workspace: &str,
        member: &str,
        person: &str,
        owner_member: &str,
        version: &str,
        asset_id: &str,
        object: TransferObjectRef,
    ) -> Result<Box<dyn TransferSource + Send>, CoreError> {
        let manifest = self
            .manifest(workspace, member, person, owner_member, version)
            .map_err(transfer_source::map_error)?;
        let asset = manifest.asset(asset_id).map_err(transfer_source::map_error)?;
        if member == owner_member {
            Ok(Box::new(NativeAppearanceTransferSource::new(
                Arc::clone(&self.selected),
                asset_id,
                member,
                object,
            )?))
        } else {
            Ok(Box::new(PublishedAppearanceBlobSource::new(
                Arc::new(self.cache.clone()),
                workspace,
                member,
                version,
                asset,
                object,
            )?))
        }
    }

    pub fn version(
        &self,
        workspace: &str,
        member: &str,
        owner_member: &str,
    ) -> Result<Option<(String, Option<String>)>, &'static str> {
        if member == owner_member {
            return Ok(Some((self.selected.content_version.clone(), None)));
        }
        Ok(self
            .cache
            .active(workspace, member)?
            .map(|(version, device)| (version, Some(device))))
    }
    pub fn manifest(
        &self,
        workspace: &str,
        member: &str,
        person: &str,
        owner_member: &str,
        version: &str,
    ) -> Result<AppearanceManifest, &'static str> {
        let (current, _) = self
            .version(workspace, member, owner_member)?
            .ok_or("pixel_room.appearance_not_published")?;
        if current != version {
            return Err("pixel_room.appearance_version_conflict");
        }
        let manifest = if member == owner_member {
            selected_manifest(&self.selected, person, member)?
        } else {
            self.cache.manifest(workspace, member, version)?
        };
        manifest.validate(version, person)?;
        Ok(manifest)
    }
    pub fn read(
        &self,
        operation: &str,
        arguments: &Value,
        workspace: &str,
        person: &str,
        owner_member: &str,
    ) -> Result<Value, &'static str> {
        match operation {
            DESCRIBE => {
                let request: Describe = decode(arguments)?;
                hex_id(&request.member_id, 32)?;
                let Some((version, _)) =
                    self.version(workspace, &request.member_id, owner_member)?
                else {
                    return Ok(
                        json!({"member_id":request.member_id,"person_id":person,"content_version":null,"total_byte_length":0}),
                    );
                };
                let manifest = self.manifest(
                    workspace,
                    &request.member_id,
                    person,
                    owner_member,
                    &version,
                )?;
                let uploaded = if request.member_id == owner_member {
                    0
                } else {
                    self.cache
                        .uploaded_bytes(workspace, &request.member_id, &version)?
                };
                Ok(
                    json!({"member_id":request.member_id,"person_id":person,"content_version":version,"total_byte_length":manifest.encoded()?.len(),"unique_uploaded_asset_bytes":uploaded}),
                )
            }
            MANIFEST_READ => {
                let request: ManifestRead = decode(arguments)?;
                let manifest = self.manifest(
                    workspace,
                    &request.member_id,
                    person,
                    owner_member,
                    &request.content_version,
                )?;
                let encoded = manifest.encoded()?;
                let (start, end) = text_range(&encoded, request.byte_offset, request.max_bytes)?;
                let cached = request.known_version.as_deref() == Some(&request.content_version);
                Ok(
                    json!({"member_id":request.member_id,"person_id":person,"content_version":request.content_version,"total_byte_length":encoded.len(),"byte_offset":start,"next_byte_offset":end,"eof":end==encoded.len(),"cached":cached,"fragment":if cached { "" } else { &encoded[start..end] }}),
                )
            }
            ASSET_READ => {
                let request: AssetRead = decode(arguments)?;
                let manifest = self.manifest(
                    workspace,
                    &request.member_id,
                    person,
                    owner_member,
                    &request.content_version,
                )?;
                let asset = manifest.asset(&request.asset_id)?;
                if request.byte_offset > asset.byte_length
                    || request.max_bytes == 0
                    || request.max_bytes as usize > PART_BYTES
                {
                    return Err("remote.capability_arguments_invalid");
                }
                let cached = request.known_sha256.as_deref() == Some(&asset.sha256);
                let range = if cached {
                    Value::Null
                } else if request.member_id == owner_member {
                    serde_json::to_value(self.selected.read_asset(
                        &request.asset_id,
                        request.byte_offset,
                        request.max_bytes,
                    )?)
                    .map_err(|_| "pixel_room.appearance_invalid")?
                } else {
                    self.cache
                        .read_blob(asset, request.byte_offset, request.max_bytes)?
                };
                Ok(
                    json!({"member_id":request.member_id,"content_version":request.content_version,"asset_id":request.asset_id,"sha256":asset.sha256,"byte_length":asset.byte_length,"cached":cached,"range":range}),
                )
            }
            _ => Err("remote.unsupported_operation"),
        }
    }
    /// Reuse the installed standard package without accepting arbitrary local assets.
    pub fn warm_matching_assets(&self, manifest: &AppearanceManifest) -> Result<(), &'static str> {
        warm_matching_assets(&self.cache,&self.default,manifest)
    }
}
pub(crate) fn warm_matching_assets(cache:&AppearanceCache,default:&NativePixelAiAppearance,manifest:&AppearanceManifest)->Result<(),&'static str>{
        for asset in &manifest.assets {
            let Ok(local) = default
                .describe_asset(&asset.asset_id, &asset.owner_member_id)
            else {
                continue;
            };
            if local.sha256 != asset.sha256
                || local.byte_length != asset.byte_length
                || cache.has_blob(asset)?
            {
                continue;
            }
            let mut bytes = Vec::with_capacity(asset.byte_length as usize);
            while bytes.len() < asset.byte_length as usize {
                let range = default.read_asset(
                    &asset.asset_id,
                    bytes.len() as u64,
                    PART_BYTES as u32,
                )?;
                use base64ct::Encoding;
                bytes.extend(
                    base64ct::Base64UrlUnpadded::decode_vec(&range.bytes_base64)
                        .map_err(|_| "pixel_room.appearance_invalid")?,
                );
            }
            cache.put_blob(asset, &bytes)?;
        }
        Ok(())
}

pub(crate) fn text_range(
    encoded: &str,
    offset: usize,
    max: usize,
) -> Result<(usize, usize), &'static str> {
    if max == 0 || max > PART_BYTES || offset > encoded.len() || !encoded.is_char_boundary(offset) {
        return Err("remote.capability_arguments_invalid");
    }
    let mut end = (offset + max).min(encoded.len());
    while end > offset && !encoded.is_char_boundary(end) {
        end -= 1;
    }
    if end == offset && offset < encoded.len() {
        return Err("remote.capability_arguments_invalid");
    }
    Ok((offset, end))
}
pub(crate) fn is_read(operation: &str) -> bool {
    matches!(operation, DESCRIBE | MANIFEST_READ | ASSET_READ | OWN_PROBE)
        ||crate::personal_pixel_room::is_personal_appearance_read(operation)
}
pub(crate) fn is_write(operation: &str) -> bool {
    matches!(operation, PUBLISH_PART | PUBLISH_CHUNK | PUBLISH_COMMIT)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Describe {
    member_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestRead {
    pub member_id: String,
    pub content_version: String,
    pub byte_offset: usize,
    pub max_bytes: usize,
    #[serde(default)]
    pub known_version: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssetRead {
    pub member_id: String,
    pub content_version: String,
    pub asset_id: String,
    pub byte_offset: u64,
    pub max_bytes: u32,
    #[serde(default)]
    pub known_sha256: Option<String>,
}
fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, &'static str> {
    serde_json::from_value(value.clone()).map_err(|_| "remote.capability_arguments_invalid")
}
