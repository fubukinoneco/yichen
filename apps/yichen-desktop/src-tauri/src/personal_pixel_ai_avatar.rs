use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use base64::Engine;
use rusqlite::OpenFlags;
use serde::Serialize;
use yichen_contracts::{
    SERVER_PIXEL_ROOM_ASSET_READ_RANGE_MAX_BYTES, ServerPixelRoomAssetKind,
    ServerPixelRoomAssetMetadata, ServerPixelRoomAssetPurpose, ServerPixelRoomAssetReadRange,
    ServerPixelRoomAssetState,
};

use super::*;

const DEFAULT_PACKAGE: &str =
    include_str!("../../../../assets/ai-avatar/pixel-room/xiaochen/default-character.json");
const MAX_CHARACTER_IMAGE_BYTES: usize = 1_400_000;
const MAX_CHARACTER_PACKAGE_BYTES: usize = 12 * 1024 * 1024;
const DEFAULT_CHARACTER_ID: &str = "character-xiaochen-beichen-default";
const DEFAULT_ASSET_CREATED_MS: u64 = 1;

#[derive(Clone)]
struct AppearanceAsset {
    id: String,
    name: String,
    digest: String,
    byte_length: usize,
    created_ms: u64,
    default_bytes: Option<Arc<[u8]>>,
}

impl AppearanceAsset {
    fn metadata(&self, owner_member_id: &str) -> ServerPixelRoomAssetMetadata {
        ServerPixelRoomAssetMetadata {
            asset_id: self.id.clone(),
            owner_member_id: owner_member_id.to_owned(),
            purpose: ServerPixelRoomAssetPurpose::Material,
            asset_kind: ServerPixelRoomAssetKind::Image,
            mime_type: "image/png".to_owned(),
            display_name: self.name.clone(),
            byte_length: self.byte_length as u64,
            sha256: self.digest.clone(),
            state: ServerPixelRoomAssetState::Ready,
            created_at_unix_ms: self.created_ms,
            updated_at_unix_ms: self.created_ms,
        }
    }
}

struct DefaultAppearance {
    character: Value,
    assets: BTreeMap<String, AppearanceAsset>,
}

/// One identity-bound immutable selection. Its image closure excludes the personal room.
pub(crate) struct NativePixelAiAppearance {
    source: Source,
    pub(crate) character: Value,
    pub(crate) content_version: String,
    default_selected: bool,
    assets: BTreeMap<String, AppearanceAsset>,
}

impl NativePixelAiAppearance {
    pub(crate) fn asset_ids(&self) -> BTreeSet<String> {
        self.assets.keys().cloned().collect()
    }

    pub(crate) fn describe_asset(
        &self,
        asset_id: &str,
        owner_member_id: &str,
    ) -> Result<ServerPixelRoomAssetMetadata, &'static str> {
        let asset = self
            .assets
            .get(asset_id)
            .ok_or("remote.resource_not_found")?;
        let metadata = asset.metadata(owner_member_id);
        metadata
            .validate()
            .map_err(|_| "pixel_room.ai_avatar_invalid")?;
        Ok(metadata)
    }

    pub(crate) fn read_asset(
        &self,
        asset_id: &str,
        byte_offset: u64,
        max_bytes: u32,
    ) -> Result<ServerPixelRoomAssetReadRange, &'static str> {
        let asset = self
            .assets
            .get(asset_id)
            .ok_or("remote.resource_not_found")?;
        if max_bytes == 0
            || max_bytes > SERVER_PIXEL_ROOM_ASSET_READ_RANGE_MAX_BYTES
            || byte_offset > asset.byte_length as u64
        {
            return Err("remote.capability_arguments_invalid");
        }
        let bytes = self.read_asset_bytes(asset_id, byte_offset, max_bytes)?;
        let end = byte_offset + bytes.len() as u64;
        let range = ServerPixelRoomAssetReadRange {
            asset_id: asset_id.to_owned(),
            byte_offset,
            bytes_base64: Base64UrlUnpadded::encode_string(&bytes),
            next_byte_offset: end,
            eof: end == asset.byte_length as u64,
        };
        range.validate().map_err(|_| "pixel_room.storage_corrupt")?;
        Ok(range)
    }

    pub(crate) fn describe_transfer_asset(
        &self,
        asset_id: &str,
        owner_member_id: &str,
    ) -> Result<ServerPixelRoomAssetMetadata, &'static str> {
        self.assert_transfer_selection_current()?;
        self.describe_asset(asset_id, owner_member_id)
    }

    pub(crate) fn describe_personal_transfer_asset(&self, asset_id: &str)
        -> Result<yichen_contracts::PersonalAppearanceTransferAsset, &'static str> {
        self.assert_transfer_selection_current()?;
        let asset = self.assets.get(asset_id).ok_or("remote.resource_not_found")?;
        let content = yichen_contracts::PersonalAppearanceTransferAsset {
            asset_id: asset.id.clone(), sha256: asset.digest.clone(),
            byte_length: asset.byte_length as u64, mime_type: "image/png".to_owned(),
        };
        content.validate().map_err(|_| "pixel_room.ai_avatar_invalid")?;
        Ok(content)
    }

    pub(crate) fn builtin_personal_asset_bytes(&self, expected: &yichen_contracts::PersonalAppearanceTransferAsset)
        -> Option<Vec<u8>> {
        if !self.default_selected { return None; }
        self.assets.values().find(|asset| asset.digest==expected.sha256 && asset.byte_length as u64==expected.byte_length)
            .and_then(|asset| asset.default_bytes.as_ref()).map(|bytes| bytes.to_vec())
    }

    /// Raw bytes from the existing selected image closure, not a native asset
    /// selector. The caller still supplies current identity/publication authority.
    pub(crate) fn read_transfer_asset(
        &self,
        asset_id: &str,
        byte_offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, &'static str> {
        let asset = self
            .assets
            .get(asset_id)
            .ok_or("remote.resource_not_found")?;
        if length == 0
            || length > yichen_contracts::TRANSFER_CHUNK_BYTES
            || byte_offset
                .checked_add(u64::from(length))
                .is_none_or(|end| end > asset.byte_length as u64)
        {
            return Err("remote.capability_arguments_invalid");
        }
        self.assert_transfer_selection_current()?;
        let bytes = self.read_asset_bytes(asset_id, byte_offset, length)?;
        if bytes.len() != length as usize {
            return Err("pixel_room.storage_corrupt");
        }
        self.assert_transfer_selection_current()?;
        Ok(bytes)
    }

    fn assert_transfer_selection_current(&self) -> Result<(), &'static str> {
        let stored = existing_store(&self.source.directory)?
            .as_ref()
            .map(stored_selection)
            .transpose()?
            .flatten();
        let matches = match stored {
            Some((version, _)) => !self.default_selected && version == self.content_version,
            None => self.default_selected,
        };
        if !matches {
            return Err("pixel_room.appearance_version_conflict");
        }
        Ok(())
    }

    fn read_asset_bytes(
        &self,
        asset_id: &str,
        byte_offset: u64,
        max_bytes: u32,
    ) -> Result<Vec<u8>, &'static str> {
        let asset = self
            .assets
            .get(asset_id)
            .ok_or("remote.resource_not_found")?;
        let bytes = match asset.default_bytes.as_ref() {
            Some(bytes) => {
                let start = byte_offset as usize;
                let end = (start + max_bytes as usize).min(bytes.len());
                bytes[start..end].to_vec()
            }
            None => {
                let connection =
                    existing_store(&self.source.directory)?.ok_or("pixel_room.asset_not_found")?;
                connection.query_row(
                    "SELECT substr(bytes,?2,?3) FROM assets WHERE asset_id=?1 AND total_bytes=?4 AND length(bytes)=total_bytes",
                    params![asset_id, sql_number(byte_offset + 1)?, max_bytes, asset.byte_length as i64],
                    |row| row.get::<_, Vec<u8>>(0),
                ).optional().map_err(db_error)?.ok_or("pixel_room.asset_not_found")?
            }
        };
        let end = byte_offset + bytes.len() as u64;
        if end > asset.byte_length as u64
            || (bytes.is_empty() && byte_offset < asset.byte_length as u64)
        {
            return Err("pixel_room.storage_corrupt");
        }
        Ok(bytes)
    }

    pub(super) fn response(&self) -> Value {
        json!({
            "source_owner_id": self.source.owner_id,
            "workspace_id": self.source.workspace_id,
            "content_version": self.content_version,
            "character_definition": self.character,
            "default_selected": self.default_selected
        })
    }
}

