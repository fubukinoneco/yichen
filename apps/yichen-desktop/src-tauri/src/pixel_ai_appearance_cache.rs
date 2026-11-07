use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{IdempotencyContext, IdempotencyResultOrigin, ServerPixelRoomAssetMetadata};

pub(crate) const PART_BYTES: usize = 16 * 1024;
pub(crate) const MANIFEST_MAX_BYTES: usize = 512 * 1024;
const CACHE_MAX_BYTES: u64 = 256 * 1024 * 1024;

#[path = "appearance_transfer_domain.rs"]
mod unified_transfer;
pub(crate) use unified_transfer::{AppearanceTransferPreparation, AppearanceTransferSink, AppearanceBlobSource, AppearanceReceiptLookup, AppearanceCommitFence, AppearanceReceiverIntake};
pub(crate) use unified_transfer::{AppearanceUploadPreparationSource, AppearancePublishedSourceBinding,
    AppearanceExpiredTaskEvidence, AppearanceReceiverConnection, AppearanceRetirementReceipt};
#[path = "appearance_personal_transfer_domain.rs"]
mod personal_transfer;
pub(crate) use personal_transfer::{PersonalAppearanceManifest, PersonalAppearanceSink,PersonalAppearanceReceiverIntake};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppearanceManifest {
    pub character: Value,
    pub assets: Vec<ServerPixelRoomAssetMetadata>,
}

impl AppearanceManifest {
    pub fn validate(&self, version: &str, person_id: &str) -> Result<(), &'static str> {
        if self.character["ownerId"] != person_id
            || yichen_server::compute_pixel_ai_appearance_version(&self.character, &self.assets)
                .map_err(|_| "pixel_room.appearance_invalid")?
                != version
        {
            return Err("pixel_room.appearance_invalid");
        }
        Ok(())
    }
    pub fn encoded(&self) -> Result<String, &'static str> {
        let value = serde_json::to_string(self).map_err(|_| "pixel_room.appearance_invalid")?;
        if value.len() > MANIFEST_MAX_BYTES {
            return Err("pixel_room.appearance_invalid");
        }
        Ok(value)
    }
    pub fn asset(&self, id: &str) -> Result<&ServerPixelRoomAssetMetadata, &'static str> {
        self.assets
            .iter()
            .find(|asset| asset.asset_id == id)
            .ok_or("remote.resource_not_found")
    }
}

/// Stored blobs are rendering content only. Every public read still needs external authorization.
#[derive(Clone)]
pub(crate) struct AppearanceCache {
    path: PathBuf,
}

