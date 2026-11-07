use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ConversationAttachmentMetadataV1, ConversationContentAttachmentV1, ConversationMediaRefV1,
    ConversationStickerMetadataV1,
};

pub(crate) const INVALID: &str = "conversation.sticker.request_invalid";
const STORAGE: &str = "conversation.sticker.storage_unavailable";
const CORRUPT: &str = "conversation.sticker.storage_invalid";
const CODEC_INVALID: &str = "conversation.sticker.codec_output_invalid";
const MAX_ORIGINAL_BYTES: u64 = 10 * 1024 * 1024;

pub(crate) struct ConversationStickerLibraryState {
    executable: PathBuf,
    lock: Mutex<()>,
    codec: Mutex<()>,
}

impl ConversationStickerLibraryState {
    pub(crate) fn new(program_root: &Path) -> Self {
        Self {
            executable: program_root.join("runtime/beichen-sidecar/beichen-sidecar.exe"),
            lock: Mutex::new(()),
            codec: Mutex::new(()),
        }
    }

    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, ()>, &'static str> {
        self.lock.lock().map_err(|_| STORAGE)
    }

    pub(crate) fn prepare_import(
        &self,
        workspace: &Path,
        source: &Path,
        guard: &dyn Fn() -> bool,
    ) -> Result<DecodedImport, &'static str> {
        let _codec = self
            .codec
            .try_lock()
            .map_err(|_| "conversation.sticker.import_busy")?;
        if !guard() {
            return Err("identity.context_changed");
        }
        let prepared = PreparedImport::new(workspace, source)?;
        if !safe_file(&self.executable)
            || self
                .executable
                .parent()
                .is_none_or(|path| safe_ancestors(path).is_err())
        {
            return Err("conversation.sticker.codec_unavailable");
        }
        let output = crate::vision_utility::run_bounded_process(
            self.executable.clone(),
            &prepared.library_root,
            "conversation-sticker-codec",
            [
                OsString::from("--conversation-image-codec"),
                OsString::from("--directory"),
                prepared.directory.as_os_str().to_owned(),
            ],
            Duration::from_secs(60),
            4096,
            Some(guard),
        )
        .map_err(|error| match error {
            crate::vision_utility::VisionUtilityError::Cancelled => "identity.context_changed",
            crate::vision_utility::VisionUtilityError::TimedOut => {
                "conversation.sticker.codec_timeout"
            }
            _ => "conversation.sticker.codec_unavailable",
        })?;
        if !guard() {
            return Err("identity.context_changed");
        }
        if !output.status.success() {
            return Err("conversation.sticker.image_invalid");
        }
        let description: CodecDescription =
            serde_json::from_slice(&output.stdout).map_err(|_| CODEC_INVALID)?;
        prepared.finish(description)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StickerImage {
    pub(crate) mime_type: String,
    pub(crate) size_bytes: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) animated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(from = "StoredImageInput")]
