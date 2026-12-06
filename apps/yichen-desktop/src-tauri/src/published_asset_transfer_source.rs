//! Immutable raw bytes from the original native published-world asset closure.
//! Current session/export/source authority remains in the transfer composition.
use std::sync::Arc;

use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ServerPixelRoomAssetKind, ServerPixelRoomAssetMetadata, ServerPixelRoomAssetPurpose,
    ServerPixelRoomAssetState, TRANSFER_CHUNK_BYTES, TransferObjectRef,
};
use yichen_server::PixelRoomPublishedWorld;
use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};

use super::{PublishedRoomSnapshot, open_published_store};
use crate::personal_pixel_room::IMAGE_MAX_BYTES;

const DOMAIN: &str = "pixel.published_asset";

pub(crate) struct PublishedAssetTransferSource {
    publication: Arc<PublishedRoomSnapshot>,
    asset: ServerPixelRoomAssetMetadata,
    object: TransferObjectRef,
    bytes: Box<[u8]>,
}

impl PublishedAssetTransferSource {
    pub(crate) fn capture(
        publication: Arc<PublishedRoomSnapshot>,
        asset_id: &str,
        owner_member_id: &str,
    ) -> Result<Self, CoreError> {
        if owner_member_id.len() != 32
            || !owner_member_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(CoreError::InvalidContract);
        }
        if publication.world.owner_person_id() != publication.source.owner_id
            || publication.world.personal_workspace_id() != publication.source.workspace_id
        {
            return Err(CoreError::Revoked);
        }
        publication
            .require_asset(asset_id)
            .map_err(map_capture_error)?;
        let mut metadata = publication
            .asset_metadata
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let connection =
            open_published_store(&publication.source.directory).map_err(map_capture_error)?;
        // The one SQL row is a coherent snapshot; invalid sizes never materialize a Rust BLOB.
        let (mime_type, display_name, total_bytes, created_ms, bytes) = connection
            .query_row(
                "SELECT mime_type,display_name,total_bytes,created_ms,
                 CASE WHEN total_bytes BETWEEN 1 AND ?2 AND length(bytes)=total_bytes
                      THEN bytes ELSE NULL END
                 FROM assets WHERE asset_id=?1",
                params![asset_id, IMAGE_MAX_BYTES as u64],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, u64>(2)?,
                        row.get::<_, u64>(3)?,
                        row.get::<_, Option<Vec<u8>>>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|_| CoreError::StorageUnavailable)?
            .ok_or(CoreError::SourceUnavailable)?;
        let bytes = bytes.ok_or(CoreError::Integrity)?;
        if bytes.len() as u64 != total_bytes {
            return Err(CoreError::Integrity);
        }
        let asset = ServerPixelRoomAssetMetadata {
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
        asset.validate().map_err(|_| CoreError::Integrity)?;
        if let Some(previous) = metadata.get(asset_id) {
            let mut previous = previous.clone();
            previous.owner_member_id = owner_member_id.to_owned();
            if previous != asset {
                return Err(CoreError::Conflict);
            }
        }
        let object = object_for(&publication.world, &asset)?;
        if metadata.len() >= 512 && !metadata.contains_key(asset_id) {
            metadata.clear();
        }
        metadata.insert(asset_id.to_owned(), asset.clone());
        drop(metadata);
        Ok(Self {
            publication,
            asset,
            object,
            bytes: bytes.into_boxed_slice(),
        })
    }

    pub(crate) fn asset(&self) -> &ServerPixelRoomAssetMetadata {
        &self.asset
    }

    pub(crate) fn publication(&self) -> &PixelRoomPublishedWorld {
        &self.publication.world
    }

    pub(crate) fn object(&self) -> &TransferObjectRef {
        &self.object
    }
}