impl AppearanceCache {
    pub fn new(directory: &Path) -> Result<Self, &'static str> {
        fs::create_dir_all(directory).map_err(|_| "pixel_room.appearance_cache_unavailable")?;
        let cache = Self {
            path: directory.join("appearances.sqlite3"),
        };
        for path in [directory, cache.path.as_path()] {
            if let Ok(metadata) = fs::symlink_metadata(path) {
                if metadata.file_type().is_symlink() || reparse_point(&metadata) {
                    return Err("pixel_room.appearance_cache_invalid");
                }
            }
        }
        Ok(cache)
    }
    fn open(&self) -> Result<Connection, &'static str> {
        let mut connection = Connection::open(&self.path).map_err(storage)?;
        connection
            .busy_timeout(Duration::from_millis(500))
            .map_err(storage)?;
        connection.pragma_update(None, "foreign_keys", "ON").map_err(storage)?;
        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(storage)?;
        if version > 5 {
            return Err("pixel_room.appearance_cache_future_version");
        }
        if version < 5 {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage)?;
            // Re-read after acquiring the migration lock: another cold caller
            // may already have added the columns while this connection waited.
            let version: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0)).map_err(storage)?;
            if version > 5 { return Err("pixel_room.appearance_cache_future_version"); }
            if version == 0 {
                tx.execute_batch("
                CREATE TABLE IF NOT EXISTS manifests(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,person TEXT NOT NULL,device TEXT NOT NULL,document TEXT NOT NULL,PRIMARY KEY(scope,member,version));
                CREATE TABLE IF NOT EXISTS active(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,device TEXT NOT NULL,PRIMARY KEY(scope,member));
                CREATE TABLE IF NOT EXISTS manifest_parts(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,part INTEGER NOT NULL,total INTEGER NOT NULL,parts INTEGER NOT NULL,fragment TEXT NOT NULL,PRIMARY KEY(scope,member,version,part));
                CREATE TABLE IF NOT EXISTS received_manifest_parts(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,offset INTEGER NOT NULL,total INTEGER NOT NULL,fragment TEXT NOT NULL,PRIMARY KEY(scope,member,version,offset));
                CREATE TABLE IF NOT EXISTS blobs(digest TEXT PRIMARY KEY,bytes BLOB NOT NULL);
                CREATE TABLE IF NOT EXISTS blob_parts(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,asset TEXT NOT NULL,offset INTEGER NOT NULL,bytes BLOB NOT NULL,PRIMARY KEY(scope,member,version,asset,offset));
                CREATE TABLE IF NOT EXISTS replays(scope TEXT NOT NULL,member TEXT NOT NULL,key TEXT NOT NULL,fingerprint TEXT NOT NULL,response TEXT NOT NULL,created_ms INTEGER NOT NULL,PRIMARY KEY(scope,member,key));
                CREATE TABLE IF NOT EXISTS transfers(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,uploaded_bytes INTEGER NOT NULL,PRIMARY KEY(scope,member,version));
                PRAGMA user_version=1;") .map_err(storage)?;
            }
            if version < 2 { tx.execute_batch(include_str!("appearance_transfer_schema.sql")).map_err(storage)?; }
            if version < 3 { tx.execute_batch(include_str!("appearance_receiver_intake_schema.sql")).map_err(storage)?; }
            if version < 4 { tx.execute_batch(include_str!("appearance_transfer_lifecycle_schema.sql")).map_err(storage)?; }
            if version < 5 { tx.execute_batch(include_str!("appearance_default_placement_schema.sql")).map_err(storage)?; }
            tx.commit().map_err(storage)?;
        }
        Ok(connection)
    }
    pub fn active(
        &self,
        scope: &str,
        member: &str,
    ) -> Result<Option<(String, String)>, &'static str> {
        self.open()?
            .query_row(
                "SELECT version,device FROM active WHERE scope=?1 AND member=?2",
                params![scope, member],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(storage)
    }
    pub(crate) fn pending_default_placements(&self, scope: Option<&str>)
        -> Result<Vec<(String, String, String, String)>, &'static str> {
        let connection = self.open()?;
        let mut statement = connection.prepare("SELECT p.scope,p.member,p.version,p.device
            FROM appearance_default_placement_pending p JOIN active a
            ON a.scope=p.scope AND a.member=p.member AND a.version=p.version AND a.device=p.device
            WHERE (?1 IS NULL OR p.scope=?1) ORDER BY p.scope,p.member LIMIT 16").map_err(storage)?;
        let rows = statement.query_map([scope], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)))
            .map_err(storage)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage)
    }
    pub(crate) fn default_placement_initialized(&self, scope: &str, member: &str, version: &str, device: &str)
        -> Result<(), &'static str> {
        self.open()?.execute("DELETE FROM appearance_default_placement_pending
            WHERE scope=?1 AND member=?2 AND version=?3 AND device=?4",
            params![scope,member,version,device]).map_err(storage)?;
        Ok(())
    }
    pub fn versions(
        &self,
        scope: &str,
        members: &[String],
    ) -> Result<BTreeMap<String, (String, String)>, &'static str> {
        if members.is_empty() {
            return Ok(BTreeMap::new());
        }
        if members.len() > 64 {
            return Err("pixel_room.appearance_cache_invalid");
        }
        let connection = self.open()?;
        let query = format!(
            "SELECT member,version,device FROM active WHERE scope=? AND member IN ({}) ORDER BY member",
            vec!["?"; members.len()].join(",")
        );
        let mut statement = connection.prepare(&query).map_err(storage)?;
        let values = std::iter::once(scope).chain(members.iter().map(String::as_str));
        let rows = statement
            .query_map(rusqlite::params_from_iter(values), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
                ))
            })
            .map_err(storage)?;
        rows.collect::<Result<_, _>>().map_err(storage)
    }
    pub fn uploaded_bytes(
        &self,
        scope: &str,
        member: &str,
        version: &str,
    ) -> Result<u64, &'static str> {
        Ok(self
            .open()?
            .query_row(
                "SELECT uploaded_bytes FROM transfers WHERE scope=?1 AND member=?2 AND version=?3",
                params![scope, member, version],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)?
            .unwrap_or(0))
    }
    pub fn manifest(
        &self,
        scope: &str,
        member: &str,
        version: &str,
    ) -> Result<AppearanceManifest, &'static str> {
        load_manifest(&self.open()?, scope, member, version)
    }
    pub fn has_blob(&self, asset: &ServerPixelRoomAssetMetadata) -> Result<bool, &'static str> {
        blob_matches(&self.open()?, asset)
    }
    pub fn read_blob(
        &self,
        asset: &ServerPixelRoomAssetMetadata,
        offset: u64,
        max: u32,
    ) -> Result<Value, &'static str> {
        if offset > asset.byte_length || max == 0 || max as usize > PART_BYTES {
            return Err("remote.capability_arguments_invalid");
        }
        let connection = self.open()?;
        if !blob_matches(&connection, asset)? {
            return Err("pixel_room.appearance_cache_miss");
        }
        let bytes: Vec<u8> = connection
            .query_row(
                "SELECT substr(bytes,?2,?3) FROM blobs WHERE digest=?1",
                params![asset.sha256, offset + 1, max],
                |row| row.get(0),
            )
            .map_err(storage)?;
        let end = offset + bytes.len() as u64;
        Ok(
            json!({"asset_id":asset.asset_id,"byte_offset":offset,"bytes_base64":Base64UrlUnpadded::encode_string(&bytes),"next_byte_offset":end,"eof":end==asset.byte_length}),
        )
    }
    pub fn put_blob(
        &self,
        asset: &ServerPixelRoomAssetMetadata,
        bytes: &[u8],
    ) -> Result<(), &'static str> {
        verify_blob(asset, bytes)?;
        let mut connection = self.open()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        insert_blob(&tx, asset, bytes)?;
        tx.commit().map_err(storage)
    }
    pub fn put_manifest(
        &self,
        scope: &str,
        member: &str,
        version: &str,
        person: &str,
        device: &str,
        manifest: &AppearanceManifest,
    ) -> Result<(), &'static str> {
        manifest.validate(version, person)?;
        let mut connection = self.open()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        put_manifest(&tx, scope, member, version, person, device, manifest)?;
        tx.commit().map_err(storage)
    }
    pub fn apply_mutation(
        &self,
        scope: &str,
        member: &str,
        person: &str,
        device: &str,
        operation: &str,
        arguments: &Value,
        idempotency: &IdempotencyContext,
        now: u64,
    ) -> Result<(Value, IdempotencyResultOrigin), &'static str> {
        idempotency
            .validate()
            .map_err(|_| "remote.idempotency_invalid")?;
        let mut connection = self.open()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if let Some((fingerprint, response)) = tx
            .query_row(
                "SELECT fingerprint,response FROM replays WHERE scope=?1 AND member=?2 AND key=?3",
                params![scope, member, idempotency.key],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(storage)?
        {
            if fingerprint != idempotency.request_fingerprint {
                return Err("remote.idempotency_conflict");
            }
            return Ok((
                serde_json::from_str(&response)
                    .map_err(|_| "pixel_room.appearance_cache_invalid")?,
                IdempotencyResultOrigin::Reused,
            ));
        }
        let response = match operation {
            "pixel_room.appearance.publish.part" => {
                let request: ManifestPart = decode(arguments)?;
                manifest_part(&tx, scope, member, &request, person, device)?
            }
            "pixel_room.appearance.publish.chunk" => {
                let request: AssetChunk = decode(arguments)?;
                asset_chunk(&tx, scope, member, &request)?
            }
            "pixel_room.appearance.publish.commit" => {
                let request: Commit = decode(arguments)?;
                let response = commit(&tx, scope, member, person, device, &request)?;
                tx.execute("INSERT INTO appearance_default_placement_pending(scope,member,version,device)
                    VALUES(?1,?2,?3,?4) ON CONFLICT(scope,member) DO UPDATE
                    SET version=excluded.version,device=excluded.device",
                    params![scope,member,request.content_version,device]).map_err(storage)?;
                response
            }
            _ => return Err("remote.unsupported_operation"),
        };
        tx.execute(
            "DELETE FROM replays WHERE created_ms<?1",
            [now.saturating_sub(24 * 60 * 60 * 1000)],
        )
        .map_err(storage)?;
        let count: u64 = tx
            .query_row(
                "SELECT count(*) FROM replays WHERE scope=?1 AND member=?2",
                params![scope, member],
                |row| row.get(0),
            )
            .map_err(storage)?;
        if count >= 4096 {
            return Err("pixel_room.appearance_cache_quota_exceeded");
        }
        tx.execute(
            "INSERT INTO replays VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                scope,
                member,
                idempotency.key,
                idempotency.request_fingerprint,
                serde_json::to_string(&response)
                    .map_err(|_| "pixel_room.appearance_cache_invalid")?,
                now
            ],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok((response, IdempotencyResultOrigin::Executed))
    }
    pub fn receive_manifest_part(
        &self,
        scope: &str,
        member: &str,
        person: &str,
        version: &str,
        offset: usize,
        fragment: &str,
        total: usize,
    ) -> Result<(), &'static str> {
        hex_id(version, 64)?;
        if total == 0
            || total > MANIFEST_MAX_BYTES
            || fragment.is_empty()
            || fragment.len() > PART_BYTES
            || offset
                .checked_add(fragment.len())
                .is_none_or(|end| end > total)
        {
            return Err("pixel_room.appearance_cache_invalid");
        }
        let mut connection = self.open()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if offset == 0 {
            tx.execute(
                "DELETE FROM received_manifest_parts WHERE scope=?1 AND member=?2 AND version<>?3",
                params![scope, member, version],
            )
            .map_err(storage)?;
        }
        tx.execute("INSERT INTO received_manifest_parts VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(scope,member,version,offset) DO UPDATE SET total=excluded.total,fragment=excluded.fragment", params![scope,member,version,offset,total,fragment]).map_err(storage)?;
        let mut statement = tx.prepare("SELECT offset,total,fragment FROM received_manifest_parts WHERE scope=?1 AND member=?2 AND version=?3 ORDER BY offset").map_err(storage)?;
        let rows: Vec<(usize, usize, String)> = statement
            .query_map(params![scope, member, version], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(storage)?
            .collect::<Result<_, _>>()
            .map_err(storage)?;
        let mut document = String::new();
        for (cursor, length, fragment) in rows {
            if length != total || cursor != document.len() {
                return Err("pixel_room.appearance_cache_invalid");
            }
            document.push_str(&fragment);
        }
        if document.len() == total {
            let manifest: AppearanceManifest = serde_json::from_str(&document)
                .map_err(|_| "pixel_room.appearance_cache_invalid")?;
            manifest.validate(version, person)?;
            put_manifest(&tx, scope, member, version, person, "received", &manifest)?;
            tx.execute(
                "DELETE FROM received_manifest_parts WHERE scope=?1 AND member=?2",
                params![scope, member],
            )
            .map_err(storage)?;
            tx.execute(
                "DELETE FROM manifests WHERE scope=?1 AND member=?2 AND version<>?3",
                params![scope, member, version],
            )
            .map_err(storage)?;
        }
        drop(statement);
        tx.commit().map_err(storage)
    }
    pub fn receive_asset_part(
        &self,
        scope: &str,
        member: &str,
        version: &str,
        asset: &str,
        offset: u64,
        bytes_base64: &str,
    ) -> Result<(), &'static str> {
        let request = AssetChunk {
            content_version: version.to_owned(),
            asset_id: asset.to_owned(),
            byte_offset: offset,
            bytes_base64: bytes_base64.to_owned(),
        };
        let mut connection = self.open()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        asset_chunk(&tx, scope, member, &request)?;
        tx.commit().map_err(storage)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestPart {
    pub content_version: String,
    pub part_index: u16,
    pub part_count: u16,
    pub total_byte_length: usize,
    pub fragment: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssetChunk {
    pub content_version: String,
    pub asset_id: String,
    pub byte_offset: u64,
    pub bytes_base64: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    content_version: String,
    expected_version: Option<String>,
}

fn manifest_part(
    tx: &Transaction<'_>,
    scope: &str,
    member: &str,
    request: &ManifestPart,
    person: &str,
    device: &str,
) -> Result<Value, &'static str> {
    let Some(document) = store_manifest_parts(tx, scope, member, request)? else {
        return Ok(json!({"complete":false,"missing_asset_ids":[]}));
    };
    let mut manifest: AppearanceManifest =
        serde_json::from_str(&document).map_err(|_| "pixel_room.appearance_invalid")?;
    manifest.validate(&request.content_version, person)?;
    for asset in &mut manifest.assets {
        asset.owner_member_id = member.to_owned();
    }
    put_manifest(tx, scope, member, &request.content_version, person, device, &manifest)?;
    let mut missing = Vec::new();
    for asset in &manifest.assets {
        if !blob_matches(tx, asset)? { missing.push(asset.asset_id.clone()); }
    }
    Ok(json!({"complete":true,"missing_asset_ids":missing}))
}