struct StoredImage {
    #[serde(flatten)]
    image: StickerImage,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredImageInput {
    mime_type: String,
    size_bytes: u64,
    width: u32,
    height: u32,
    animated: bool,
    sha256: String,
}

impl From<StoredImageInput> for StoredImage {
    fn from(value: StoredImageInput) -> Self {
        Self {
            image: StickerImage {
                mime_type: value.mime_type,
                size_bytes: value.size_bytes,
                width: value.width,
                height: value.height,
                animated: value.animated,
            },
            sha256: value.sha256,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CodecDescription {
    version: u16,
    original: StoredImage,
    small: Option<StoredImage>,
    small_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StickerItem {
    pub(crate) id: String,
    pub(crate) tags: Vec<String>,
    pub(crate) small: Option<StickerImage>,
    pub(crate) small_error: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct StickerQueryResult {
    pub(crate) total: u64,
    pub(crate) items: Vec<StickerItem>,
}

struct StoredItem {
    id: String,
    tags: Vec<String>,
    original: StoredImage,
    small: Option<StoredImage>,
    small_error: Option<String>,
}

impl StoredItem {
    fn public(&self) -> StickerItem {
        StickerItem {
            id: self.id.clone(),
            tags: self.tags.clone(),
            small: self.small.as_ref().map(|value| value.image.clone()),
            small_error: self.small_error.clone(),
        }
    }
}

pub(crate) struct StickerSnapshot {
    pub(crate) path: PathBuf,
    pub(crate) attachment_id: String,
    pub(crate) content: ConversationContentAttachmentV1,
}

pub(crate) struct StickerLibrary {
    root: PathBuf,
    connection: Connection,
}

impl StickerLibrary {
    pub(crate) fn open(workspace: &Path) -> Result<Self, &'static str> {
        let root = ensure_layout(workspace)?;
        let database = root.join("library.sqlite3");
        for path in [&database, &root.join("library.sqlite3-journal")] {
            match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.is_file() && !is_link(&metadata) => {}
                Ok(_) => return Err(CORRUPT),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(STORAGE),
            }
        }
        let connection = Connection::open_with_flags(
            database,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|_| STORAGE)?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(|_| STORAGE)?;
        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|_| CORRUPT)?;
        match version {
            0 => connection
                .execute_batch(
                    "BEGIN IMMEDIATE;
                CREATE TABLE stickers(
                    id TEXT PRIMARY KEY NOT NULL,
                    tags_json TEXT NOT NULL,
                    tags_search TEXT NOT NULL,
                    original_json TEXT NOT NULL,
                    small_json TEXT,
                    small_error TEXT,
                    created_ms INTEGER NOT NULL,
                    deleted INTEGER NOT NULL DEFAULT 0 CHECK(deleted IN (0,1))
                );
                CREATE INDEX stickers_created ON stickers(deleted,created_ms DESC,id);
                PRAGMA user_version=1;
                COMMIT;",
                )
                .map_err(|_| STORAGE)?,
            1 => {}
            _ => return Err("conversation.sticker.future_version"),
        }
        let library = Self { root, connection };
        library.cleanup_deleted();
        Ok(library)
    }

    pub(crate) fn query(
        &self,
        query: &str,
        limit: u32,
        offset: u32,
    ) -> Result<StickerQueryResult, &'static str> {
        let terms = query_terms(query)?;
        if !(1..=100).contains(&limit) {
            return Err(INVALID);
        }
        let mut filter = String::from("deleted=0");
        for index in 0..terms.len() {
            filter.push_str(&format!(" AND instr(tags_search,?{})>0", index + 1));
        }
        let total: u64 = self
            .connection
            .query_row(
                &format!("SELECT count(*) FROM stickers WHERE {filter}"),
                params_from_iter(terms.iter()),
                |row| row.get(0),
            )
            .map_err(|_| STORAGE)?;
        let mut statement = self
            .connection
            .prepare(&format!(
            "SELECT id,tags_json,original_json,small_json,small_error FROM stickers WHERE {filter}
            ORDER BY created_ms DESC,id LIMIT {limit} OFFSET {offset}"
        ))
            .map_err(|_| STORAGE)?;
        let rows = statement
            .query_map(params_from_iter(terms.iter()), stored_row)
            .map_err(|_| STORAGE)?;
        let mut items = Vec::new();
        for row in rows {
            items.push(parse_stored(row.map_err(|_| CORRUPT)?)?.public());
        }
        Ok(StickerQueryResult { total, items })
    }

    pub(crate) fn import(
        &mut self,
        decoded: DecodedImport,
        tags: &[String],
        now: u64,
    ) -> Result<StickerItem, &'static str> {
        let tags = normalize_tags(tags)?;
        if decoded.prepared.library_root != self.root {
            return Err(INVALID);
        }
        let id = crate::ipc::random_hex(16)?;
        let mut files = NewFiles::default();
        files.copy(
            &decoded.prepared.directory.join("input"),
            &self.original_path(&id),
            decoded.description.original.image.size_bytes,
        )?;
        if let Some(small) = &decoded.description.small {
            files.copy(
                &decoded.prepared.directory.join("small"),
                &self.small_path(&id),
                small.image.size_bytes,
            )?;
        }
        let item = StoredItem {
            id,
            tags,
            original: decoded.description.original,
            small: decoded.description.small,
            small_error: decoded.description.small_error,
        };
        self.connection.execute(
            "INSERT INTO stickers(id,tags_json,tags_search,original_json,small_json,small_error,created_ms)
            VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![item.id, json_string(&item.tags)?, search_text(&item.tags), json_string(&item.original)?,
                item.small.as_ref().map(json_string).transpose()?, item.small_error,
                i64::try_from(now).map_err(|_| INVALID)?],
        ).map_err(|_| STORAGE)?;
        files.0.clear();
        Ok(item.public())
    }