pub(crate) fn pixel_ai_appearance_for_profile(
    profile: &IdentityLocalProfile,
    expected_owner: &str,
) -> Result<Arc<NativePixelAiAppearance>, &'static str> {
    read_for_source(&source_for_profile(profile, expected_owner)?)
}

pub(crate) fn with_pixel_ai_appearance_version<T>(
    profile: &IdentityLocalProfile,
    owner: &str,
    expected_version: &str,
    accept: impl FnOnce() -> Result<T, yichen_transfer::core::CoreError>,
) -> Result<T, yichen_transfer::core::CoreError> {
    use yichen_transfer::core::CoreError;
    let source = source_for_profile(profile, owner).map_err(|_| CoreError::Revoked)?;
    let operation = selection_operation(&source.directory).map_err(|_| CoreError::StorageUnavailable)?;
    let _operation = operation.lock().map_err(|_| CoreError::StorageUnavailable)?;
    let current = read_for_source(&source).map_err(|_| CoreError::SourceUnavailable)?;
    if current.content_version != expected_version { return Err(CoreError::Conflict); }
    accept()
}

fn selection_operation(directory: &std::path::Path) -> Result<Arc<Mutex<()>>, &'static str> {
    static OPERATIONS: OnceLock<Mutex<BTreeMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
    let mut operations = OPERATIONS.get_or_init(|| Mutex::new(BTreeMap::new())).lock()
        .map_err(|_| "pixel_room.storage_unavailable")?;
    operations.retain(|_, operation| operation.strong_count() != 0);
    if let Some(operation) = operations.get(directory).and_then(Weak::upgrade) { return Ok(operation); }
    if operations.len() >= 64 { return Err("pixel_room.storage_unavailable"); }
    let operation = Arc::new(Mutex::new(()));
    operations.insert(directory.to_path_buf(), Arc::downgrade(&operation));
    Ok(operation)
}

pub(crate) fn default_pixel_ai_appearance_for_profile(
    profile: &IdentityLocalProfile,
    expected_owner: &str,
) -> Result<Arc<NativePixelAiAppearance>, &'static str> {
    Ok(Arc::new(default_for_source(&source_for_profile(
        profile,
        expected_owner,
    )?)?))
}

