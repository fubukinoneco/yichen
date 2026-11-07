use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rusqlite::OpenFlags;
use yichen_contracts::{
    SERVER_PIXEL_ROOM_ASSET_READ_RANGE_MAX_BYTES, ServerPixelRoomAssetKind,
    ServerPixelRoomAssetMetadata, ServerPixelRoomAssetPurpose, ServerPixelRoomAssetReadRange,
    ServerPixelRoomAssetState,
};
use yichen_server::PixelRoomPublishedWorld;

use super::*;

pub(crate) type PublicationProvider =
    Arc<dyn Fn(&str) -> Result<Arc<PublishedRoomSnapshot>, &'static str> + Send + Sync>;

/// The provider is installed by the native host, not selected by a remote argument.
pub(crate) fn publication_provider(app: AppHandle) -> PublicationProvider {
    Arc::new(move |expected_owner| {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        if scope.native.owner_person_id != expected_owner
            || scope.profile.person_id().as_str() != expected_owner
        {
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
        let published = load_publication(&source)?;
        let mut projected=(*published).clone();
        projected.world=super::personal_sources::reservation_world(&app,&scope,&published.world)?;
        identity.check_interconnect_scope(&scope)?;
        Ok(Arc::new(projected))
    })
}

#[derive(Clone)]
pub(crate) struct PublishedRoomSnapshot {
    source: Source,
    pub(crate) world: PixelRoomPublishedWorld,
    initial_preset: bool,
    asset_metadata: Arc<Mutex<BTreeMap<String, ServerPixelRoomAssetMetadata>>>,
}

impl PublishedRoomSnapshot {
    pub(crate) fn describe_asset(
        &self,
        asset_id: &str,
        owner_member_id: &str,
    ) -> Result<ServerPixelRoomAssetMetadata, &'static str> {
        self.require_asset(asset_id)?;
        let mut cache = self
            .asset_metadata
            .lock()
            .map_err(|_| "pixel_room.storage_unavailable")?;
        if let Some(asset) = cache.get(asset_id) {
            let mut asset = asset.clone();
            asset.owner_member_id = owner_member_id.to_owned();
            return Ok(asset);
        }
        let connection = open_published_store(&self.source.directory)?;
        let (mime_type, display_name, total_bytes, created_ms, actual_bytes) = connection.query_row(
            "SELECT mime_type,display_name,total_bytes,created_ms,length(bytes) FROM assets WHERE asset_id=?1",
            [asset_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, u64>(2)?, row.get::<_, u64>(3)?, row.get::<_, u64>(4)?)),
        ).optional().map_err(db_error)?.ok_or("pixel_room.asset_not_found")?;
        if total_bytes == 0 || total_bytes > IMAGE_MAX_BYTES as u64 || actual_bytes != total_bytes {
            return Err("pixel_room.storage_corrupt");
        }
        let bytes: Vec<u8> = connection
            .query_row(
                "SELECT bytes FROM assets WHERE asset_id=?1",
                [asset_id],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        let metadata = ServerPixelRoomAssetMetadata {
            asset_id: asset_id.to_owned(),
            owner_member_id: owner_member_id.to_owned(),
            purpose: ServerPixelRoomAssetPurpose::Material,
            asset_kind: ServerPixelRoomAssetKind::Image,
            mime_type,
            display_name,
            byte_length: total_bytes,
            sha256: hex::encode(Sha256::digest(&bytes)),
            state: ServerPixelRoomAssetState::Ready,
            created_at_unix_ms: created_ms,
            updated_at_unix_ms: created_ms,
        };
        metadata
            .validate()
            .map_err(|_| "pixel_room.storage_corrupt")?;
        // Cache bounded metadata/digests, never whole image blobs.
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(asset_id.to_owned(), metadata.clone());
        Ok(metadata)
    }

    pub(crate) fn read_asset(
        &self,
        asset_id: &str,
        byte_offset: u64,
        max_bytes: u32,
    ) -> Result<ServerPixelRoomAssetReadRange, &'static str> {
        self.require_asset(asset_id)?;
        if max_bytes == 0 || max_bytes > SERVER_PIXEL_ROOM_ASSET_READ_RANGE_MAX_BYTES {
            return Err("remote.capability_arguments_invalid");
        }
        let connection = open_published_store(&self.source.directory)?;
        let total: u64 = connection
            .query_row(
                "SELECT total_bytes FROM assets WHERE asset_id=?1",
                [asset_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?
            .ok_or("pixel_room.asset_not_found")?;
        if total == 0 || total > IMAGE_MAX_BYTES as u64 || byte_offset > total {
            return Err("remote.capability_arguments_invalid");
        }
        let bytes: Vec<u8> = connection.query_row(
            "SELECT substr(bytes,?2,?3) FROM assets WHERE asset_id=?1 AND length(bytes)=total_bytes",
            params![asset_id, sql_number(byte_offset + 1)?, max_bytes], |row| row.get(0),
        ).optional().map_err(db_error)?.ok_or("pixel_room.storage_corrupt")?;
        let end = byte_offset + bytes.len() as u64;
        if end > total || (bytes.is_empty() && byte_offset < total) {
            return Err("pixel_room.storage_corrupt");
        }
        let range = ServerPixelRoomAssetReadRange {
            asset_id: asset_id.to_owned(),
            byte_offset,
            bytes_base64: Base64UrlUnpadded::encode_string(&bytes),
            next_byte_offset: end,
            eof: end == total,
        };
        range.validate().map_err(|_| "pixel_room.storage_corrupt")?;
        Ok(range)
    }

    fn require_asset(&self, asset_id: &str) -> Result<(), &'static str> {
        if !self.world.contains_asset(asset_id) {
            Err("remote.resource_not_found")
        } else {
            Ok(())
        }
    }
}