    pub(crate) fn update(&self, id: &str, tags: &[String]) -> Result<StickerItem, &'static str> {
        let mut item = self.item(id)?;
        let tags = normalize_tags(tags)?;
        self.connection
            .execute(
                "UPDATE stickers SET tags_json=?1,tags_search=?2 WHERE id=?3 AND deleted=0",
                params![json_string(&tags)?, search_text(&tags), id],
            )
            .map_err(|_| STORAGE)?;
        item.tags = tags;
        Ok(item.public())
    }

    pub(crate) fn delete(&self, id: &str) -> Result<(), &'static str> {
        self.item(id)?;
        self.connection
            .execute("UPDATE stickers SET deleted=1 WHERE id=?1", [id])
            .map_err(|_| STORAGE)?;
        self.purge_deleted(id)
    }

    pub(crate) fn snapshot(&self, person: &str, id: &str) -> Result<StickerSnapshot, &'static str> {
        let item = self.item(id)?;
        let small = item
            .small
            .as_ref()
            .ok_or("conversation.sticker.small_unavailable")?;
        let path = self.small_path(id);
        if !safe_file(&path)
            || fs::metadata(&path).map_err(|_| STORAGE)?.len() != small.image.size_bytes
        {
            return Err("conversation.sticker.small_unavailable");
        }
        let media_id = sha256(
            &serde_json::to_vec(&(
                "yichen.conversation.sticker.media.v1",
                person,
                id,
                &small.sha256,
            ))
            .map_err(|_| CORRUPT)?,
        );
        let content = ConversationContentAttachmentV1 {
            media_ref: ConversationMediaRefV1 {
                version: 1,
                media_id: media_id[..32].to_owned(),
                sha256: small.sha256.clone(),
                byte_length: small.image.size_bytes,
                mime_type: small.image.mime_type.clone(),
                width: small.image.width,
                height: small.image.height,
                animated: small.image.animated,
            },
            display_name: format!(
                "sticker-{id}.{}",
                extension(&small.image.mime_type).ok_or(CORRUPT)?
            ),
            metadata: ConversationAttachmentMetadataV1 {
                meme: None,
                sticker: Some(ConversationStickerMetadataV1 {
                    id: id.into(),
                    tags: item.tags,
                }),
            },
        };
        content.validate().map_err(|_| CORRUPT)?;
        let descriptor = serde_json::to_vec(&(
            "yichen.conversation.sticker.snapshot.v1",
            person,
            id,
            &content,
        ))
        .map_err(|_| CORRUPT)?;
        Ok(StickerSnapshot {
            path,
            attachment_id: format!("att_{}", &sha256(&descriptor)[..32]),
            content,
        })
    }

    fn item(&self, id: &str) -> Result<StoredItem, &'static str> {
        validate_id(id)?;
        let row = self.connection.query_row(
            "SELECT id,tags_json,original_json,small_json,small_error FROM stickers WHERE id=?1 AND deleted=0",
            [id], stored_row,
        ).optional().map_err(|_| STORAGE)?.ok_or("conversation.sticker.not_found")?;
        parse_stored(row)
    }

    fn original_path(&self, id: &str) -> PathBuf {
        self.root.join("originals").join(id)
    }
    fn small_path(&self, id: &str) -> PathBuf {
        self.root.join("small").join(id)
    }

    fn purge_deleted(&self, id: &str) -> Result<(), &'static str> {
        validate_id(id)?;
        for path in [self.original_path(id), self.small_path(id)] {
            remove_owned_file(&path)?;
        }
        self.connection
            .execute("DELETE FROM stickers WHERE id=?1 AND deleted=1", [id])
            .map_err(|_| STORAGE)?;
        Ok(())
    }

    fn cleanup_deleted(&self) {
        // A deletion stays unavailable if file cleanup was interrupted. Only
        // these explicit tombstones are retried; unrelated files are untouched.
        let Ok(mut statement) = self
            .connection
            .prepare("SELECT id FROM stickers WHERE deleted=1 LIMIT 100")
        else {
            return;
        };
        let Ok(rows) = statement.query_map([], |row| row.get::<_, String>(0)) else {
            return;
        };
        let ids: Vec<String> = rows.filter_map(Result::ok).collect();
        drop(statement);
        for id in ids {
            let _ = self.purge_deleted(&id);
        }
    }
}