fn source_for_profile(
    profile: &IdentityLocalProfile,
    expected_owner: &str,
) -> Result<Source, &'static str> {
    if profile.person_id().as_str() != expected_owner {
        return Err("pixel_room.source_owner_mismatch");
    }
    Ok(Source {
        owner_id: expected_owner.to_owned(),
        owner_name: "owner".to_owned(),
        workspace_id: profile.personal_workspace_id().to_owned(),
        directory: profile
            .paths()
            .personal_workspace_directory()
            .join("pixel-room"),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PixelAiAvatarReadRequest {
    person_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PixelAiAvatarSelectRequest {
    person_id: String,
    expected_content_version: String,
    character_definition: Value,
    mutation_id: String,
}

#[derive(Serialize)]
pub struct PixelAiAvatarResponse {
    source_owner_id: String,
    workspace_id: String,
    content_version: String,
    character_definition: Value,
    default_selected: bool,
}

impl From<&NativePixelAiAppearance> for PixelAiAvatarResponse {
    fn from(appearance: &NativePixelAiAppearance) -> Self {
        Self {
            source_owner_id: appearance.source.owner_id.clone(),
            workspace_id: appearance.source.workspace_id.clone(),
            content_version: appearance.content_version.clone(),
            character_definition: appearance.character.clone(),
            default_selected: appearance.default_selected,
        }
    }
}

#[tauri::command]
pub async fn pixel_ai_avatar_read(
    app: AppHandle,
    request: CommandEnvelope<PixelAiAvatarReadRequest>,
) -> Result<CommandResponseEnvelope<PixelAiAvatarResponse>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "personal.pixel_room.ai_avatar.read" {
        return Err("desktop.invalid_command_name");
    }
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        if request.payload.person_id != scope.native.owner_person_id {
            return Err("pixel_room.source_owner_mismatch");
        }
        let appearance =
            pixel_ai_appearance_for_profile(&scope.profile, &request.payload.person_id)?;
        identity.check_interconnect_scope(&scope)?;
        CommandResponseEnvelope::succeeded(
            request.trace,
            request.command_id,
            appearance.as_ref().into(),
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "pixel_room.worker_failed")?
}

/// Deliberately absent from generic remote capability dispatch and server licenses.
#[tauri::command]
pub async fn pixel_ai_avatar_select(
    app: AppHandle,
    request: CommandEnvelope<PixelAiAvatarSelectRequest>,
) -> Result<CommandResponseEnvelope<PixelAiAvatarResponse>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "personal.pixel_room.ai_avatar.select" {
        return Err("desktop.invalid_command_name");
    }
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        if request.payload.person_id != scope.native.owner_person_id {
            return Err("pixel_room.source_owner_mismatch");
        }
        let source = Source {
            owner_id: scope.native.owner_person_id.clone(),
            owner_name: scope.native.display_name.clone(),
            workspace_id: scope.profile.personal_workspace_id().to_owned(),
            directory: scope
                .profile
                .paths()
                .personal_workspace_directory()
                .join("pixel-room"),
        };
        identity.check_interconnect_scope(&scope)?;
        let appearance = select_for_source(&source, request.payload, ipc::unix_time_ms()?)?;
        identity.check_interconnect_scope(&scope)?;
        CommandResponseEnvelope::succeeded(
            request.trace,
            request.command_id,
            appearance.as_ref().into(),
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "pixel_room.worker_failed")?
}

pub(super) fn upgrade_selection_store(connection: &Connection) -> Result<(), &'static str> {
    connection.execute_batch(
        "BEGIN IMMEDIATE; CREATE TABLE ai_avatar_selection (singleton INTEGER PRIMARY KEY CHECK(singleton=1), content_version TEXT NOT NULL, character_json TEXT NOT NULL CHECK(length(CAST(character_json AS BLOB))<=2097152)); PRAGMA user_version=3; COMMIT;",
    ).map_err(db_error)
}

pub(super) fn read_for_source(
    source: &Source,
) -> Result<Arc<NativePixelAiAppearance>, &'static str> {
    static CACHE: OnceLock<Mutex<BTreeMap<PathBuf, Arc<NativePixelAiAppearance>>>> =
        OnceLock::new();
    let connection = existing_store(&source.directory)?;
    let stored = connection
        .as_ref()
        .map(stored_selection)
        .transpose()?
        .flatten();
    let version = stored.as_ref().map(|(version, _)| version.as_str());
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .map_err(|_| "pixel_room.storage_unavailable")?;
    if let Some(current) = cache.get(&source.directory) {
        if current.source.owner_id == source.owner_id
            && current.source.workspace_id == source.workspace_id
            && match version {
                Some(version) => !current.default_selected && current.content_version == version,
                None => current.default_selected,
            }
        {
            return Ok(Arc::clone(current));
        }
    }
    let appearance = match stored {
        Some((version, encoded)) => {
            let character: Value =
                serde_json::from_str(&encoded).map_err(|_| "pixel_room.storage_corrupt")?;
            let appearance = build_custom(
                source,
                connection.as_ref().ok_or("pixel_room.storage_corrupt")?,
                character,
            )?;
            if appearance.content_version != version {
                return Err("pixel_room.storage_corrupt");
            }
            appearance
        }
        None => default_for_source(source)?,
    };
    let appearance = Arc::new(appearance);
    if cache.len() >= 4 && !cache.contains_key(&source.directory) {
        cache.clear();
    }
    cache.insert(source.directory.clone(), Arc::clone(&appearance));
    Ok(appearance)
}

fn select_for_source(
    source: &Source,
    request: PixelAiAvatarSelectRequest,
    now: u64,
) -> Result<Arc<NativePixelAiAppearance>, &'static str> {
    let operation = selection_operation(&source.directory)?;
    let _operation = operation.lock().map_err(|_| "pixel_room.storage_unavailable")?;
    lower_hex(&request.mutation_id, 32)?;
    lower_hex(&request.expected_content_version, 64)?;
    if request.person_id != source.owner_id || now == 0 {
        return Err("pixel_room.source_owner_mismatch");
    }
    let mut connection = open_store(&source.directory)?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let current = match stored_selection(&tx)? {
        Some((version, encoded)) => {
            let current = build_custom(
                source,
                &tx,
                serde_json::from_str(&encoded).map_err(|_| "pixel_room.storage_corrupt")?,
            )?;
            if current.content_version != version {
                return Err("pixel_room.storage_corrupt");
            }
            current
        }
        None => default_for_source(source)?,
    };
    let appearance = build_custom(source, &tx, request.character_definition)?;
    if current.content_version != request.expected_content_version
        && current.content_version != appearance.content_version
    {
        return Err("pixel_room.ai_avatar_revision_conflict");
    }
    if current.content_version != appearance.content_version {
        tx.execute(
            "INSERT INTO ai_avatar_selection(singleton,content_version,character_json) VALUES(1,?1,?2) ON CONFLICT(singleton) DO UPDATE SET content_version=excluded.content_version,character_json=excluded.character_json",
            params![appearance.content_version, serde_json::to_string(&appearance.character).map_err(|_| "pixel_room.ai_avatar_invalid")?],
        ).map_err(db_error)?;
        gc_assets(&tx, now)?;
    }
    tx.commit().map_err(db_error)?;
    read_for_source(source)
}

fn stored_selection(connection: &Connection) -> Result<Option<(String, String)>, &'static str> {
    let version: u32 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(db_error)?;
    if matches!(version, 1 | 2) {
        return Ok(None);
    }
    connection
        .query_row(
            "SELECT content_version,character_json FROM ai_avatar_selection WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)
}