pub(super) fn load_publication(source: &Source) -> Result<Arc<PublishedRoomSnapshot>, &'static str> {
    static CACHE: OnceLock<Mutex<BTreeMap<PathBuf, Arc<PublishedRoomSnapshot>>>> = OnceLock::new();
    let connection = existing_published_store(&source.directory)?;
    let position = beichen_position::stored_position(connection.as_ref())?.map(|(position, _)| position);
    let revision: Option<u64> = connection
        .as_ref()
        .map(|connection| {
            connection
                .query_row(
                    "SELECT revision FROM documents WHERE channel='published'",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_error)
        })
        .transpose()?
        .flatten();
    let initial_preset = revision.is_none();
    let revision = revision.unwrap_or(0);
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .map_err(|_| "pixel_room.storage_unavailable")?;
    if let Some(snapshot) = cache.get(&source.directory) {
        if snapshot.initial_preset == initial_preset
            && snapshot.world.revision() == revision
            && snapshot.world.owner_person_id() == source.owner_id
            && snapshot.world.personal_workspace_id() == source.workspace_id
            && snapshot.world.stored_owner_beichen_position() == position.as_ref()
        {
            return Ok(Arc::clone(snapshot));
        }
    }
    let (stored_revision, encoded): (u64, String) = if initial_preset {
        // This is the normal native owner's initial published representation, not a guest fallback.
        (
            0,
            serde_json::to_string(&default_world(source)?)
                .map_err(|_| "pixel_room.storage_corrupt")?,
        )
    } else {
        connection
            .as_ref()
            .ok_or("pixel_room.published_source_unavailable")?
            .query_row(
                "SELECT revision,world_json FROM documents WHERE channel='published'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db_error)?
            .ok_or("pixel_room.published_source_unavailable")?
    };
    let world = PixelRoomPublishedWorld::new(
        &source.owner_id,
        &source.workspace_id,
        stored_revision,
        encoded,
    )
    .map_err(|_| "pixel_room.storage_corrupt")?
    .with_owner_beichen_position(position);
    shared::require_published_source(source, world.world())?;
    let snapshot = Arc::new(PublishedRoomSnapshot {
        source: source.clone(),
        world,
        initial_preset,
        asset_metadata: Arc::new(Mutex::new(BTreeMap::new())),
    });
    // At most four source profiles are retained after an authenticated owner changes.
    if cache.len() >= 4 && !cache.contains_key(&source.directory) {
        cache.clear();
    }
    cache.insert(source.directory.clone(), Arc::clone(&snapshot));
    Ok(snapshot)
}