type StoredRow = (String, String, String, Option<String>, Option<String>);
fn stored_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}
fn parse_stored(row: StoredRow) -> Result<StoredItem, &'static str> {
    let (id, tags, original, small, small_error) = row;
    validate_id(&id).map_err(|_| CORRUPT)?;
    let tags: Vec<String> = serde_json::from_str(&tags).map_err(|_| CORRUPT)?;
    if normalize_tags(&tags).map_err(|_| CORRUPT)? != tags {
        return Err(CORRUPT);
    }
    let original: StoredImage = serde_json::from_str(&original).map_err(|_| CORRUPT)?;
    validate_original(&original).map_err(|_| CORRUPT)?;
    let small: Option<StoredImage> = small
        .map(|value| serde_json::from_str(&value))
        .transpose()
        .map_err(|_| CORRUPT)?;
    validate_small(&original, small.as_ref(), small_error.as_deref()).map_err(|_| CORRUPT)?;
    Ok(StoredItem {
        id,
        tags,
        original,
        small,
        small_error,
    })
}
fn json_string(value: &impl Serialize) -> Result<String, &'static str> {
    serde_json::to_string(value).map_err(|_| CORRUPT)
}
pub(crate) fn normalize_tags(tags: &[String]) -> Result<Vec<String>, &'static str> {
    if tags.is_empty() || tags.len() > 64 {
        return Err(INVALID);
    }
    let mut seen = BTreeSet::new();
    let mut normalized = Vec::new();
    for value in tags {
        let tag = value.trim();
        if tag.is_empty() || tag.chars().count() > 32 || tag.chars().any(char::is_control) {
            return Err(INVALID);
        }
        if seen.insert(tag.to_owned()) {
            normalized.push(tag.to_owned());
        }
    }
    Ok(normalized)
}
pub(crate) fn validate_id(id: &str) -> Result<(), &'static str> {
    if id.len() != 32
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(INVALID);
    }
    Ok(())
}
fn query_terms(query: &str) -> Result<Vec<String>, &'static str> {
    if query.chars().count() > 128
        || query
            .chars()
            .any(|value| value.is_control() && !value.is_whitespace())
    {
        return Err(INVALID);
    }
    Ok(query
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}
fn search_text(tags: &[String]) -> String {
    tags.iter()
        .map(|tag| tag.to_lowercase())
        .collect::<Vec<_>>()
        .join("\n")
}
fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}
fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn validate_original(value: &StoredImage) -> Result<(), &'static str> {
    let image = &value.image;
    if !valid_digest(&value.sha256)
        || image.size_bytes == 0
        || image.size_bytes > MAX_ORIGINAL_BYTES
        || image.width == 0
        || image.height == 0
        || image.width > 4096
        || image.height > 4096
        || (extension(&image.mime_type).is_none() && image.mime_type != "image/bmp")
    {
        return Err(CODEC_INVALID);
    }
    Ok(())
}
fn validate_small(
    original: &StoredImage,
    small: Option<&StoredImage>,
    error: Option<&str>,
) -> Result<(), &'static str> {
    match small {
        Some(small) => {
            if error.is_some()
                || !valid_digest(&small.sha256)
                || small.image.animated != original.image.animated
                || small.image.size_bytes > original.image.size_bytes
            {
                return Err(CODEC_INVALID);
            }
            let image = &small.image;
            ConversationContentAttachmentV1 {
                media_ref: ConversationMediaRefV1 {
                    version: 1,
                    media_id: "a".repeat(32),
                    sha256: small.sha256.clone(),
                    byte_length: image.size_bytes,
                    mime_type: image.mime_type.clone(),
                    width: image.width,
                    height: image.height,
                    animated: image.animated,
                },
                display_name: "sticker.png".into(),
                metadata: ConversationAttachmentMetadataV1 {
                    meme: None,
                    sticker: Some(ConversationStickerMetadataV1 {
                        id: "validation".into(),
                        tags: vec!["validation".into()],
                    }),
                },
            }
            .validate()
            .map_err(|_| CODEC_INVALID)?;
        }
        None => {
            if error.is_none_or(|code| {
                code.is_empty()
                    || code.len() > 128
                    || !code
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            }) {
                return Err(CODEC_INVALID);
            }
        }
    }
    Ok(())
}