impl TransferSource for PublishedAssetTransferSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot {
            object: self.object.clone(),
            total_bytes: self.asset.byte_length,
        })
    }

    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if object != &self.object {
            return Err(CoreError::Conflict);
        }
        if length == 0 || length > TRANSFER_CHUNK_BYTES {
            return Err(CoreError::InvalidContract);
        }
        let end = offset
            .checked_add(u64::from(length))
            .filter(|end| *end <= self.asset.byte_length)
            .ok_or(CoreError::InvalidContract)?;
        let start = usize::try_from(offset).map_err(|_| CoreError::InvalidContract)?;
        let end = usize::try_from(end).map_err(|_| CoreError::InvalidContract)?;
        self.bytes
            .get(start..end)
            .map(<[u8]>::to_vec)
            .ok_or(CoreError::Integrity)
    }
}

fn object_for(
    publication: &PixelRoomPublishedWorld,
    asset: &ServerPixelRoomAssetMetadata,
) -> Result<TransferObjectRef, CoreError> {
    let encoded = serde_json::to_vec(&(
        DOMAIN,
        publication.owner_person_id(),
        publication.personal_workspace_id(),
        &asset.asset_id,
    ))
    .map_err(|_| CoreError::InvalidContract)?;
    let object = TransferObjectRef {
        domain: DOMAIN.to_owned(),
        object_id: hex::encode(Sha256::digest(encoded)),
        version: asset.sha256.clone(),
        binding_generation: 1,
    };
    object.validate().map_err(|_| CoreError::InvalidContract)?;
    Ok(object)
}