fn open_published_store(directory: &Path) -> Result<Connection, &'static str> {
    existing_published_store(directory)?.ok_or("pixel_room.published_source_unavailable")
}

pub(super) fn existing_published_store(directory: &Path) -> Result<Option<Connection>, &'static str> {
    for (path, is_directory) in [
        (directory.to_path_buf(), true),
        (directory.join("room.sqlite3"), false),
    ] {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("pixel_room.published_source_unavailable"),
        };
        if metadata.file_type().is_symlink()
            || is_reparse_point(&metadata)
            || metadata.is_dir() != is_directory
        {
            return Err("pixel_room.storage_invalid");
        }
    }
    let connection = Connection::open_with_flags(
        directory.join("room.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|_| "pixel_room.published_source_unavailable")?;
    connection
        .busy_timeout(Duration::from_millis(500))
        .map_err(db_error)?;
    let version: u32 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(db_error)?;
    if version > 6 {
        return Err("pixel_room.future_version");
    }
    if !(2..=6).contains(&version) {
        return Err("pixel_room.published_source_unavailable");
    }
    Ok(Some(connection))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const NOW: u64 = 1_900_000_000_000;
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    struct Fixture {
        root: PathBuf,
        source: Source,
    }
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-room-publication-test-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).expect("owned root");
            Self {
                source: Source {
                    owner_id: "a".repeat(64),
                    owner_name: "Source A".to_owned(),
                    workspace_id: "b".repeat(32),
                    directory: root.join("pixel-room"),
                },
                root,
            }
        }
        fn store(&self) -> Connection {
            open_store(&self.source.directory).expect("normal native store")
        }
        fn save(&self, connection: &Connection, channel: &str, revision: u64, world: &Value) {
            connection.execute("INSERT INTO documents VALUES(?1,?2,?3) ON CONFLICT(channel) DO UPDATE SET revision=excluded.revision,world_json=excluded.world_json", params![channel, revision, world.to_string()]).expect("native document");
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.root.parent() == Some(std::env::temp_dir().as_path())
                && self.root.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .starts_with("yichen-room-publication-test-")
                })
            {
                let _ = fs::remove_dir_all(&self.root);
            }
        }
    }

    #[test]
    fn fresh_and_draft_only_sources_use_the_same_native_initial_publication_without_writes() {
        let fixture = Fixture::new();
        let preset = default_world(&fixture.source).expect("normal native initial source");
        let fresh = load_publication(&fixture.source).expect("fresh source");
        assert_eq!(fresh.world.world(), &preset);
        assert!(
            !fixture.source.directory.exists(),
            "remote read must not initialize a database"
        );
        let connection = fixture.store();
        let mut draft = preset.clone();
        draft["revision"] = json!(9);
        draft["name"] = json!("Private uncommitted draft");
        fixture.save(&connection, "draft", 9, &draft);
        let draft_only =
            load_publication(&fixture.source).expect("initial published representation");
        assert_eq!(draft_only.world.world(), &preset);
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM documents WHERE channel='published'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .expect("read rows"),
            0
        );
        let mut published = preset;
        published["revision"] = json!(2);
        published["name"] = json!("Published owner room");
        fixture.save(&connection, "published", 2, &published);
        let actual = load_publication(&fixture.source).expect("formal source");
        assert_eq!(actual.world.world(), &published);
        assert_eq!(actual.world.revision(), 2);
        assert!(Arc::ptr_eq(
            &actual,
            &load_publication(&fixture.source).expect("cached source")
        ));
        assert_eq!(
            connection
                .query_row(
                    "SELECT world_json FROM documents WHERE channel='draft'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .expect("draft retained"),
            draft.to_string()
        );
    }

    #[test]
    fn only_published_asset_closure_is_readable_and_ranges_keep_the_binary_resource_contract() {
        let fixture = Fixture::new();
        let connection = fixture.store();
        let live = "1".repeat(32);
        let private = "2".repeat(32);
        let bytes = [0x89_u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        for id in [&live, &private] {
            connection
                .execute(
                    "INSERT INTO assets VALUES(?1,'image/png','image.png',?2,?3,?4,NULL)",
                    params![id, bytes.len() as u64, NOW, bytes.as_slice()],
                )
                .expect("image");
        }
        let mut published = default_world(&fixture.source).expect("source");
        published["revision"] = json!(3);
        published["avatars"][0]["image"] =
            json!({"kind":"asset","assetRef":live,"width":24,"height":48});
        let mut draft = published.clone();
        draft["revision"] = json!(4);
        draft["avatars"][0]["image"]["assetRef"] = json!(private);
        fixture.save(&connection, "published", 3, &published);
        fixture.save(&connection, "draft", 4, &draft);
        let source = load_publication(&fixture.source).expect("published source");
        let metadata = source
            .describe_asset(&live, &"c".repeat(32))
            .expect("published image metadata");
        assert_eq!(metadata.sha256, hex::encode(Sha256::digest(bytes)));
        assert_eq!(metadata.byte_length, bytes.len() as u64);
        assert_eq!(
            source
                .describe_asset(&private, &"c".repeat(32))
                .expect_err("draft image is private"),
            "remote.resource_not_found"
        );
        assert_eq!(
            source
                .read_asset(&private, 0, 4)
                .expect_err("draft bytes are private"),
            "remote.resource_not_found"
        );
        let first = source.read_asset(&live, 0, 4).expect("first range");
        assert_eq!(first.next_byte_offset, 4);
        assert!(!first.eof);
        let final_range = source.read_asset(&live, 4, 64).expect("last range");
        assert_eq!(final_range.next_byte_offset, 8);
        assert!(final_range.eof);
        assert_eq!(
            Base64UrlUnpadded::decode_vec(&first.bytes_base64).expect("range bytes"),
            bytes[..4]
        );
        assert_eq!(
            source.read_asset(&live, 9, 4).expect_err("invalid offset"),
            "remote.capability_arguments_invalid"
        );
        published["revision"] = json!(5);
        published["avatars"][0]["image"] = draft["avatars"][0]["image"].clone();
        fixture.save(&connection, "published", 5, &published);
        assert_eq!(
            load_publication(&fixture.source)
                .expect("updated source")
                .read_asset(&live, 0, 4)
                .expect_err("removed reference cannot be read"),
            "remote.resource_not_found"
        );
    }

    #[test]
    fn existing_corrupt_future_retired_or_wrong_owner_sources_fail_closed_without_migration() {
        let fixture = Fixture::new();
        let connection = fixture.store();
        connection
            .execute_batch("PRAGMA user_version=7")
            .expect("future marker");
        assert_eq!(
            load_publication(&fixture.source).err(),
            Some("pixel_room.future_version")
        );
        connection
            .execute_batch("PRAGMA user_version=1")
            .expect("old marker");
        assert_eq!(
            load_publication(&fixture.source).err(),
            Some("pixel_room.published_source_unavailable")
        );
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .expect("unchanged version"),
            1
        );
        connection
            .execute_batch("PRAGMA user_version=2")
            .expect("normal version");
        let mut other_owner = default_world(&fixture.source).expect("source");
        other_owner["ownerId"] = json!("d".repeat(64));
        fixture.save(&connection, "published", 0, &other_owner);
        assert_eq!(
            load_publication(&fixture.source).err(),
            Some("pixel_room.storage_corrupt")
        );
        connection
            .execute(
                "UPDATE documents SET world_json='not-json' WHERE channel='published'",
                [],
            )
            .expect("corrupt row");
        assert_eq!(
            load_publication(&fixture.source).err(),
            Some("pixel_room.storage_corrupt")
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT world_json FROM documents WHERE channel='published'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .expect("untouched row"),
            "not-json"
        );
    }
}