fn store_manifest_parts(tx: &Transaction<'_>, scope: &str, member: &str,
    request: &ManifestPart) -> Result<Option<String>, &'static str> {
    hex_id(&request.content_version, 64)?;
    if request.part_count == 0
        || request.part_count as usize > MANIFEST_MAX_BYTES.div_ceil(PART_BYTES - 3)
        || request.part_index >= request.part_count
        || request.total_byte_length == 0
        || request.total_byte_length > MANIFEST_MAX_BYTES
        || request.fragment.is_empty()
        || request.fragment.len() > PART_BYTES
    {
        return Err("remote.capability_arguments_invalid");
    }
    if let Some((total, parts, fragment)) = tx.query_row("SELECT total,parts,fragment FROM manifest_parts WHERE scope=?1 AND member=?2 AND version=?3 AND part=?4", params![scope,member,request.content_version,request.part_index], |row| Ok((row.get::<_,usize>(0)?,row.get::<_,u16>(1)?,row.get::<_,String>(2)?))).optional().map_err(storage)? {
        if total != request.total_byte_length || parts != request.part_count || fragment != request.fragment { return Err("pixel_room.appearance_version_conflict"); }
    } else {
        let count: usize = tx.query_row("SELECT count(DISTINCT version) FROM manifest_parts WHERE scope=?1 AND member=?2", params![scope,member], |row| row.get(0)).map_err(storage)?;
        let existing: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM manifest_parts WHERE scope=?1 AND member=?2 AND version=?3)", params![scope,member,request.content_version], |row| row.get(0)).map_err(storage)?;
        if count >= 2 && !existing {
            if request.part_index != 0 { return Err("pixel_room.appearance_cache_quota_exceeded"); }
            tx.execute("DELETE FROM manifest_parts WHERE scope=?1 AND member=?2", params![scope,member]).map_err(storage)?;
        }
        tx.execute("INSERT INTO manifest_parts VALUES(?1,?2,?3,?4,?5,?6,?7)", params![scope,member,request.content_version,request.part_index,request.total_byte_length,request.part_count,request.fragment]).map_err(storage)?;
    }
    let mut statement = tx.prepare("SELECT part,total,parts,fragment FROM manifest_parts WHERE scope=?1 AND member=?2 AND version=?3 ORDER BY part").map_err(storage)?;
    let rows: Vec<(u16, usize, u16, String)> = statement
        .query_map(params![scope, member, request.content_version], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .map_err(storage)?
        .collect::<Result<_, _>>()
        .map_err(storage)?;
    if rows.len() != request.part_count as usize {
        return Ok(None);
    }
    let mut document = String::with_capacity(request.total_byte_length);
    for (index, (part, total, parts, fragment)) in rows.into_iter().enumerate() {
        if part as usize != index
            || total != request.total_byte_length
            || parts != request.part_count
        {
            return Err("pixel_room.appearance_cache_invalid");
        }
        document.push_str(&fragment);
    }
    if document.len() != request.total_byte_length {
        return Err("pixel_room.appearance_invalid");
    }
    Ok(Some(document))
}

fn asset_chunk(
    tx: &Transaction<'_>,
    scope: &str,
    member: &str,
    request: &AssetChunk,
) -> Result<Value, &'static str> {
    hex_id(&request.content_version, 64)?;
    hex_id(&request.asset_id, 32)?;
    let manifest = load_manifest(tx, scope, member, &request.content_version)?;
    let asset = manifest.asset(&request.asset_id)?;
    if blob_matches(tx, asset)? {
        return Ok(json!({"next_byte_offset":asset.byte_length,"complete":true}));
    }
    let bytes = Base64UrlUnpadded::decode_vec(&request.bytes_base64)
        .map_err(|_| "remote.capability_arguments_invalid")?;
    if bytes.is_empty()
        || bytes.len() > PART_BYTES
        || request
            .byte_offset
            .checked_add(bytes.len() as u64)
            .is_none_or(|end| end > asset.byte_length)
    {
        return Err("remote.capability_arguments_invalid");
    }
    if let Some(stored) = tx.query_row("SELECT bytes FROM blob_parts WHERE scope=?1 AND member=?2 AND version=?3 AND asset=?4 AND offset=?5", params![scope,member,request.content_version,request.asset_id,request.byte_offset], |row| row.get::<_,Vec<u8>>(0)).optional().map_err(storage)? {
        if bytes != stored { return Err("pixel_room.appearance_version_conflict"); }
    } else {
        let cursor: u64 = tx.query_row("SELECT coalesce(sum(length(bytes)),0) FROM blob_parts WHERE scope=?1 AND member=?2 AND version=?3 AND asset=?4", params![scope,member,request.content_version,request.asset_id], |row| row.get(0)).map_err(storage)?;
        if request.byte_offset != cursor { return Err("pixel_room.appearance_upload_offset_conflict"); }
        tx.execute("INSERT INTO blob_parts VALUES(?1,?2,?3,?4,?5,?6)", params![scope,member,request.content_version,request.asset_id,request.byte_offset,bytes]).map_err(storage)?;
        tx.execute("INSERT INTO transfers VALUES(?1,?2,?3,?4) ON CONFLICT(scope,member,version) DO UPDATE SET uploaded_bytes=uploaded_bytes+excluded.uploaded_bytes",params![scope,member,request.content_version,bytes.len() as u64]).map_err(storage)?;
    }
    let cursor: u64 = tx.query_row("SELECT coalesce(sum(length(bytes)),0) FROM blob_parts WHERE scope=?1 AND member=?2 AND version=?3 AND asset=?4", params![scope,member,request.content_version,request.asset_id], |row| row.get(0)).map_err(storage)?;
    if cursor == asset.byte_length {
        let mut statement = tx.prepare("SELECT bytes FROM blob_parts WHERE scope=?1 AND member=?2 AND version=?3 AND asset=?4 ORDER BY offset").map_err(storage)?;
        let mut bytes = Vec::with_capacity(asset.byte_length as usize);
        for row in statement
            .query_map(
                params![scope, member, request.content_version, request.asset_id],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .map_err(storage)?
        {
            bytes.extend(row.map_err(storage)?);
        }
        verify_blob(asset, &bytes)?;
        insert_blob(tx, asset, &bytes)?;
        tx.execute(
            "DELETE FROM blob_parts WHERE scope=?1 AND member=?2 AND version=?3 AND asset=?4",
            params![scope, member, request.content_version, request.asset_id],
        )
        .map_err(storage)?;
    }
    Ok(json!({"next_byte_offset":cursor,"complete":cursor==asset.byte_length}))
}