struct PreparedImport {
    library_root: PathBuf,
    directory: PathBuf,
    original_size: u64,
    original_sha256: String,
}
pub(crate) struct DecodedImport {
    prepared: PreparedImport,
    description: CodecDescription,
}

impl PreparedImport {
    fn new(workspace: &Path, source: &Path) -> Result<Self, &'static str> {
        let library_root = ensure_layout(workspace)?;
        let directory = library_root.join(".tmp").join(crate::ipc::random_hex(16)?);
        fs::create_dir(&directory).map_err(|_| STORAGE)?;
        let mut prepared = Self {
            library_root,
            directory,
            original_size: 0,
            original_sha256: String::new(),
        };
        if !safe_file(source) {
            return Err("conversation.sticker.image_invalid");
        }
        let mut bytes = Vec::new();
        File::open(source)
            .map_err(|_| "conversation.sticker.image_invalid")?
            .take(MAX_ORIGINAL_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| STORAGE)?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_ORIGINAL_BYTES {
            return Err("conversation.sticker.image_invalid");
        }
        let mut input = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(prepared.directory.join("input"))
            .map_err(|_| STORAGE)?;
        input
            .write_all(&bytes)
            .and_then(|_| input.sync_all())
            .map_err(|_| STORAGE)?;
        prepared.original_size = bytes.len() as u64;
        prepared.original_sha256 = sha256(&bytes);
        Ok(prepared)
    }

    fn finish(self, description: CodecDescription) -> Result<DecodedImport, &'static str> {
        validate_original(&description.original)?;
        validate_small(
            &description.original,
            description.small.as_ref(),
            description.small_error.as_deref(),
        )?;
        if description.version != 1
            || description.original.image.size_bytes != self.original_size
            || description.original.sha256 != self.original_sha256
        {
            return Err(CODEC_INVALID);
        }
        if let Some(small) = &description.small {
            let path = self.directory.join("small");
            if !safe_file(&path) {
                return Err(CODEC_INVALID);
            }
            let mut bytes = Vec::new();
            File::open(path)
                .map_err(|_| CODEC_INVALID)?
                .take(1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| CODEC_INVALID)?;
            if bytes.len() as u64 != small.image.size_bytes || sha256(&bytes) != small.sha256 {
                return Err(CODEC_INVALID);
            }
        } else {
            match fs::symlink_metadata(self.directory.join("small")) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(CODEC_INVALID),
            }
        }
        Ok(DecodedImport {
            prepared: self,
            description,
        })
    }
}
impl Drop for PreparedImport {
    fn drop(&mut self) {
        if safe_ancestors(&self.directory).is_ok() {
            let _ = remove_owned_file(&self.directory.join("input"));
            let _ = remove_owned_file(&self.directory.join("small"));
            let _ = fs::remove_dir(&self.directory);
        }
    }
}
#[derive(Default)]
struct NewFiles(Vec<PathBuf>);
impl NewFiles {
    fn copy(&mut self, source: &Path, target: &Path, size: u64) -> Result<(), &'static str> {
        if !safe_file(source) {
            return Err(CORRUPT);
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map_err(|_| STORAGE)?;
        self.0.push(target.to_path_buf());
        let copied = std::io::copy(
            &mut File::open(source).map_err(|_| STORAGE)?.take(size + 1),
            &mut output,
        )
        .map_err(|_| STORAGE)?;
        if copied != size {
            return Err(CORRUPT);
        }
        output.sync_all().map_err(|_| STORAGE)
    }
}
impl Drop for NewFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = remove_owned_file(path);
        }
    }
}