pub(super) fn selected_asset_refs(
    connection: &Connection,
) -> Result<BTreeSet<String>, &'static str> {
    match stored_selection(connection)? {
        Some((_, encoded)) => {
            let character: Value =
                serde_json::from_str(&encoded).map_err(|_| "pixel_room.storage_corrupt")?;
            image_refs(&character).map(|refs| refs.keys().cloned().collect())
        }
        None => Ok(BTreeSet::new()),
    }
}

fn existing_store(directory: &Path) -> Result<Option<Connection>, &'static str> {
    for (path, directory_expected) in [
        (directory.to_path_buf(), true),
        (directory.join("room.sqlite3"), false),
    ] {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("pixel_room.storage_unavailable"),
        };
        if metadata.file_type().is_symlink()
            || is_reparse_point(&metadata)
            || metadata.is_dir() != directory_expected
        {
            return Err("pixel_room.storage_invalid");
        }
    }
    let connection = Connection::open_with_flags(
        directory.join("room.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|_| "pixel_room.storage_unavailable")?;
    connection
        .busy_timeout(Duration::from_millis(500))
        .map_err(db_error)?;
    let version: u32 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(db_error)?;
    if version > 6 {
        return Err("pixel_room.future_version");
    }
    if !matches!(version, 1 | 2 | 3 | 4 | 5 | 6) {
        return Err("pixel_room.storage_invalid");
    }
    Ok(Some(connection))
}

fn default_for_source(source: &Source) -> Result<NativePixelAiAppearance, &'static str> {
    let default = default_appearance()?;
    let mut character = default.character.clone();
    character["ownerId"] = json!(source.owner_id);
    validate_character(source, &character)?;
    let assets = default.assets.clone();
    let content_version = content_version(&character, &assets)?;
    Ok(NativePixelAiAppearance {
        source: source.clone(),
        character,
        content_version,
        default_selected: true,
        assets,
    })
}

fn build_custom(
    source: &Source,
    connection: &Connection,
    mut character: Value,
) -> Result<NativePixelAiAppearance, &'static str> {
    if !character.is_object() {
        return Err("pixel_room.ai_avatar_invalid");
    }
    if character
        .get("ownerId")
        .is_some_and(|id| id != &json!(source.owner_id))
    {
        return Err("pixel_room.source_owner_mismatch");
    }
    character["ownerId"] = json!(source.owner_id);
    validate_character(source, &character)?;
    let refs = image_refs(&character)?;
    let mut assets = BTreeMap::new();
    let mut total_bytes = 0usize;
    for (id, size) in refs {
        let asset = if let Some(asset) = default_appearance()?.assets.get(&id) {
            if png_size(
                asset
                    .default_bytes
                    .as_ref()
                    .ok_or("pixel_room.default_ai_avatar_invalid")?,
            )? != size
            {
                return Err("pixel_room.ai_avatar_invalid");
            }
            asset.clone()
        } else {
            let (mime, name, length, created, bytes) = connection.query_row(
                "SELECT mime_type,display_name,total_bytes,created_ms,bytes FROM assets WHERE asset_id=?1",
                [&id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, usize>(2)?, row.get::<_, u64>(3)?, row.get::<_, Vec<u8>>(4)?)),
            ).optional().map_err(db_error)?.ok_or("pixel_room.asset_not_found")?;
            if mime != "image/png" || bytes.len() != length || png_size(&bytes)? != size {
                return Err("pixel_room.ai_avatar_invalid");
            }
            AppearanceAsset {
                id: id.clone(),
                name,
                digest: hex::encode(Sha256::digest(&bytes)),
                byte_length: length,
                created_ms: created,
                default_bytes: None,
            }
        };
        total_bytes = total_bytes
            .checked_add(asset.byte_length)
            .ok_or("pixel_room.ai_avatar_invalid")?;
        if total_bytes > MAX_CHARACTER_PACKAGE_BYTES {
            return Err("pixel_room.ai_avatar_too_large");
        }
        assets.insert(id, asset);
    }
    let content_version = content_version(&character, &assets)?;
    Ok(NativePixelAiAppearance {
        source: source.clone(),
        character,
        content_version,
        default_selected: false,
        assets,
    })
}

fn content_version(
    character: &Value,
    assets: &BTreeMap<String, AppearanceAsset>,
) -> Result<String, &'static str> {
    let metadata = assets
        .values()
        .map(|asset| asset.metadata(&asset.id))
        .collect::<Vec<_>>();
    yichen_server::compute_pixel_ai_appearance_version(character, &metadata)
        .map_err(|_| "pixel_room.ai_avatar_invalid")
}

fn validate_character(source: &Source, character: &Value) -> Result<(), &'static str> {
    let object = character
        .as_object()
        .ok_or("pixel_room.ai_avatar_invalid")?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "id" | "ownerId"
                | "name"
                | "image"
                | "directionImages"
                | "characterAnimations"
                | "contactPoints"
        )
    }) || character["ownerId"] != source.owner_id
        || serde_json::to_vec(character)
            .map_err(|_| "pixel_room.ai_avatar_invalid")?
            .len()
            > WORLD_MAX_BYTES
    {
        return Err("pixel_room.ai_avatar_invalid");
    }
    if character["id"].as_str().is_none_or(|id| {
        id.is_empty()
            || id.len() > 100
            || id.starts_with("builtin:")
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    }) || character["name"]
        .as_str()
        .is_none_or(|name| name.trim().is_empty() || name.chars().count() > 40)
    {
        return Err("pixel_room.ai_avatar_invalid");
    }
    let mut world = default_world(source)?;
    world["characterDefinitions"] = json!([character]);
    validate_pixel_room_world_document(&world, false)
        .map_err(|_| "pixel_room.ai_avatar_invalid")?;
    let refs = image_refs(character)?;
    if refs.is_empty() || refs.len() > 281 {
        return Err("pixel_room.ai_avatar_invalid");
    }
    let canvas = refs.values().next().ok_or("pixel_room.ai_avatar_invalid")?;
    if refs.values().any(|size| size != canvas) {
        return Err("pixel_room.ai_avatar_invalid");
    }
    Ok(())
}