fn commit(
    tx: &Transaction<'_>,
    scope: &str,
    member: &str,
    person: &str,
    device: &str,
    request: &Commit,
) -> Result<Value, &'static str> {
    hex_id(&request.content_version, 64)?;
    let manifest = load_manifest(tx, scope, member, &request.content_version)?;
    manifest.validate(&request.content_version, person)?;
    let active: Option<String> = tx
        .query_row(
            "SELECT version FROM active WHERE scope=?1 AND member=?2",
            params![scope, member],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage)?;
    if active.as_ref() != request.expected_version.as_ref()
        && active.as_deref() != Some(&request.content_version)
    {
        return Err("pixel_room.appearance_version_conflict");
    }
    for asset in &manifest.assets {
        if !blob_matches(tx, asset)? {
            return Err("pixel_room.appearance_upload_incomplete");
        }
    }
    tx.execute("INSERT INTO active VALUES(?1,?2,?3,?4) ON CONFLICT(scope,member) DO UPDATE SET version=excluded.version,device=excluded.device", params![scope,member,request.content_version,device]).map_err(storage)?;
    tx.execute(
        "DELETE FROM manifests WHERE scope=?1 AND member=?2 AND version<>?3",
        params![scope, member, request.content_version],
    )
    .map_err(storage)?;
    tx.execute(
        "DELETE FROM manifest_parts WHERE scope=?1 AND member=?2",
        params![scope, member],
    )
    .map_err(storage)?;
    tx.execute(
        "DELETE FROM blob_parts WHERE scope=?1 AND member=?2",
        params![scope, member],
    )
    .map_err(storage)?;
    Ok(
        json!({"content_version":request.content_version,"changed":active.as_deref()!=Some(&request.content_version)}),
    )
}