fn ensure_layout(workspace: &Path) -> Result<PathBuf, &'static str> {
    if !workspace.is_absolute() {
        return Err(INVALID);
    }
    safe_ancestors(workspace)?;
    fs::create_dir_all(workspace).map_err(|_| STORAGE)?;
    let root = workspace.join("conversation-stickers");
    for path in [
        &root,
        &root.join("originals"),
        &root.join("small"),
        &root.join(".tmp"),
    ] {
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(STORAGE),
        }
        safe_ancestors(path)?;
    }
    let output = root
        .join("runtime_state")
        .join("conversation-sticker-codec")
        .join("utility-output");
    safe_ancestors(&output)?;
    fs::create_dir_all(&output).map_err(|_| STORAGE)?;
    safe_ancestors(&output)?;
    Ok(root)
}
fn safe_ancestors(path: &Path) -> Result<(), &'static str> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => {}
            Ok(_) => return Err(CORRUPT),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(STORAGE),
        }
    }
    Ok(())
}
fn is_link(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        return metadata.file_attributes() & 0x400 != 0;
    }
    #[cfg(not(windows))]
    {
        false
    }
}
fn safe_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file() && !is_link(&metadata))
}
fn remove_owned_file(path: &Path) -> Result<(), &'static str> {
    safe_ancestors(path.parent().ok_or(CORRUPT)?)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !is_link(&metadata) => {
            fs::remove_file(path).map_err(|_| STORAGE)
        }
        Ok(_) => Err(CORRUPT),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(STORAGE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ORIGINAL: &[u8] = b"synthetic complete original image bytes";
    const SMALL: &[u8] = b"small bytes";

    struct Root(PathBuf);
    impl Root {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-sticker-test-{}",
                crate::ipc::random_hex(16).unwrap()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn workspace(&self) -> PathBuf {
            self.0.join("personal-workspace")
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            assert_eq!(self.0.parent(), Some(std::env::temp_dir().as_path()));
            assert!(
                self.0
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("yichen-sticker-test-")
            );
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn image(bytes: &[u8], mime: &str) -> StoredImage {
        serde_json::from_value(json!({"mime_type":mime,"size_bytes":bytes.len(),"width":64,
            "height":48,"animated":false,"sha256":sha256(bytes)}))
        .unwrap()
    }

    fn prepared(root: &Root) -> PreparedImport {
        let selected = root
            .0
            .join(format!("selected-{}", crate::ipc::random_hex(8).unwrap()));
        fs::write(&selected, ORIGINAL).unwrap();
        PreparedImport::new(&root.workspace(), &selected).unwrap()
    }

    fn decoded(root: &Root, small: bool) -> DecodedImport {
        let prepared = prepared(root);
        if small {
            fs::write(prepared.directory.join("small"), SMALL).unwrap();
        }
        prepared
            .finish(CodecDescription {
                version: 1,
                original: image(ORIGINAL, "image/bmp"),
                small: small.then(|| image(SMALL, "image/png")),
                small_error: (!small).then(|| "small_encode_failed".into()),
            })
            .unwrap()
    }

    #[test]
    fn sticker_library_requires_custom_trimmed_bounded_unique_tags() {
        assert_eq!(
            normalize_tags(&[" happy ".into(), "happy".into(), "quiet".into()]).unwrap(),
            vec!["happy", "quiet"]
        );
        for tags in [
            vec![],
            vec![" ".into()],
            vec!["a\nb".into()],
            vec!["x".repeat(33)],
            vec!["x".into(); 65],
        ] {
            assert!(normalize_tags(&tags).is_err());
        }
        assert!(normalize_tags(&["\u{4e2d}".repeat(32)]).is_ok());
        assert!(normalize_tags(&["\u{4e2d}".repeat(33)]).is_err());
        let tags = (0..64)
            .map(|index| format!("tag-{index}"))
            .collect::<Vec<_>>();
        assert_eq!(normalize_tags(&tags).unwrap().len(), 64);
    }

    #[test]
    fn sticker_library_import_retains_exact_original_and_reuses_persisted_small_after_restart() {
        let root = Root::new();
        let mut library = StickerLibrary::open(&root.workspace()).unwrap();
        assert!(
            library
                .import(decoded(&root, true), &["happy".into()], u64::MAX)
                .is_err()
        );
        assert_eq!(
            fs::read_dir(library.root.join("originals"))
                .unwrap()
                .count(),
            0
        );
        assert_eq!(fs::read_dir(library.root.join("small")).unwrap().count(), 0);
        let item = library
            .import(decoded(&root, true), &["happy".into()], 1)
            .unwrap();
        assert_eq!(fs::read(library.original_path(&item.id)).unwrap(), ORIGINAL);
        assert_eq!(fs::read(library.small_path(&item.id)).unwrap(), SMALL);
        assert_eq!(fs::read_dir(library.root.join(".tmp")).unwrap().count(), 0);
        drop(library);
        let library = StickerLibrary::open(&root.workspace()).unwrap();
        let result = library.query("happy", 30, 0).unwrap();
        assert_eq!(result.items, vec![item.clone()]);
        assert_eq!(
            library
                .snapshot(&"1".repeat(64), &item.id)
                .unwrap()
                .content
                .media_ref
                .sha256,
            sha256(SMALL)
        );
        let public = serde_json::to_string(&result).unwrap();
        for private in ["original", "sha256", "path", "reference_id", ".tmp"] {
            assert!(!public.contains(private), "{private}");
        }
    }

    #[test]
    fn sticker_library_small_failure_keeps_original_but_never_falls_back_for_stage() {
        let root = Root::new();
        let mut library = StickerLibrary::open(&root.workspace()).unwrap();
        let item = library
            .import(decoded(&root, false), &["animation".into()], 1)
            .unwrap();
        assert!(item.small.is_none());
        assert_eq!(item.small_error.as_deref(), Some("small_encode_failed"));
        assert_eq!(fs::read(library.original_path(&item.id)).unwrap(), ORIGINAL);
        assert!(!library.small_path(&item.id).exists());
        assert!(matches!(
            library.snapshot(&"1".repeat(64), &item.id),
            Err("conversation.sticker.small_unavailable")
        ));
        assert_eq!(library.query("animation", 30, 0).unwrap().total, 1);
    }

    #[test]
    fn sticker_library_tag_search_pagination_and_snapshot_freeze_are_independent_of_bytes() {
        let root = Root::new();
        let mut library = StickerLibrary::open(&root.workspace()).unwrap();
        let first = library
            .import(decoded(&root, true), &["Happy".into(), "Quiet".into()], 1)
            .unwrap();
        let second = library
            .import(decoded(&root, true), &["happy".into(), "bright".into()], 2)
            .unwrap();
        let both = library.query("HAPPY", 1, 0).unwrap();
        assert_eq!(both.total, 2);
        assert_eq!(both.items[0].id, second.id);
        assert_eq!(library.query("happy", 1, 1).unwrap().items[0].id, first.id);
        assert_eq!(
            library.query("happy quiet", 30, 0).unwrap().items[0].id,
            first.id
        );
        assert_eq!(library.query("happy missing", 30, 0).unwrap().total, 0);
        assert!(library.query("", 101, 0).is_err());
        let old = library.snapshot(&"1".repeat(64), &first.id).unwrap();
        library
            .update(&first.id, &["new".into(), "tags".into()])
            .unwrap();
        let new = library.snapshot(&"1".repeat(64), &first.id).unwrap();
        assert_eq!(old.content.media_ref, new.content.media_ref);
        assert_ne!(old.attachment_id, new.attachment_id);
        assert_eq!(
            old.content.metadata.sticker.unwrap().tags,
            vec!["Happy", "Quiet"]
        );
        assert_eq!(
            new.content.metadata.sticker.unwrap().tags,
            vec!["new", "tags"]
        );
        assert_eq!(fs::read(new.path).unwrap(), SMALL);
        assert_eq!(library.query("quiet", 30, 0).unwrap().total, 0);
        let source_root = library.root.clone();
        library.delete(&first.id).unwrap();
        assert!(matches!(
            library.snapshot(&"1".repeat(64), &first.id),
            Err("conversation.sticker.not_found")
        ));
        assert!(!source_root.join("originals").join(&first.id).exists());
        assert!(!source_root.join("small").join(&first.id).exists());
        assert!(validate_id("../outside").is_err());
    }

    #[test]
    fn sticker_library_rejects_forged_codec_hash_and_animation_flattening_before_commit() {
        let root = Root::new();
        for mismatch in ["hash", "original", "flatten", "version"] {
            let prepared = prepared(&root);
            let directory = prepared.directory.clone();
            fs::write(directory.join("small"), SMALL).unwrap();
            let mut description = CodecDescription {
                version: 1,
                original: image(ORIGINAL, "image/png"),
                small: Some(image(SMALL, "image/png")),
                small_error: None,
            };
            match mismatch {
                "hash" => description.small.as_mut().unwrap().sha256 = "f".repeat(64),
                "original" => description.original.sha256 = "f".repeat(64),
                "flatten" => description.original.image.animated = true,
                "version" => description.version = 2,
                _ => unreachable!(),
            }
            assert!(prepared.finish(description).is_err(), "{mismatch}");
            assert!(!directory.exists());
        }
        let oversized = root.0.join("oversized");
        File::create(&oversized)
            .unwrap()
            .set_len(MAX_ORIGINAL_BYTES + 1)
            .unwrap();
        assert!(PreparedImport::new(&root.workspace(), &oversized).is_err());
        assert!(
            serde_json::from_value::<StoredImage>(
                json!({"mime_type":"image/png","size_bytes":1,"width":1,
            "height":1,"animated":false,"sha256":"a".repeat(64),"path":"private"})
            )
            .is_err()
        );
    }

    #[test]
    fn sticker_library_owner_paths_future_schema_and_interrupted_delete_fail_closed() {
        let root = Root::new();
        let mut library = StickerLibrary::open(&root.workspace()).unwrap();
        let item = library
            .import(decoded(&root, true), &["owner".into()], 1)
            .unwrap();
        let other = StickerLibrary::open(&root.0.join("other-person-workspace")).unwrap();
        assert!(matches!(
            other.snapshot(&"2".repeat(64), &item.id),
            Err("conversation.sticker.not_found")
        ));
        fs::remove_file(library.original_path(&item.id)).unwrap();
        fs::create_dir(library.original_path(&item.id)).unwrap();
        assert!(library.delete(&item.id).is_err());
        assert_eq!(library.query("", 30, 0).unwrap().total, 0);
        fs::remove_dir(library.original_path(&item.id)).unwrap();
        drop(library);
        let library = StickerLibrary::open(&root.workspace()).unwrap();
        assert!(!library.small_path(&item.id).exists());
        library
            .connection
            .pragma_update(None, "user_version", 99)
            .unwrap();
        drop(library);
        assert!(matches!(
            StickerLibrary::open(&root.workspace()),
            Err("conversation.sticker.future_version")
        ));
        let state = ConversationStickerLibraryState::new(&root.0);
        assert_eq!(
            state.executable,
            root.0.join("runtime/beichen-sidecar/beichen-sidecar.exe")
        );
    }
}