fn image_refs(character: &Value) -> Result<BTreeMap<String, (u32, u32)>, &'static str> {
    fn collect(value: &Value, refs: &mut BTreeMap<String, (u32, u32)>) -> Result<(), &'static str> {
        match value {
            Value::Object(object) if object.contains_key("kind") => {
                if object
                    .keys()
                    .any(|key| !matches!(key.as_str(), "kind" | "assetRef" | "width" | "height"))
                    || value["kind"] != "asset"
                {
                    return Err("pixel_room.ai_avatar_invalid");
                }
                let id = value["assetRef"]
                    .as_str()
                    .ok_or("pixel_room.ai_avatar_invalid")?;
                lower_hex(id, 32)?;
                let width = value["width"]
                    .as_u64()
                    .filter(|v| (1..=512).contains(v))
                    .ok_or("pixel_room.ai_avatar_invalid")? as u32;
                let height = value["height"]
                    .as_u64()
                    .filter(|v| (1..=512).contains(v))
                    .ok_or("pixel_room.ai_avatar_invalid")? as u32;
                if refs
                    .insert(id.to_owned(), (width, height))
                    .is_some_and(|before| before != (width, height))
                {
                    return Err("pixel_room.ai_avatar_invalid");
                }
            }
            Value::Object(object) => {
                for value in object.values() {
                    collect(value, refs)?;
                }
            }
            Value::Array(array) => {
                for value in array {
                    collect(value, refs)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut refs = BTreeMap::new();
    collect(character, &mut refs)?;
    Ok(refs)
}

fn png_size(bytes: &[u8]) -> Result<(u32, u32), &'static str> {
    if bytes.is_empty() || bytes.len() > MAX_CHARACTER_IMAGE_BYTES {
        return Err("pixel_room.ai_avatar_invalid");
    }
    // Require one complete static PNG; the decoder verifies chunk CRCs and pixel data.
    let mut offset = 8usize;
    let mut ended = false;
    while offset + 12 <= bytes.len() {
        let length = u32::from_be_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .map_err(|_| "pixel_room.ai_avatar_invalid")?,
        ) as usize;
        if length > bytes.len() - offset - 12 {
            return Err("pixel_room.ai_avatar_invalid");
        }
        let kind = &bytes[offset + 4..offset + 8];
        if matches!(kind, b"acTL" | b"fcTL" | b"fdAT") {
            return Err("pixel_room.ai_avatar_invalid");
        }
        offset += length + 12;
        if kind == b"IEND" {
            if length != 0 || offset != bytes.len() {
                return Err("pixel_room.ai_avatar_invalid");
            }
            ended = true;
            break;
        }
    }
    if !ended {
        return Err("pixel_room.ai_avatar_invalid");
    }
    let decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits {
            bytes: 4 * 1024 * 1024,
        },
    );
    let mut reader = decoder
        .read_info()
        .map_err(|_| "pixel_room.ai_avatar_invalid")?;
    let size = (reader.info().width, reader.info().height);
    if !(1..=512).contains(&size.0)
        || !(1..=512).contains(&size.1)
        || reader.info().animation_control.is_some()
    {
        return Err("pixel_room.ai_avatar_invalid");
    }
    let length = reader
        .output_buffer_size()
        .filter(|bytes| *bytes <= 2 * 1024 * 1024)
        .ok_or("pixel_room.ai_avatar_invalid")?;
    let mut output = vec![0; length];
    reader
        .next_frame(&mut output)
        .map_err(|_| "pixel_room.ai_avatar_invalid")?;
    reader
        .finish()
        .map_err(|_| "pixel_room.ai_avatar_invalid")?;
    Ok(size)
}

fn default_appearance() -> Result<&'static DefaultAppearance, &'static str> {
    static DEFAULT: OnceLock<Result<DefaultAppearance, &'static str>> = OnceLock::new();
    DEFAULT
        .get_or_init(parse_default)
        .as_ref()
        .map_err(|error| *error)
}

fn parse_default() -> Result<DefaultAppearance, &'static str> {
    if DEFAULT_PACKAGE.len() > MAX_CHARACTER_PACKAGE_BYTES {
        return Err("pixel_room.default_ai_avatar_invalid");
    }
    let package: Value = serde_json::from_str(DEFAULT_PACKAGE)
        .map_err(|_| "pixel_room.default_ai_avatar_invalid")?;
    if package["format"] != "yichen-pixel-character"
        || package["version"] != 1
        || package["character"]["id"] != DEFAULT_CHARACTER_ID
    {
        return Err("pixel_room.default_ai_avatar_invalid");
    }
    let portable = &package["character"];
    let mut assets = BTreeMap::new();
    let mut image = |value: &Value| -> Result<Value, &'static str> {
        let data = value
            .as_str()
            .and_then(|s| s.strip_prefix("data:image/png;base64,"))
            .ok_or("pixel_room.default_ai_avatar_invalid")?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| "pixel_room.default_ai_avatar_invalid")?;
        let (width, height) = png_size(&bytes)?;
        let digest = hex::encode(Sha256::digest(&bytes));
        let id = digest[..32].to_owned();
        assets.entry(id.clone()).or_insert_with(|| AppearanceAsset {
            id: id.clone(),
            name: format!("xiaochen-{}.png", &id[..12]),
            digest,
            byte_length: bytes.len(),
            created_ms: DEFAULT_ASSET_CREATED_MS,
            default_bytes: Some(bytes.into()),
        });
        Ok(json!({"kind":"asset","assetRef":id,"width":width,"height":height}))
    };
    let mut character = json!({"id":DEFAULT_CHARACTER_ID,"name":portable["name"],"image":image(&portable["image"])?});
    if let Some(directions) = portable["directionImages"].as_object() {
        let mut mapped = serde_json::Map::new();
        for (direction, value) in directions {
            mapped.insert(direction.clone(), image(value)?);
        }
        character["directionImages"] = mapped.into();
    }
    if let Some(animations) = portable["animations"].as_object() {
        let mut mapped = serde_json::Map::new();
        for (action, clip) in animations {
            let mut frames = Vec::new();
            for frame in clip["frames"]
                .as_array()
                .ok_or("pixel_room.default_ai_avatar_invalid")?
            {
                frames.push(image(frame)?);
            }
            let mut mapped_clip = json!({"frames":frames,"frameDurationMs":clip.get("frameMs").cloned().unwrap_or(json!(1000)),"loop":clip.get("playback").is_none_or(|value| value=="loop")});
            if let Some(directions) = clip["directions"].as_object() {
                let mut mapped_directions = serde_json::Map::new();
                for (direction, frames) in directions {
                    let mut mapped_frames = Vec::new();
                    for frame in frames
                        .as_array()
                        .ok_or("pixel_room.default_ai_avatar_invalid")?
                    {
                        mapped_frames.push(image(frame)?);
                    }
                    mapped_directions.insert(direction.clone(), mapped_frames.into());
                }
                mapped_clip["directions"] = mapped_directions.into();
            }
            mapped.insert(action.clone(), mapped_clip);
        }
        character["characterAnimations"] = mapped.into();
    }
    if portable.get("contactPoints").is_some() {
        character["contactPoints"] = portable["contactPoints"].clone();
    }
    Ok(DefaultAppearance { character, assets })
}