fn put_manifest(
    connection: &Connection,
    scope: &str,
    member: &str,
    version: &str,
    person: &str,
    device: &str,
    manifest: &AppearanceManifest,
) -> Result<(), &'static str> {
    let encoded = manifest.encoded()?;
    let metadata_bytes:u64=connection.query_row("SELECT coalesce(sum(length(document)),0) FROM manifests WHERE NOT(scope=?1 AND member=?2 AND version=?3)",params![scope,member,version],|row|row.get(0)).map_err(storage)?;
    if metadata_bytes + encoded.len() as u64 > 64 * 1024 * 1024 {
        return Err("pixel_room.appearance_cache_quota_exceeded");
    }
    if let Some(stored) = connection
        .query_row(
            "SELECT document FROM manifests WHERE scope=?1 AND member=?2 AND version=?3",
            params![scope, member, version],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(storage)?
    {
        let old: AppearanceManifest =
            serde_json::from_str(&stored).map_err(|_| "pixel_room.appearance_cache_invalid")?;
        old.validate(version, person)?;
    }
    connection.execute("INSERT INTO manifests VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(scope,member,version) DO UPDATE SET document=excluded.document,person=excluded.person,device=excluded.device", params![scope,member,version,person,device,encoded]).map_err(storage)?;
    connection.execute("DELETE FROM manifests WHERE scope=?1 AND member=?2 AND version<>?3
        AND version NOT IN(SELECT version FROM active WHERE scope=?1 AND member=?2)
        AND version NOT IN(SELECT i.version FROM unified_asset_receiver_intakes i
            JOIN unified_asset_staging s ON s.staging_id=i.staging_id WHERE ('received:' || i.source_id)=?1 AND i.member=?2)", params![scope,member,version]).map_err(storage)?;
    connection.execute("DELETE FROM blob_parts WHERE scope=?1 AND member=?2 AND version NOT IN(SELECT version FROM manifests WHERE scope=?1 AND member=?2)", params![scope,member]).map_err(storage)?;
    Ok(())
}
fn load_manifest(
    connection: &Connection,
    scope: &str,
    member: &str,
    version: &str,
) -> Result<AppearanceManifest, &'static str> {
    let (person, encoded): (String, String) = connection
        .query_row(
            "SELECT person,document FROM manifests WHERE scope=?1 AND member=?2 AND version=?3",
            params![scope, member, version],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(storage)?
        .ok_or("pixel_room.appearance_not_published")?;
    let manifest: AppearanceManifest =
        serde_json::from_str(&encoded).map_err(|_| "pixel_room.appearance_cache_invalid")?;
    manifest.validate(version, &person)?;
    Ok(manifest)
}
fn blob_matches(
    connection: &Connection,
    asset: &ServerPixelRoomAssetMetadata,
) -> Result<bool, &'static str> {
    let bytes: Option<Vec<u8>> = connection
        .query_row(
            "SELECT bytes FROM blobs WHERE digest=?1 AND length(bytes)=?2",
            params![asset.sha256, asset.byte_length],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage)?;
    Ok(bytes.is_some_and(|bytes| digest(&bytes) == asset.sha256))
}
fn insert_blob(
    tx: &Transaction<'_>,
    asset: &ServerPixelRoomAssetMetadata,
    bytes: &[u8],
) -> Result<(), &'static str> {
    insert_blob_content(tx, &asset.sha256, asset.byte_length, bytes)
}
fn insert_blob_content(tx: &Transaction<'_>, sha256: &str, byte_length: u64, bytes: &[u8])
    -> Result<(), &'static str> {
    let total: u64 = tx
        .query_row(
            "SELECT coalesce(sum(length(bytes)),0) FROM blobs",
            [],
            |row| row.get(0),
        )
        .map_err(storage)?;
    let matching: Option<Vec<u8>> = tx.query_row("SELECT bytes FROM blobs WHERE digest=?1 AND length(bytes)=?2",
        params![sha256,byte_length], |row| row.get(0)).optional().map_err(storage)?;
    let matching = matching.is_some_and(|bytes| digest(&bytes) == sha256);
    if !matching && total + bytes.len() as u64 > CACHE_MAX_BYTES {
        prune_unreferenced_blobs(tx)?;
        let remaining: u64 = tx
            .query_row(
                "SELECT coalesce(sum(length(bytes)),0) FROM blobs",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        if remaining + bytes.len() as u64 > CACHE_MAX_BYTES {
            return Err("pixel_room.appearance_cache_quota_exceeded");
        }
    }
    tx.execute(
        "INSERT INTO blobs VALUES(?1,?2) ON CONFLICT(digest) DO UPDATE SET bytes=excluded.bytes",
        params![sha256, bytes],
    )
    .map_err(storage)?;
    Ok(())
}
fn prune_unreferenced_blobs(connection: &Connection) -> Result<(), &'static str> {
    let mut live = std::collections::BTreeSet::new();
    let mut statement = connection
        .prepare("SELECT document FROM manifests")
        .map_err(storage)?;
    for row in statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(storage)?
    {
        let document = row.map_err(storage)?;
        if let Ok(manifest) = serde_json::from_str::<AppearanceManifest>(&document) {
            live.extend(manifest.assets.into_iter().map(|asset| asset.sha256));
        } else {
            let manifest: PersonalAppearanceManifest = serde_json::from_str(&document)
                .map_err(|_| "pixel_room.appearance_cache_invalid")?;
            manifest.validate()?;
            live.extend(manifest.assets.into_iter().map(|asset| asset.sha256));
        }
    }
    let mut statement = connection
        .prepare("SELECT digest FROM blobs")
        .map_err(storage)?;
    let all: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .map_err(storage)?
        .collect::<Result<_, _>>()
        .map_err(storage)?;
    for digest in all {
        if !live.contains(&digest) {
            connection
                .execute("DELETE FROM blobs WHERE digest=?1", [digest])
                .map_err(storage)?;
        }
    }
    Ok(())
}
fn verify_blob(asset: &ServerPixelRoomAssetMetadata, bytes: &[u8]) -> Result<(), &'static str> {
    verify_blob_content(&asset.sha256, asset.byte_length, bytes)
}
fn verify_blob_content(sha256: &str, byte_length: u64, bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.len() as u64 != byte_length
        || bytes.len() > 1_400_000
        || digest(bytes) != sha256
    {
        return Err("pixel_room.appearance_integrity_failed");
    }
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_limits(png::Limits {
        bytes: 8 * 1024 * 1024,
    });
    let mut reader = decoder
        .read_info()
        .map_err(|_| "pixel_room.appearance_image_invalid")?;
    if reader.info().width > 512 || reader.info().height > 512 {
        return Err("pixel_room.appearance_image_invalid");
    }
    let size = reader
        .output_buffer_size()
        .ok_or("pixel_room.appearance_image_invalid")?;
    if size > 8 * 1024 * 1024 {
        return Err("pixel_room.appearance_image_invalid");
    }
    reader
        .next_frame(&mut vec![0; size])
        .map_err(|_| "pixel_room.appearance_image_invalid")?;
    Ok(())
}
pub(crate) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
pub(crate) fn hex_id(value: &str, length: usize) -> Result<(), &'static str> {
    if value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err("remote.capability_arguments_invalid")
    }
}
fn decode<T: serde::de::DeserializeOwned>(arguments: &Value) -> Result<T, &'static str> {
    serde_json::from_value(arguments.clone()).map_err(|_| "remote.capability_arguments_invalid")
}
fn storage(_: rusqlite::Error) -> &'static str {
    "pixel_room.appearance_cache_unavailable"
}
#[cfg(windows)]
fn reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}
#[cfg(not(windows))]
fn reparse_point(_: &fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use yichen_contracts::{
        ServerPixelRoomAssetKind, ServerPixelRoomAssetPurpose, ServerPixelRoomAssetState,
    };

    static NEXT: AtomicU64 = AtomicU64::new(1);
    const NOW: u64 = 1_900_000_000_000;
    const SCOPE: &str = "11111111111111111111111111111111";
    const MEMBER: &str = "22222222222222222222222222222222";
    const DEVICE: &str = "33333333333333333333333333333333";
    const PERSON: &str = "4444444444444444444444444444444444444444444444444444444444444444";

    struct Fixture {
        cache: AppearanceCache,
        directory: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "yichen-appearance-cache-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            Self {
                cache: AppearanceCache::new(&directory).expect("cache"),
                directory,
            }
        }
        fn mutate(
            &self,
            operation: &str,
            arguments: &Value,
            nonce: u128,
        ) -> Result<(Value, IdempotencyResultOrigin), &'static str> {
            let context = IdempotencyContext::new(
                format!("{nonce:032x}"),
                digest(&serde_json::to_vec(&(operation, arguments)).expect("request")),
                "pixel_room.appearance",
            )
            .expect("context");
            self.cache.apply_mutation(
                SCOPE, MEMBER, PERSON, DEVICE, operation, arguments, &context, NOW,
            )
        }
        fn stage(&self, manifest: &AppearanceManifest, version: &str, nonce: u128) -> Value {
            self.mutate("pixel_room.appearance.publish.part",&json!({"content_version":version,"part_index":0,"part_count":1,"total_byte_length":manifest.encoded().expect("encode").len(),"fragment":manifest.encoded().expect("encode")}),nonce).expect("stage").0
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.directory.parent() == Some(std::env::temp_dir().as_path())
                && self.directory.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .starts_with("yichen-appearance-cache-test-")
                })
            {
                let _ = fs::remove_dir_all(&self.directory);
            }
        }
    }
    fn appearance(name: &str) -> (AppearanceManifest, String, Vec<u8>) {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .expect("PNG header")
                .write_image_data(&[255; 16])
                .expect("pixels");
        }
        let asset = ServerPixelRoomAssetMetadata {
            asset_id: digest(&bytes)[..32].to_owned(),
            owner_member_id: MEMBER.to_owned(),
            purpose: ServerPixelRoomAssetPurpose::Material,
            asset_kind: ServerPixelRoomAssetKind::Image,
            mime_type: "image/png".to_owned(),
            display_name: "appearance.png".to_owned(),
            byte_length: bytes.len() as u64,
            sha256: digest(&bytes),
            state: ServerPixelRoomAssetState::Ready,
            created_at_unix_ms: NOW,
            updated_at_unix_ms: NOW,
        };
        let manifest = AppearanceManifest {
            character: json!({"id":"custom-ai","ownerId":PERSON,"name":name,"image":{"kind":"asset","assetRef":asset.asset_id,"width":2,"height":2}}),
            assets: vec![asset],
        };
        let version = yichen_server::compute_pixel_ai_appearance_version(
            &manifest.character,
            &manifest.assets,
        )
        .expect("valid appearance");
        (manifest, version, bytes)
    }

    #[test]
    fn personal_receiver_authenticated_chunks_acceptance_recovery_and_retirement_reuse_original_cache() {
        use std::sync::Arc;
        use yichen_contracts::{AuthenticatedTransferContext,PdiHostSourceRefV1,PdiSoftwareSourceRefV1,PersonalAppearanceTransferAsset,
            PersonalAppearanceTransferBinding,TransferActor,TransferDirection,TransferChecksumAlgorithm,UnifiedTransferDescriptor,
            TransferReceiverCommitAcceptance,TransferReceivedStreamClaims,VerifiedTransferChunk};
        use yichen_transfer::core::{AuthorizationGuard,AuthorizationPoint,CoreError,TransferSink,CommitRequest,DISCONNECTION_RETENTION_MS};
        struct Gate {context:AuthenticatedTransferContext,descriptor:UnifiedTransferDescriptor}
        impl AuthorizationGuard for Gate {
            fn authorize(&self,context:&AuthenticatedTransferContext,descriptor:&UnifiedTransferDescriptor,_:AuthorizationPoint)->Result<(),CoreError>{
                if context!=&self.context||descriptor!=&self.descriptor{return Err(CoreError::Conflict);}Ok(())
            }
        }
        impl AppearanceCommitFence for Gate {
            fn with_commit(&self,context:&AuthenticatedTransferContext,descriptor:&UnifiedTransferDescriptor,
                effect:&mut dyn FnMut()->Result<yichen_contracts::TransferCommitReceipt,CoreError>)->Result<yichen_contracts::TransferCommitReceipt,CoreError>{
                self.authorize(context,descriptor,AuthorizationPoint::Commit)?;effect()
            }
        }
        let fixture=Fixture::new();let cache=Arc::new(fixture.cache.clone());let (old,version,bytes)=appearance("Personal receiver");
        let host=PdiHostSourceRefV1 {person_id:PERSON.into(),device_id:DEVICE.into(),source_workspace_id:SCOPE.into()};
        let source=PdiSoftwareSourceRefV1 {person_id:PERSON.into(),device_id:"5".repeat(32),source_workspace_id:"source/original-workspace".into(),software_id:"beichen".into()};
        let manifest=PersonalAppearanceManifest {source_ref:source.clone(),content_version:version.clone(),character:old.character,
            assets:old.assets.into_iter().map(|asset|PersonalAppearanceTransferAsset {asset_id:asset.asset_id,sha256:asset.sha256,
                byte_length:asset.byte_length,mime_type:asset.mime_type}).collect()};cache.install_personal_manifest(&host,&manifest,false).unwrap();
        let binding=PersonalAppearanceTransferBinding {host_source_ref:host,source_ref:source,content_version:version,asset:manifest.assets[0].clone()};
        let context=AuthenticatedTransferContext {source_id:binding.source_id().unwrap(),actor:TransferActor::TrustedDevice {owner_id:PERSON.into(),device_id:DEVICE.into()},
            session_binding:"original-session".into(),connection_epoch:7};
        let prepare=|operation:&str|{
            let (_,object)=AppearanceCache::personal_receiver_object(&binding,operation,SCOPE,DEVICE,SCOPE).unwrap();
            let descriptor=UnifiedTransferDescriptor {identity:yichen_contracts::canonical_transfer_identity(&context.source_id,&context.actor,operation).unwrap(),
                direction:TransferDirection::Download,source:binding.object().unwrap(),sink:object,total_bytes:bytes.len() as u64,chunk_bytes:32,
                checksum_algorithm:TransferChecksumAlgorithm::Sha256,expected_sha256:Some(binding.asset.sha256.clone())};
            cache.prepare_personal_receiver(&binding,&descriptor,&context,SCOPE,DEVICE,SCOPE,NOW).unwrap()
        };
        let mut intake=prepare("personal-receive-original");
        let gate=Arc::new(Gate {context:context.clone(),descriptor:intake.descriptor.clone()});
        let mut sink=cache.personal_receiver_sink(&intake,gate.clone(),gate.clone()).unwrap();
        let mut offset=0;
        while offset<bytes.len() as u64 {let length=intake.descriptor.chunk_length(offset).unwrap();
            let chunk=&bytes[offset as usize..offset as usize+length as usize];sink.write_chunk(&intake.descriptor,&intake.staging_id,offset,chunk).unwrap();
            assert_eq!(cache.personal_receiver_checkpoint(&intake,NOW+1000).unwrap().verified_chunks.len(),(offset/32) as usize,
                "locally written bytes are not authenticated H2 acknowledgements");
            cache.record_personal_receiver_chunk(&intake,&VerifiedTransferChunk {offset,length,sha256:digest(chunk)},NOW+1).unwrap();offset+=u64::from(length);
        }
        assert_eq!(sink.commit(CommitRequest {descriptor:&intake.descriptor,staging_id:&intake.staging_id,sha256:&binding.asset.sha256},&context,gate.as_ref()),Err(CoreError::EffectUncertain));
        assert!(cache.lookup_transfer_asset_receipt(&intake.descriptor,&context,SCOPE).unwrap().is_none());
        cache.mark_personal_receiver_commit_requested(&intake,NOW+2).unwrap();
        assert_eq!(cache.personal_receiver_checkpoint(&intake,NOW+1000).unwrap_err(),CoreError::EffectUncertain);
        let mut rotated=context.clone();rotated.session_binding="authenticated-replacement-session".into();rotated.connection_epoch=8;
        intake=cache.rebind_personal_receiver_after_query(&intake,&rotated).unwrap();
        assert!(!intake.commit_requested);assert_eq!(intake.context,rotated);
        assert!(sink.read_chunk(&intake.descriptor,&intake.staging_id,0,32).is_err(),"old sink cannot follow a new authenticated session");
        let gate=Arc::new(Gate {context:rotated.clone(),descriptor:intake.descriptor.clone()});
        let mut sink=cache.personal_receiver_sink(&intake,gate.clone(),gate.clone()).unwrap();
        let accepted=TransferReceiverCommitAcceptance {claims:TransferReceivedStreamClaims {protocol_version:1,descriptor:intake.descriptor.clone(),
            context:rotated.clone(),ticket_id:"original-current-ticket".into(),receiver:intake.receiver(),sha256:binding.asset.sha256.clone()},
            accepted_revision:9,accepted_at_unix_ms:NOW+3};
        let mut wrong=accepted.clone();wrong.claims.receiver.device_id="6".repeat(32);
        assert!(cache.record_personal_receiver_acceptance(&intake,&wrong).is_err());
        cache.mark_personal_receiver_commit_requested(&intake,NOW+3).unwrap();cache.record_personal_receiver_acceptance(&intake,&accepted).unwrap();
        assert!(cache.rebind_personal_receiver_after_query(&intake,&context).is_err());
        let receipt=sink.commit(CommitRequest {descriptor:&intake.descriptor,staging_id:&intake.staging_id,sha256:&binding.asset.sha256},&rotated,gate.as_ref()).unwrap();
        assert_eq!(sink.lookup_receipt(&intake.descriptor,&rotated).unwrap(),Some(receipt));assert_eq!(cache.personal_verified_blob(&binding).unwrap(),bytes);
        assert!(cache.retire_disconnected_personal_receiver(&intake,NOW+DISCONNECTION_RETENTION_MS+10).is_err());
        let pending=prepare("personal-receive-unanswered");cache.mark_personal_receiver_commit_requested(&pending,NOW+4).unwrap();
        assert_eq!(cache.observe_personal_receiver_loss(&pending,NOW+5),Err(CoreError::EffectUncertain));
        assert!(cache.retire_disconnected_personal_receiver(&pending,NOW+DISCONNECTION_RETENTION_MS+10).is_err());
        let stale=prepare("personal-receive-continuous-loss");cache.observe_personal_receiver_loss(&stale,NOW+10).unwrap();
        assert_eq!(cache.retire_disconnected_personal_receiver(&stale,NOW+10+DISCONNECTION_RETENTION_MS-1),Err(CoreError::InvalidState));
        cache.retire_disconnected_personal_receiver(&stale,NOW+10+DISCONNECTION_RETENTION_MS).unwrap();
        cache.retire_disconnected_personal_receiver(&stale,NOW+10+DISCONNECTION_RETENTION_MS).unwrap();
        assert!(cache.prepare_personal_receiver(&binding,&stale.descriptor,&context,SCOPE,DEVICE,SCOPE,NOW+11).is_err());
        assert!(cache.personal_verified_blob(&binding).is_ok(),"retirement cannot remove accepted immutable content");
    }

    #[test]
    fn personal_source_manifest_original_byte_stage_receipt_and_cache_are_exact_and_fail_closed() {
        use std::sync::{Arc,atomic::AtomicBool};
        use yichen_contracts::{AuthenticatedTransferContext,PdiHostSourceRefV1,PdiSoftwareSourceRefV1,PersonalAppearanceTransferAsset,
            PersonalAppearanceTransferBinding,TransferActor,TransferDirection,TransferChecksumAlgorithm,UnifiedTransferDescriptor};
        use yichen_transfer::core::{AuthorizationGuard,AuthorizationPoint,CoreError,TransferSink,CommitRequest};
        struct Gate {context:AuthenticatedTransferContext,descriptor:UnifiedTransferDescriptor,live:AtomicBool}
        impl AuthorizationGuard for Gate {
            fn authorize(&self,context:&AuthenticatedTransferContext,descriptor:&UnifiedTransferDescriptor,_:AuthorizationPoint)->Result<(),CoreError>{
                if !self.live.load(Ordering::Acquire){return Err(CoreError::Revoked);}
                if context!=&self.context||descriptor!=&self.descriptor{return Err(CoreError::Conflict);}Ok(())
            }
        }
        impl AppearanceCommitFence for Gate {
            fn with_commit(&self,context:&AuthenticatedTransferContext,descriptor:&UnifiedTransferDescriptor,
                effect:&mut dyn FnMut()->Result<yichen_contracts::TransferCommitReceipt,CoreError>)->Result<yichen_contracts::TransferCommitReceipt,CoreError>{
                self.authorize(context,descriptor,AuthorizationPoint::Commit)?;effect()
            }
        }
        let fixture=Fixture::new();let cache=Arc::new(fixture.cache.clone());
        let (old,version,bytes)=appearance("Personal source");
        let host=PdiHostSourceRefV1 {person_id:PERSON.into(),device_id:DEVICE.into(),source_workspace_id:SCOPE.into()};
        let source=PdiSoftwareSourceRefV1 {person_id:PERSON.into(),device_id:"5".repeat(32),source_workspace_id:"source/original-workspace".into(),software_id:"beichen".into()};
        let manifest=PersonalAppearanceManifest {source_ref:source.clone(),content_version:version.clone(),character:old.character,
            assets:old.assets.into_iter().map(|asset|PersonalAppearanceTransferAsset {asset_id:asset.asset_id,sha256:asset.sha256,
                byte_length:asset.byte_length,mime_type:asset.mime_type}).collect()};
        assert_eq!(yichen_server::compute_personal_pixel_ai_appearance_version(&manifest.character,&manifest.assets).unwrap(),version);
        let content=manifest.content_encoded().unwrap();
        assert!(!content.contains("owner_member_id"));assert!(!content.contains("source_ref"));
        let part=json!({"content_version":version,"part_index":0,"part_count":1,"total_byte_length":content.len(),"fragment":content});
        assert_eq!(cache.publish_personal_manifest_part(&host,&source,&part).unwrap()["missing_asset_ids"],json!([manifest.assets[0].asset_id]));
        assert_eq!(cache.commit_personal_manifest(&host,&source,&version,None).unwrap_err(),"pixel_room.appearance_upload_incomplete");
        let binding=PersonalAppearanceTransferBinding {host_source_ref:host.clone(),source_ref:source.clone(),content_version:version.clone(),asset:manifest.assets[0].clone()};
        let context=AuthenticatedTransferContext {source_id:binding.source_id().unwrap(),actor:TransferActor::TrustedDevice {owner_id:PERSON.into(),device_id:source.device_id.clone()},
            session_binding:"original-authenticated-pdi-session".into(),connection_epoch:7};
        let descriptor=UnifiedTransferDescriptor {identity:yichen_contracts::canonical_transfer_identity(&context.source_id,&context.actor,"original-upload").unwrap(),
            direction:TransferDirection::Upload,source:binding.object().unwrap(),sink:binding.object().unwrap(),total_bytes:bytes.len() as u64,
            chunk_bytes:32,checksum_algorithm:TransferChecksumAlgorithm::Sha256,expected_sha256:Some(binding.asset.sha256.clone())};
        let gate=Arc::new(Gate {context:context.clone(),descriptor:descriptor.clone(),live:AtomicBool::new(true)});
        let mut sink=cache.prepare_personal_asset_sink(&binding,&descriptor,&context,&"a".repeat(64),DEVICE,"native-original-workspace",gate.clone(),gate.clone(),NOW,AuthorizationPoint::Enqueue).unwrap();
        let stage=sink.staging_id.clone();
        let mut offset=0;
        while offset<descriptor.total_bytes {let length=descriptor.chunk_length(offset).unwrap();let chunk=&bytes[offset as usize..offset as usize+length as usize];
            sink.write_chunk(&descriptor,&stage,offset,chunk).unwrap();sink.write_chunk(&descriptor,&stage,offset,chunk).unwrap();offset+=u64::from(length);}
        let mut wrong=descriptor.clone();wrong.identity.source_id="foreign-source".into();
        assert!(sink.read_chunk(&wrong,&stage,0,32).is_err());
        gate.live.store(false,Ordering::Release);
        assert!(sink.commit(CommitRequest {descriptor:&descriptor,staging_id:&stage,sha256:&binding.asset.sha256},&context,gate.as_ref()).is_err());
        let count:u32=cache.open().unwrap().query_row("SELECT count(*) FROM unified_asset_receipts",[],|row|row.get(0)).unwrap();assert_eq!(count,0);
        gate.live.store(true,Ordering::Release);
        let receipt=sink.commit(CommitRequest {descriptor:&descriptor,staging_id:&stage,sha256:&binding.asset.sha256},&context,gate.as_ref()).unwrap();
        assert_eq!(receipt.sha256,digest(&bytes));assert_eq!(receipt.size_bytes,bytes.len() as u64);
        assert_eq!(sink.lookup_receipt(&descriptor,&context).unwrap(),Some(receipt));
        cache.commit_personal_manifest(&host,&source,&version,None).unwrap();
        assert_eq!(cache.active_personal_manifest(&host,&source).unwrap(),Some(manifest.clone()));
        let mut blob=cache.personal_blob_source(&binding).unwrap();let object=binding.object().unwrap();
        assert_eq!(blob.read_chunk(&object,0,bytes.len() as u32).unwrap(),bytes);
        let mut foreign_source=source;foreign_source.source_workspace_id.push_str("/other");
        assert!(cache.active_personal_manifest(&host,&foreign_source).unwrap().is_none());
        assert!(cache.personal_manifest(&host,&foreign_source,&version).is_err());
        let mut foreign_host=host.clone();foreign_host.device_id="6".repeat(32);
        assert!(cache.personal_manifest(&foreign_host,&manifest.source_ref,&version).is_err());
        assert_eq!(cache.commit_personal_manifest(&host,&manifest.source_ref,&"f".repeat(64),None).unwrap_err(),"pixel_room.appearance_not_published");
        let reloaded=AppearanceCache::new(&fixture.directory).unwrap();
        assert_eq!(reloaded.active_personal_manifest(&host,&manifest.source_ref).unwrap(),Some(manifest));
    }

    #[test]
    fn personal_pixel_room_appearance_cache_is_persistent_scoped_atomic_and_deduplicated() {
        let fixture = Fixture::new();
        let (manifest, version, bytes) = appearance("First");
        let staged = fixture.stage(&manifest, &version, 1);
        assert_eq!(
            staged["missing_asset_ids"],
            json!([manifest.assets[0].asset_id])
        );
        assert!(
            fixture
                .cache
                .active(SCOPE, MEMBER)
                .expect("active")
                .is_none()
        );
        let commit = json!({"content_version":version,"expected_version":null});
        assert_eq!(
            fixture
                .mutate("pixel_room.appearance.publish.commit", &commit, 2)
                .err(),
            Some("pixel_room.appearance_upload_incomplete")
        );
        assert_eq!(
            fixture
                .cache
                .manifest(&"5".repeat(32), MEMBER, &version)
                .err(),
            Some("pixel_room.appearance_not_published")
        );
        assert_eq!(
            fixture
                .cache
                .manifest(SCOPE, &"6".repeat(32), &version)
                .err(),
            Some("pixel_room.appearance_not_published")
        );
        let chunk = json!({"content_version":version,"asset_id":manifest.assets[0].asset_id,"byte_offset":0,"bytes_base64":Base64UrlUnpadded::encode_string(&bytes)});
        fixture
            .mutate("pixel_room.appearance.publish.chunk", &chunk, 3)
            .expect("upload");
        assert_eq!(
            fixture
                .mutate("pixel_room.appearance.publish.chunk", &chunk, 3)
                .expect("replay")
                .1,
            IdempotencyResultOrigin::Reused
        );
        fixture
            .mutate("pixel_room.appearance.publish.chunk", &chunk, 4)
            .expect("new replay key");
        assert_eq!(
            fixture
                .cache
                .uploaded_bytes(SCOPE, MEMBER, &version)
                .expect("transfer"),
            bytes.len() as u64
        );
        fixture
            .mutate("pixel_room.appearance.publish.commit", &commit, 5)
            .expect("commit");
        let reopened = AppearanceCache::new(&fixture.directory).expect("reopen");
        assert_eq!(
            reopened.active(SCOPE, MEMBER).expect("active"),
            Some((version.clone(), DEVICE.to_owned()))
        );
        assert_eq!(reopened.pending_default_placements(Some(SCOPE)).unwrap(),
            vec![(SCOPE.to_owned(), MEMBER.to_owned(), version.clone(), DEVICE.to_owned())],
            "accepted appearance survives a crash before PostgreSQL placement");
        reopened.default_placement_initialized(SCOPE, MEMBER, &"0".repeat(64), DEVICE).unwrap();
        assert_eq!(reopened.pending_default_placements(Some(SCOPE)).unwrap().len(), 1,
            "a stale initializer cannot erase a newer selection marker");
        reopened.default_placement_initialized(SCOPE, MEMBER, &version, DEVICE).unwrap();
        assert!(reopened.pending_default_placements(Some(SCOPE)).unwrap().is_empty());
        assert!(
            reopened
                .has_blob(&manifest.assets[0])
                .expect("persisted PNG")
        );
        let (next, next_version, _) = appearance("Second");
        assert_ne!(version, next_version);
        assert_eq!(
            fixture.stage(&next, &next_version, 6)["missing_asset_ids"],
            json!([]),
            "same PNG has zero repeated upload bytes"
        );
        assert_eq!(
            fixture
                .mutate(
                    "pixel_room.appearance.publish.commit",
                    &json!({"content_version":next_version,"expected_version":"0".repeat(64)}),
                    7
                )
                .err(),
            Some("pixel_room.appearance_version_conflict")
        );
        assert_eq!(
            reopened
                .active(SCOPE, MEMBER)
                .expect("unchanged")
                .expect("version")
                .0,
            version
        );
        fixture
            .mutate(
                "pixel_room.appearance.publish.commit",
                &json!({"content_version":next_version,"expected_version":version}),
                8,
            )
            .expect("atomic replacement");
        assert_eq!(
            reopened
                .active(SCOPE, MEMBER)
                .expect("replaced")
                .expect("version")
                .0,
            next_version
        );
        assert_eq!(
            reopened.manifest(SCOPE, MEMBER, &version).err(),
            Some("pixel_room.appearance_not_published")
        );
        assert_eq!(
            reopened
                .uploaded_bytes(SCOPE, MEMBER, &next_version)
                .expect("no duplicate bytes"),
            0
        );
    }

    #[test]
    fn personal_pixel_room_appearance_cache_rejects_foreign_owner_corruption_overflow_and_extra_target()
     {
        let fixture = Fixture::new();
        let (mut manifest, version, bytes) = appearance("First");
        manifest.character["ownerId"] = json!("7".repeat(64));
        assert_eq!(
            manifest.validate(&version, PERSON).err(),
            Some("pixel_room.appearance_invalid")
        );
        manifest.character["ownerId"] = json!(PERSON);
        fixture.stage(&manifest, &version, 1);
        let asset = &manifest.assets[0];
        assert_eq!(fixture.mutate("pixel_room.appearance.publish.chunk",&json!({"content_version":version,"asset_id":asset.asset_id,"byte_offset":u64::MAX,"bytes_base64":"YQ"}),2).err(),Some("remote.capability_arguments_invalid"));
        assert_eq!(fixture.mutate("pixel_room.appearance.publish.commit",&json!({"content_version":version,"expected_version":null,"member_id":"8".repeat(32)}),3).err(),Some("remote.capability_arguments_invalid"));
        fixture.cache.put_blob(asset, &bytes).expect("valid blob");
        let mut corrupt = bytes.clone();
        corrupt[0] ^= 1;
        fixture
            .cache
            .open()
            .expect("fixture DB")
            .execute(
                "UPDATE blobs SET bytes=?1 WHERE digest=?2",
                params![corrupt, asset.sha256],
            )
            .expect("corrupt disk fixture");
        assert!(!fixture.cache.has_blob(asset).expect("hash check"));
        assert_eq!(
            fixture.cache.read_blob(asset, 0, 32).err(),
            Some("pixel_room.appearance_cache_miss")
        );
        assert_eq!(
            fixture.cache.put_blob(asset, &corrupt).err(),
            Some("pixel_room.appearance_integrity_failed")
        );
        fixture
            .cache
            .open()
            .expect("fixture DB")
            .execute_batch("PRAGMA user_version=6;")
            .expect("future version");
        assert_eq!(
            fixture.cache.active(SCOPE, MEMBER).err(),
            Some("pixel_room.appearance_cache_future_version")
        );
    }

    #[test]
    fn personal_pixel_room_appearance_receiver_reassembles_utf8_offsets_without_cross_source_reads()
    {
        let fixture = Fixture::new();
        let (manifest, version, bytes) = appearance("\u{5317}\u{8fb0}");
        let encoded = manifest.encoded().expect("UTF8 manifest");
        let unicode = encoded.find('\u{5317}').expect("UTF8 name");
        let split = unicode + 3;
        let scope = format!("received:{SCOPE}");
        fixture
            .cache
            .receive_manifest_part(
                &scope,
                MEMBER,
                PERSON,
                &version,
                0,
                &encoded[..split],
                encoded.len(),
            )
            .expect("first partial");
        assert!(fixture.cache.manifest(&scope, MEMBER, &version).is_err());
        fixture
            .cache
            .receive_manifest_part(
                &scope,
                MEMBER,
                PERSON,
                &version,
                split,
                &encoded[split..],
                encoded.len(),
            )
            .expect("UTF8-safe variable offset");
        assert_eq!(
            fixture
                .cache
                .manifest(&scope, MEMBER, &version)
                .expect("received")
                .character["name"],
            manifest.character["name"]
        );
        assert!(fixture.cache.manifest(SCOPE, MEMBER, &version).is_err());
        fixture
            .cache
            .receive_asset_part(
                &scope,
                MEMBER,
                &version,
                &manifest.assets[0].asset_id,
                0,
                &Base64UrlUnpadded::encode_string(&bytes),
            )
            .expect("receive PNG");
        assert!(
            fixture
                .cache
                .has_blob(&manifest.assets[0])
                .expect("verified receiver cache")
        );
        assert!(
            fixture
                .cache
                .manifest(&format!("received:{}", "9".repeat(32)), MEMBER, &version)
                .is_err()
        );
        assert_eq!(
            fixture
                .cache
                .receive_manifest_part(
                    &scope,
                    MEMBER,
                    PERSON,
                    &version,
                    usize::MAX,
                    "x",
                    encoded.len()
                )
                .err(),
            Some("pixel_room.appearance_cache_invalid")
        );
    }

    #[test]
    fn personal_pixel_room_appearance_incomplete_versions_cannot_bypass_stage_bounds() {
        let fixture = Fixture::new();
        for nonce in 1_u128..=2 {
            fixture.mutate("pixel_room.appearance.publish.part",&json!({"content_version":format!("{nonce:064x}"),"part_index":1,"part_count":2,"total_byte_length":2,"fragment":"x"}),nonce).expect("bounded incomplete stage");
        }
        assert_eq!(fixture.mutate("pixel_room.appearance.publish.part",&json!({"content_version":"f".repeat(64),"part_index":1,"part_count":2,"total_byte_length":2,"fragment":"x"}),3).err(),Some("pixel_room.appearance_cache_quota_exceeded"));
        assert_eq!(
            fixture
                .cache
                .open()
                .expect("fixture DB")
                .query_row(
                    "SELECT count(DISTINCT version) FROM manifest_parts",
                    [],
                    |row| row.get::<_, u32>(0)
                )
                .expect("stage count"),
            2
        );
    }
}