fn map_capture_error(error: &'static str) -> CoreError {
    match error {
        "remote.resource_not_found"
        | "pixel_room.asset_not_found"
        | "pixel_room.published_source_unavailable" => CoreError::SourceUnavailable,
        "identity.authentication_required"
        | "identity.context_changed"
        | "pixel_room.source_owner_mismatch" => CoreError::Revoked,
        "pixel_room.storage_corrupt" | "pixel_room.storage_invalid" => CoreError::Integrity,
        "pixel_room.future_version" => CoreError::UnsupportedVersion,
        _ => CoreError::StorageUnavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use rusqlite::Connection;
    use serde_json::json;

    use crate::personal_pixel_room::{Source, default_world, open_store};

    const NOW: u64 = 1_900_000_000_000;
    const BYTES: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    struct Fixture {
        root: PathBuf,
        source: Source,
        asset_id: String,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-published-asset-source-test-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).expect("owned fixture root");
            let fixture = Self {
                source: Source {
                    owner_id: "a".repeat(64),
                    owner_name: "Native owner".to_owned(),
                    workspace_id: "b".repeat(32),
                    directory: root.join("pixel-room"),
                },
                root,
                asset_id: "1".repeat(32),
            };
            let connection = open_store(&fixture.source.directory).expect("original native store");
            for id in [&fixture.asset_id, &"2".repeat(32)] {
                connection
                    .execute(
                        "INSERT INTO assets VALUES(?1,'image/png','material.png',?2,?3,?4,NULL)",
                        params![id, BYTES.len() as u64, NOW, BYTES],
                    )
                    .expect("original native image row");
            }
            let mut world = default_world(&fixture.source).expect("native world");
            world["revision"] = json!(3);
            world["avatars"][0]["image"] = json!({
                "kind": "asset", "assetRef": fixture.asset_id, "width": 24, "height": 48,
            });
            connection
                .execute(
                    "INSERT INTO documents VALUES('published',3,?1)",
                    [world.to_string()],
                )
                .expect("original published world");
            let mut draft = world;
            draft["revision"] = json!(4);
            draft["avatars"][0]["image"]["assetRef"] = json!("2".repeat(32));
            connection
                .execute(
                    "INSERT INTO documents VALUES('draft',4,?1)",
                    [draft.to_string()],
                )
                .expect("separate private draft");
            fixture
        }

        fn publication(&self) -> Arc<PublishedRoomSnapshot> {
            super::super::load_publication(&self.source).expect("original publication snapshot")
        }

        fn store(&self) -> Connection {
            Connection::open(self.source.directory.join("room.sqlite3"))
                .expect("owned existing fixture store")
        }

        fn capture(&self) -> PublishedAssetTransferSource {
            PublishedAssetTransferSource::capture(
                self.publication(),
                &self.asset_id,
                &"c".repeat(32),
            )
            .expect("captured native published image")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.root.parent() == Some(std::env::temp_dir().as_path())
                && self.root.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .starts_with("yichen-published-asset-source-test-")
                })
            {
                let _ = fs::remove_dir_all(&self.root);
            }
        }
    }

    #[test]
    fn capture_uses_original_published_material_metadata_and_digest_cache() {
        let fixture = Fixture::new();
        let publication = fixture.publication();
        let source = PublishedAssetTransferSource::capture(
            Arc::clone(&publication), &fixture.asset_id, &"c".repeat(32),
        ).expect("capture the exact retained native snapshot");
        assert_eq!(source.publication().owner_person_id(), fixture.source.owner_id);
        assert_eq!(source.publication().revision(), 3);
        assert_eq!(source.asset().asset_id, fixture.asset_id);
        assert_eq!(source.asset().owner_member_id, "c".repeat(32));
        assert_eq!(source.asset().purpose, ServerPixelRoomAssetPurpose::Material);
        assert_eq!(source.asset().sha256, hex::encode(Sha256::digest(BYTES)));
        let metadata = publication.asset_metadata.lock().expect("original metadata map");
        assert_eq!(metadata.get(&fixture.asset_id), Some(source.asset()));
        assert_eq!(metadata.len(), 1);
        let snapshot = source.describe().expect("standard snapshot");
        assert_eq!(snapshot.object, *source.object());
        assert_eq!(snapshot.total_bytes, BYTES.len() as u64);
        assert_eq!(snapshot.object.domain, DOMAIN);
        assert_ne!(snapshot.object.domain, "pixel.appearance");
    }

    #[test]
    fn unpublished_rows_and_wrong_native_owner_are_not_capture_sources() {
        let fixture = Fixture::new();
        assert_eq!(
            PublishedAssetTransferSource::capture(
                fixture.publication(),
                &"2".repeat(32),
                &"c".repeat(32),
            )
            .err(),
            Some(CoreError::SourceUnavailable)
        );
        assert_eq!(
            PublishedAssetTransferSource::capture(
                fixture.publication(),
                &fixture.asset_id,
                "renderer-owner",
            )
            .err(),
            Some(CoreError::InvalidContract)
        );
        let publication = fixture.publication();
        let mut wrong_source = fixture.source.clone();
        wrong_source.owner_id = "d".repeat(64);
        let mismatched = Arc::new(PublishedRoomSnapshot {
            source: wrong_source,
            world: publication.world.clone(),
            initial_preset: false,
            asset_metadata: std::sync::Mutex::new(std::collections::BTreeMap::new()),
        });
        assert_eq!(
            PublishedAssetTransferSource::capture(
                mismatched,
                &fixture.asset_id,
                &"c".repeat(32),
            )
            .err(),
            Some(CoreError::Revoked)
        );
    }

    #[test]
    fn chunks_hold_one_immutable_body_after_storage_changes_or_disappears() {
        let fixture = Fixture::new();
        let mut source = fixture.capture();
        let object = source.object().clone();
        let connection = fixture.store();
        connection
            .execute(
                "UPDATE assets SET bytes=?2 WHERE asset_id=?1",
                params![fixture.asset_id, BYTES.iter().rev().copied().collect::<Vec<_>>()],
            )
            .expect("replace fixture row after capture");
        assert_eq!(source.read_chunk(&object, 0, 4).expect("held first chunk"), BYTES[..4]);
        assert_eq!(source.read_chunk(&object, 4, 4).expect("held final chunk"), BYTES[4..]);
        connection
            .execute("DELETE FROM assets WHERE asset_id=?1", [&fixture.asset_id])
            .expect("delete only fixture row");
        assert_eq!(source.read_chunk(&object, 1, 6).expect("no storage reread"), BYTES[1..7]);
        assert_eq!(source.describe().expect("held snapshot").object, object);
    }

    #[test]
    fn range_reads_require_exact_object_and_bounded_complete_ranges() {
        let fixture = Fixture::new();
        let mut source = fixture.capture();
        let object = source.object().clone();
        for changed in [
            TransferObjectRef { domain: "pixel.appearance".into(), ..object.clone() },
            TransferObjectRef { object_id: "f".repeat(64), ..object.clone() },
            TransferObjectRef { version: "f".repeat(64), ..object.clone() },
            TransferObjectRef { binding_generation: 2, ..object.clone() },
        ] {
            assert_eq!(source.read_chunk(&changed, 0, 1), Err(CoreError::Conflict));
        }
        for (offset, length) in [
            (0, 0),
            (0, TRANSFER_CHUNK_BYTES + 1),
            (BYTES.len() as u64, 1),
            (BYTES.len() as u64 - 1, 2),
            (u64::MAX, 1),
        ] {
            assert_eq!(
                source.read_chunk(&object, offset, length),
                Err(CoreError::InvalidContract)
            );
        }
        assert_eq!(source.read_chunk(&object, 7, 1).expect("exact final byte"), BYTES[7..]);
    }

    #[test]
    fn corrupt_size_metadata_or_changed_cached_digest_fail_before_publication() {
        let fixture = Fixture::new();
        let publication = fixture.publication();
        let connection = fixture.store();
        for total in [0, IMAGE_MAX_BYTES as u64 + 1, BYTES.len() as u64 + 1] {
            connection.execute_batch("PRAGMA ignore_check_constraints=ON").expect("owned corrupt fixture");
            connection
                .execute(
                    "UPDATE assets SET total_bytes=?2 WHERE asset_id=?1",
                    params![fixture.asset_id, total],
                )
                .expect("corrupt fixture size");
            assert_eq!(
                PublishedAssetTransferSource::capture(
                    Arc::clone(&publication), &fixture.asset_id, &"c".repeat(32),
                ).err(),
                Some(CoreError::Integrity)
            );
        }
        connection
            .execute(
                "UPDATE assets SET total_bytes=?2 WHERE asset_id=?1",
                params![fixture.asset_id, BYTES.len() as u64],
            )
            .expect("restore fixture size");
        let source = PublishedAssetTransferSource::capture(
            Arc::clone(&publication), &fixture.asset_id, &"c".repeat(32),
        ).expect("capture the exact original metadata map");
        connection
            .execute(
                "UPDATE assets SET bytes=?2 WHERE asset_id=?1",
                params![fixture.asset_id, BYTES.iter().rev().copied().collect::<Vec<_>>()],
            )
            .expect("changed original metadata source");
        assert_eq!(
            PublishedAssetTransferSource::capture(
                publication, &fixture.asset_id, &"d".repeat(32),
            ).err(),
            Some(CoreError::Conflict)
        );
        assert_eq!(source.asset().sha256, hex::encode(Sha256::digest(BYTES)));
    }

    #[test]
    fn content_identity_is_native_owner_scoped_but_not_an_unrelated_world_revision() {
        let fixture = Fixture::new();
        let source = fixture.capture();
        let asset = source.asset();
        let changed_world = |owner: &str, workspace: &str, revision: u64| {
            let mut native_source = fixture.source.clone();
            native_source.owner_id = owner.to_owned();
            native_source.workspace_id = workspace.to_owned();
            let mut world = default_world(&native_source).expect("same native world structure");
            world["revision"] = json!(revision);
            world["avatars"][0]["image"] = json!({
                "kind": "asset", "assetRef": fixture.asset_id, "width": 24, "height": 48,
            });
            PixelRoomPublishedWorld::new(owner, workspace, revision, world.to_string())
                .expect("native publication fact")
        };
        let same_content = changed_world(&fixture.source.owner_id, &fixture.source.workspace_id, 0);
        assert_eq!(object_for(&same_content, asset).expect("valid revision zero"), *source.object());
        for changed in [
            changed_world(&"d".repeat(64), &fixture.source.workspace_id, 3),
            changed_world(&fixture.source.owner_id, &"e".repeat(32), 3),
        ] {
            assert_ne!(object_for(&changed, asset).expect("different native source"), *source.object());
        }
        let mut changed_asset = asset.clone();
        changed_asset.owner_member_id = "f".repeat(32);
        assert_eq!(
            object_for(source.publication(), &changed_asset).expect("member grant is separate"),
            *source.object()
        );
        changed_asset.sha256 = "f".repeat(64);
        assert_ne!(object_for(source.publication(), &changed_asset).expect("changed body"), *source.object());
    }
}