pub(super) fn is_default_asset(id: &str) -> Result<bool, &'static str> {
    Ok(default_appearance()?.assets.contains_key(id))
}

pub(super) fn read_default_image(request: &ReadImage) -> Result<Option<Value>, &'static str> {
    lower_hex(&request.asset_id, 32)?;
    let Some(asset) = default_appearance()?.assets.get(&request.asset_id) else {
        return Ok(None);
    };
    if request.max_bytes == 0
        || request.max_bytes > IMAGE_FRAGMENT_BYTES
        || request.byte_offset >= asset.byte_length
    {
        return Err("pixel_room.invalid_payload");
    }
    let bytes = asset
        .default_bytes
        .as_ref()
        .ok_or("pixel_room.default_ai_avatar_invalid")?;
    let end = (request.byte_offset + request.max_bytes).min(bytes.len());
    Ok(Some(
        json!({"asset":asset_metadata(&asset.id,"image/png",&asset.name,asset.byte_length,asset.created_ms),"bytes_base64":Base64UrlUnpadded::encode_string(&bytes[request.byte_offset..end]),"next_byte_offset":if end<bytes.len() {Some(end)} else {None}}),
    ))
}

#[cfg(test)]
#[path = "personal_pixel_ai_avatar_goldens.rs"]
mod goldens;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    const NOW: u64 = 1_900_000_000_000;
    static NEXT: AtomicU64 = AtomicU64::new(1);

    struct Fixture(Source);
    impl Fixture {
        fn new() -> Self {
            Self(Source {
                owner_id: "a".repeat(64),
                owner_name: "Owner A".to_owned(),
                workspace_id: "b".repeat(32),
                directory: std::env::temp_dir().join(format!(
                    "yichen-pixel-ai-avatar-test-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                )),
            })
        }
        fn image(&self, id: &str, width: u32, height: u32) {
            let mut bytes = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut bytes, width, height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header().expect("valid PNG header");
                writer
                    .write_image_data(&vec![255; (width * height * 4) as usize])
                    .expect("pixels");
            }
            open_store(&self.0.directory)
                .expect("store")
                .execute(
                    "INSERT INTO assets VALUES(?1,'image/png','custom.png',?2,?3,?4,NULL)",
                    params![id, bytes.len() as u64, NOW, bytes],
                )
                .expect("existing asset store");
        }
        fn character(&self, id: &str) -> Value {
            json!({"id":"imported-ai-character","ownerId":self.0.owner_id,"name":"Custom AI","image":{"kind":"asset","assetRef":id,"width":2,"height":2}})
        }
        fn choose(
            &self,
            version: &str,
            character: Value,
        ) -> Result<Arc<NativePixelAiAppearance>, &'static str> {
            select_for_source(
                &self.0,
                PixelAiAvatarSelectRequest {
                    person_id: self.0.owner_id.clone(),
                    expected_content_version: version.to_owned(),
                    character_definition: character,
                    mutation_id: "f".repeat(32),
                },
                NOW,
            )
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.0.directory.parent() == Some(std::env::temp_dir().as_path())
                && self.0.directory.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .starts_with("yichen-pixel-ai-avatar-test-")
                })
            {
                let _ = fs::remove_dir_all(&self.0.directory);
            }
        }
    }

    #[test]
    fn raw_appearance_transfer_source_uses_only_the_selected_closure_without_initializing_storage() {
        use crate::server_pixel_room_appearance::NativeAppearanceTransferSource;
        use yichen_contracts::TransferObjectRef;
        use yichen_transfer::core::{CoreError, TransferSource};

        let fixture = Fixture::new();
        let selected = read_for_source(&fixture.0).expect("native default selection");
        let asset = selected.asset_ids().into_iter().next().expect("default asset");
        let metadata = selected.describe_asset(&asset, &"c".repeat(32)).expect("manifest asset");
        let object = TransferObjectRef {
            domain: "pixel.appearance".into(),
            object_id: asset.clone(),
            version: metadata.sha256.clone(),
            binding_generation: 1,
        };
        let mut source = NativeAppearanceTransferSource::new(
            Arc::clone(&selected), &asset, &metadata.owner_member_id, object.clone(),
        ).expect("existing native source");
        assert_eq!(source.describe().unwrap().total_bytes, metadata.byte_length);
        let length = metadata.byte_length.min(32 * 1024) as u32;
        let raw = source.read_chunk(&object, 0, length).expect("exact raw bytes");
        let legacy = selected.read_asset(&asset, 0, length).expect("legacy range");
        assert_eq!(raw, Base64UrlUnpadded::decode_vec(&legacy.bytes_base64).unwrap());
        assert_eq!(source.read_chunk(&object, 0, 0).err(), Some(CoreError::InvalidContract));
        assert_eq!(source.read_chunk(&object, u64::MAX, 1).err(), Some(CoreError::InvalidContract));
        assert_eq!(selected.read_transfer_asset(&"1".repeat(32), 0, 1).err(), Some("remote.resource_not_found"));
        let mut different = object.clone();
        different.binding_generation += 1;
        assert_eq!(source.read_chunk(&different, 0, 1).err(), Some(CoreError::Conflict));
        different.version = "1".repeat(64);
        assert_eq!(NativeAppearanceTransferSource::new(
            selected, &asset, &metadata.owner_member_id, different,
        ).err(), Some(CoreError::Conflict));
        assert!(!fixture.0.directory.exists(), "raw default must not initialize a profile store");
    }

    #[test]
    fn raw_appearance_transfer_source_preserves_legacy_cap_and_rejects_a_changed_selection() {
        use crate::server_pixel_room_appearance::NativeAppearanceTransferSource;
        use yichen_contracts::TransferObjectRef;
        use yichen_transfer::core::{CoreError, TransferSource};

        let fixture = Fixture::new();
        let asset = "1".repeat(32);
        let private = "2".repeat(32);
        fixture.image(&private, 2, 2);
        let mut state = 7u32;
        let pixels: Vec<u8> = (0..256 * 256 * 4).map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        }).collect();
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 256, 256);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&pixels).unwrap();
        }
        let length = SERVER_PIXEL_ROOM_ASSET_READ_RANGE_MAX_BYTES + 1;
        assert!(bytes.len() > length as usize && bytes.len() < MAX_CHARACTER_IMAGE_BYTES);
        let connection = open_store(&fixture.0.directory).unwrap();
        connection.execute(
            "INSERT INTO assets VALUES(?1,'image/png','synthetic.png',?2,?3,?4,NULL)",
            params![asset, bytes.len() as u64, NOW, bytes],
        ).unwrap();
        let default = read_for_source(&fixture.0).unwrap();
        let mut character = fixture.character(&asset);
        character["image"]["width"] = json!(256);
        character["image"]["height"] = json!(256);
        let selected = fixture.choose(&default.content_version, character.clone()).unwrap();
        let metadata = selected.describe_asset(&asset, &"c".repeat(32)).unwrap();
        assert_eq!(metadata.sha256, hex::encode(Sha256::digest(&bytes)));
        assert_eq!(selected.read_asset(&asset, 0, length).err(), Some("remote.capability_arguments_invalid"));
        assert_eq!(selected.read_transfer_asset(&asset, 0, length).unwrap(), bytes[..length as usize]);
        assert_eq!(selected.read_transfer_asset(&private, 0, 1).err(), Some("remote.resource_not_found"));
        let object = TransferObjectRef {
            domain: "pixel.appearance".into(), object_id: asset.clone(),
            version: metadata.sha256, binding_generation: 1,
        };
        let mut source = NativeAppearanceTransferSource::new(
            Arc::clone(&selected), &asset, &metadata.owner_member_id, object.clone(),
        ).unwrap();
        assert_eq!(source.read_chunk(&object, 0, length).unwrap(), bytes[..length as usize]);
        character["name"] = json!("Changed selection");
        fixture.choose(&selected.content_version, character).unwrap();
        assert_eq!(source.describe().err(), Some(CoreError::Conflict));
        assert_eq!(source.read_chunk(&object, 0, 1).err(), Some(CoreError::Conflict));
    }

    #[test]
    fn default_is_available_without_storage_and_identical_across_authenticated_owners() {
        let fixture = Fixture::new();
        let first = read_for_source(&fixture.0).expect("default selection");
        assert!(first.default_selected);
        assert_eq!(first.character["id"], DEFAULT_CHARACTER_ID);
        assert_eq!(first.character["ownerId"], fixture.0.owner_id);
        assert_eq!(
            first.character["characterAnimations"]
                .as_object()
                .expect("actions")
                .len(),
            7
        );
        assert_eq!(
            first.character["directionImages"]
                .as_object()
                .expect("directions")
                .len(),
            4
        );
        assert!(
            !fixture.0.directory.exists(),
            "reading the default must not create an identity store"
        );
        let mut other_source = fixture.0.clone();
        other_source.owner_id = "c".repeat(64);
        other_source.workspace_id = "d".repeat(32);
        let other = default_for_source(&other_source).expect("another owner default");
        assert_eq!(first.content_version, other.content_version);
        assert_eq!(first.asset_ids(), other.asset_ids());
        assert_eq!(other.character["ownerId"], other_source.owner_id);
        let asset = first.asset_ids().into_iter().next().expect("PNG closure");
        let metadata = first
            .describe_asset(&asset, &"e".repeat(32))
            .expect("metadata");
        let range = first
            .read_asset(&asset, 0, 32 * 1024)
            .expect("read default PNG");
        assert!(range.next_byte_offset <= metadata.byte_length);
        assert_eq!(
            first.read_asset(&"1".repeat(32), 0, 4).err(),
            Some("remote.resource_not_found")
        );
    }

    #[test]
    fn legacy_default_read_keeps_the_old_store_unchanged_and_rejects_future_or_broken_stores() {
        let fixture = Fixture::new();
        fixture.image(&"1".repeat(32), 2, 2);
        let connection = open_store(&fixture.0.directory).expect("store");
        let mut old_world = default_world(&fixture.0).expect("old world fixture");
        old_world["schemaVersion"] = json!(2);
        let encoded = old_world.to_string();
        connection
            .execute("INSERT INTO documents VALUES('published',4,?1)", [&encoded])
            .expect("old published world");
        connection.execute_batch(
            "DROP TABLE ai_avatar_selection;
            ALTER TABLE world_uploads ADD COLUMN migration_id TEXT;
            CREATE TABLE migration (id INTEGER PRIMARY KEY, migration_id TEXT NOT NULL, complete INTEGER NOT NULL);
            CREATE TABLE migration_documents (channel TEXT PRIMARY KEY, migration_id TEXT NOT NULL, world_json TEXT NOT NULL);
            PRAGMA user_version=1;",
        ).expect("actual legacy selection-free schema");
        let appearance = read_for_source(&fixture.0).expect("readonly legacy default");
        assert!(appearance.default_selected);
        assert_eq!(appearance.character["id"], DEFAULT_CHARACTER_ID);
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .expect("unchanged legacy version"),
            1
        );
        assert_eq!(
            connection
                .query_row("SELECT world_json FROM documents", [], |row| row
                    .get::<_, String>(0))
                .expect("unchanged old world"),
            encoded
        );
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM assets", [], |row| row
                    .get::<_, u32>(0))
                .expect("old assets remain"),
            1
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE name='ai_avatar_selection'",
                    [],
                    |row| row.get::<_, u32>(0)
                )
                .expect("no initialization"),
            0
        );
        connection
            .execute_batch("PRAGMA user_version=7;")
            .expect("future store fixture");
        assert_eq!(
            read_for_source(&fixture.0).err(),
            Some("pixel_room.future_version")
        );
        connection
            .execute_batch("PRAGMA user_version=3;")
            .expect("broken current store fixture");
        assert_eq!(
            read_for_source(&fixture.0).err(),
            Some("pixel_room.storage_failed")
        );
    }

    #[test]
    fn selection_is_native_only_persistent_and_does_not_replace_the_owner_avatar_or_layout() {
        let fixture = Fixture::new();
        let asset = "1".repeat(32);
        let private_asset = "2".repeat(32);
        fixture.image(&asset, 2, 2);
        fixture.image(&private_asset, 2, 2);
        let original = default_world(&fixture.0).expect("personal original");
        let connection = open_store(&fixture.0.directory).expect("store");
        connection
            .execute(
                "INSERT INTO documents VALUES('published',0,?1)",
                [original.to_string()],
            )
            .expect("existing world");
        let default = read_for_source(&fixture.0).expect("read default");
        let selected = fixture
            .choose(&default.content_version, fixture.character(&asset))
            .expect("native selection");
        assert!(!selected.default_selected);
        assert_eq!(selected.character["image"]["assetRef"], asset);
        assert_ne!(selected.content_version, default.content_version);
        assert_eq!(
            read_for_source(&fixture.0)
                .expect("reopened selection")
                .content_version,
            selected.content_version
        );
        assert_eq!(
            connection
                .query_row("SELECT world_json FROM documents", [], |row| row
                    .get::<_, String>(0))
                .expect("unchanged native document"),
            original.to_string()
        );
        assert_eq!(
            selected.read_asset(&private_asset, 0, 4).err(),
            Some("remote.resource_not_found")
        );
        assert!(!is_room_action(
            "system.pixel_room",
            "pixel_room.ai_avatar_select"
        ));
        assert!(is_room_action(
            "system.pixel_room",
            "pixel_room.ai_avatar_read"
        ));
        let mut connection = open_store(&fixture.0.directory).expect("GC store");
        let tx = connection.transaction().expect("GC");
        gc_assets(&tx, NOW + 2 * UNREFERENCED_ASSET_GRACE_MS)
            .expect("selection is a live reference");
        tx.commit().expect("commit");
        assert_eq!(
            connection
                .query_row(
                    "SELECT lease_expires_ms FROM assets WHERE asset_id=?1",
                    [&asset],
                    |row| row.get::<_, Option<u64>>(0)
                )
                .expect("retained selected PNG"),
            None
        );
    }

    #[test]
    fn stale_selection_foreign_owner_wrong_canvas_and_non_png_sources_fail_without_replacement() {
        let fixture = Fixture::new();
        let asset = "1".repeat(32);
        fixture.image(&asset, 2, 2);
        let default = read_for_source(&fixture.0).expect("default");
        let mut foreign = fixture.character(&asset);
        foreign["ownerId"] = json!("c".repeat(64));
        assert_eq!(
            fixture.choose(&default.content_version, foreign).err(),
            Some("pixel_room.source_owner_mismatch")
        );
        let mut wrong_canvas = fixture.character(&asset);
        wrong_canvas["image"]["width"] = json!(3);
        assert_eq!(
            fixture.choose(&default.content_version, wrong_canvas).err(),
            Some("pixel_room.ai_avatar_invalid")
        );
        let mut url = fixture.character(&asset);
        url["image"] = json!({"kind":"atlas","url":"/pixel-room/custom.png","width":2,"height":2,"columns":1,"rows":1,"column":0,"row":0});
        assert_eq!(
            fixture.choose(&default.content_version, url).err(),
            Some("pixel_room.ai_avatar_invalid")
        );
        assert_eq!(
            fixture
                .choose(&"0".repeat(64), fixture.character(&asset))
                .err(),
            Some("pixel_room.ai_avatar_revision_conflict")
        );
        assert_eq!(
            read_for_source(&fixture.0)
                .expect("still default")
                .content_version,
            default.content_version
        );
        assert_eq!(
            png_size(b"not a PNG").err(),
            Some("pixel_room.ai_avatar_invalid")
        );
    }

    #[test]
    fn additive_selection_migration_preserves_existing_documents_and_assets() {
        let fixture = Fixture::new();
        fixture.image(&"1".repeat(32), 2, 2);
        let connection = open_store(&fixture.0.directory).expect("store");
        connection
            .execute(
                "INSERT INTO documents VALUES('draft',7,'unchanged existing fixture')",
                [],
            )
            .expect("existing draft");
        shared::restore_schema4_fixture(&connection);
        connection
            .execute_batch("DROP TABLE ai_avatar_selection; DROP TABLE beichen_placement; PRAGMA user_version=2;")
            .expect("previous release store");
        drop(connection);
        let upgraded = open_store(&fixture.0.directory).expect("additive upgrade");
        assert_eq!(
            upgraded
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .expect("schema"),
            5
        );
        assert_eq!(
            upgraded
                .query_row("SELECT world_json FROM documents", [], |row| row
                    .get::<_, String>(0))
                .expect("retained draft"),
            "unchanged existing fixture"
        );
        assert_eq!(
            upgraded
                .query_row("SELECT count(*) FROM assets", [], |row| row
                    .get::<_, u32>(0))
                .expect("retained assets"),
            1
        );
        assert_eq!(
            upgraded
                .query_row("SELECT count(*) FROM ai_avatar_selection", [], |row| row
                    .get::<_, u32>(0))
                .expect("independent default"),
            0
        );
    }
}
