use super::files::{child, read_bytes, resolve, root_dir, stamp};
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, VecDeque},
    ffi::OsStr,
    sync::Mutex,
};
use yichen_contracts::XingshiKnowledgeMaterialEntryInput;
use yichen_file_native::{NativeDirectory, NativeError, ObjectSnapshot};
use yichen_resource::{
    ResourceDatabaseCommitRequest, commit_resource_database_index_with_admission,
    read_resource_database_published_document, resolve_current_resource_database_source,
};

const DOCUMENT_LIMIT: u64 = 512 * 1024 * 1024;
const IMAGE_LIMIT: u64 = 32 * 1024 * 1024;
const PAGE: usize = 256 * 1024;
const BAD_IMAGE: &str = "resource_manager.database_image_invalid";
const ARTIFACT: &str = "resource_manager.database_artifact_unavailable";
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// Both portable package images and large IPC readbacks are immutable by digest.
fn write_once(dir: &NativeDirectory, name: &str, bytes: &[u8]) -> Result<()> {
    match dir.create_staged_file_writer(name, bytes.len() as u64) {
        Ok(mut out) => {
            for part in bytes.chunks(1024 * 1024) {
                out.write_chunk(part).map_err(|_| ARTIFACT)?;
            }
            out.finish().map_err(|_| ARTIFACT)
        }
        Err(NativeError::Conflict) => {
            if read_bytes(dir, name, bytes.len() as u64)? == bytes {
                Ok(())
            } else {
                Err(CHANGED)
            }
        }
        Err(_) => Err(ARTIFACT),
    }
}

pub(super) fn read(catalog: &Catalog<'_>, root: &Path, target: Target) -> Result<Value> {
    let (path, _) = catalog.current(&target)?;
    let Some(p) =
        read_resource_database_published_document(&path, target.resource_id, &target.item_id)
            .map_err(|e| e.code())?
    else {
        return Ok(Value::Null);
    };
    let ref_id = p.section.section_sha256.clone();
    let result = json!({"section":p.section,"document":p.document,"credential_revision":p.credential_revision});
    let bytes = serde_json::to_vec(&result).map_err(|_| ARTIFACT)?;
    if bytes.len() < 8 * 1024 * 1024 {
        return Ok(result);
    }
    let digest = sha(&bytes);
    let name = format!("{digest}.json");
    write_once(&child(&root_dir(root)?, "readback", true)?, &name, &bytes)?;
    Ok(
        json!({"readback_ref":format!("readback/{name}"),"readback_sha256":digest,"section_sha256":ref_id}),
    )
}

#[derive(Deserialize)]
pub(super) struct Publish {
    #[serde(flatten)]
    source: SourceRequest,
    stamp: String,
    source_sha256: String,
    item_projection_sha256: String,
    ingest_id: String,
    method: String,
    expected_previous_section_sha256: Option<String>,
    payload_ref: String,
}
#[derive(Deserialize)]
struct Payload {
    material_ref: String,
    entries: Vec<XingshiKnowledgeMaterialEntryInput>,
}

pub(super) fn publish<G>(
    catalog: &Catalog<'_>,
    root: &Path,
    req: Publish,
    require_current: &dyn Fn() -> Result<()>,
    enter: impl FnOnce() -> Result<G>,
) -> Result<Value> {
    let tx_id = req
        .ingest_id
        .strip_prefix("database_slice_")
        .filter(|s| lower_hex(s, 32))
        .ok_or(INVALID)?;
    if !lower_hex(&req.source_sha256, 64)
        || !lower_hex(&req.item_projection_sha256, 64)
        || req
            .expected_previous_section_sha256
            .as_ref()
            .is_some_and(|s| !lower_hex(s, 64))
        || req.payload_ref != format!("handoff/database_slice_{tx_id}.json")
    {
        return Err(INVALID);
    }
    let source = resolve(catalog, &req.source)?;
    if stamp(source.snapshot) != req.stamp || source.projection != req.item_projection_sha256 {
        return Err(CHANGED);
    }
    let id = &req.source.target;
    let expected = resolve_current_resource_database_source(
        &source.credential,
        id.resource_id,
        &id.item_id,
        &req.source.relative_ref,
    )
    .map_err(|e| e.code())?;
    if expected.source_sha256 != req.source_sha256
        || expected.item_projection_sha256 != source.projection
    {
        return Err(CHANGED);
    }

    let scratch = root_dir(root)?;
    let handoff = child(&scratch, "handoff", false)?;
    let payload: Payload = serde_json::from_slice(&read_bytes(
        &handoff,
        &format!("{}.json", req.ingest_id),
        DOCUMENT_LIMIT,
    )?)
    .map_err(|_| INVALID)?;
    let key = sha(
        &serde_json::to_vec(&(&id.entry_id, id.resource_id, &id.item_id)).map_err(|_| INVALID)?,
    );
    let material_ref = format!(
        "work/{}/{}/{key}/material",
        req.source_sha256, source.extension
    );
    if payload.material_ref != material_ref {
        return Err(INVALID);
    }
    let mut material = scratch;
    for component in material_ref.split('/') {
        material = child(&material, component, false)?;
    }
    let markdown = read_bytes(&material, "material.md", DOCUMENT_LIMIT)?;
    let mut copied = BTreeSet::new();
    for entry in &payload.entries {
        let Some(images) = entry
            .attributes
            .pointer("/yichen_database_slice/images")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for image in images {
            let asset = Asset::from_metadata(image)?;
            if !copied.insert(asset.name.clone()) {
                continue;
            }
            let folder = child(&material, "assets", false)?;
            let bytes = read_bytes(&folder, &asset.name, IMAGE_LIMIT)?;
            asset.verify(&bytes)?;
            require_current()?;
            let dir = assets_dir(source.credential.parent().ok_or(UNAVAILABLE)?, true)?;
            write_once(&dir, &asset.name, &bytes)?;
        }
    }
    require_current()?;
    let result = commit_resource_database_index_with_admission(
        ResourceDatabaseCommitRequest {
            credential_path: &source.credential,
            resource_id: id.resource_id,
            expected_source: &expected,
            classification_id: &req.method,
            ingest_id: &req.ingest_id,
            resource_copy_bytes: &markdown,
            entries: &payload.entries,
            indexed_at_unix_ms: now_ms(),
            expected_previous_section_sha256: req.expected_previous_section_sha256.as_deref(),
        },
        || enter().ok(),
    )
    .map_err(|e| e.code())?;
    Ok(json!({"section":result.section,"credential_revision":result.credential_revision}))
}

fn assets_dir(package: &Path, create: bool) -> Result<NativeDirectory> {
    let mut dir = root_dir(package)?;
    for part in yichen_resource::RESOURCE_DATABASE_COPY_DIRECTORY
        .split('/')
        .chain(["assets"])
    {
        dir = child(&dir, part, create)?;
    }
    Ok(dir)
}
#[derive(Clone)]
struct Asset {
    name: String,
    digest: String,
    mime: &'static str,
}
impl Asset {
    fn from_metadata(image: &Value) -> Result<Self> {
        let name = image["path"]
            .as_str()
            .and_then(|s| s.strip_prefix("assets/"))
            .ok_or(BAD_IMAGE)?;
        let (hash, ext) = name.split_once('.').ok_or(BAD_IMAGE)?;
        if !lower_hex(hash, 64)
            || image
                .get("sha256")
                .and_then(Value::as_str)
                .is_some_and(|v| v != hash)
        {
            return Err(BAD_IMAGE);
        }
        let mime = match ext {
            "png" => "image/png",
            "jpeg" | "jpg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => return Err(BAD_IMAGE),
        };
        if image
            .get("mime_type")
            .and_then(Value::as_str)
            .is_some_and(|v| v != mime)
        {
            return Err(BAD_IMAGE);
        }
        Ok(Self {
            name: name.into(),
            digest: hash.into(),
            mime,
        })
    }
    fn verify(&self, bytes: &[u8]) -> Result<()> {
        let signature = match self.mime {
            "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
            "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
            "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
            _ => false,
        };
        if !signature || sha(bytes) != self.digest {
            return Err(BAD_IMAGE);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
pub(super) struct ImageRequest {
    #[serde(flatten)]
    target: Target,
    publication_ref: String,
    slice_id: String,
    image_index: usize,
    #[serde(default)]
    offset: usize,
}

#[derive(Clone, PartialEq)]
struct Pin(String, PathBuf, u64, String, String, String, usize);
#[derive(Default)]
pub(super) struct ImageCache(Mutex<VecDeque<(Pin, Asset, ObjectSnapshot)>>);
impl ImageCache {
    pub(super) fn read(&self, catalog: &Catalog<'_>, req: ImageRequest) -> Result<Value> {
        if !lower_hex(&req.publication_ref, 64)
            || req.offset % PAGE != 0
            || req.offset as u64 >= IMAGE_LIMIT
        {
            return Err(INVALID);
        }
        let id = &req.target;
        let (credential, _) = catalog.current(id)?;
        let section =
            read_resource_database_publication_head(&credential, id.resource_id, &id.item_id)
                .map_err(|e| e.code())?;
        if section.is_none_or(|s| s.section_sha256 != req.publication_ref) {
            return Ok(json!({"status":"publication_changed"}));
        }
        let pin = Pin(
            catalog.owner.into(),
            credential.clone(),
            id.resource_id,
            id.item_id.clone(),
            req.publication_ref.clone(),
            req.slice_id.clone(),
            req.image_index,
        );
        let cached = self
            .0
            .lock()
            .map_err(|_| ARTIFACT)?
            .iter()
            .find(|(p, _, _)| *p == pin)
            .map(|(_, asset, snap)| (asset.clone(), *snap));
        let dir = assets_dir(credential.parent().ok_or(UNAVAILABLE)?, false)?;
        let (asset, known) = match cached {
            Some((asset, snapshot)) => (asset, Some(snapshot)),
            None => {
                let p = read_resource_database_published_document(
                    &credential,
                    id.resource_id,
                    &id.item_id,
                )
                .map_err(|e| e.code())?
                .ok_or(CHANGED)?;
                if p.section.section_sha256 != req.publication_ref {
                    return Ok(json!({"status":"publication_changed"}));
                }
                let metadata = p
                    .document
                    .entries
                    .iter()
                    .find(|e| e.node_key == req.slice_id)
                    .and_then(|e| e.attributes.pointer("/yichen_database_slice/images"))
                    .and_then(|images| images.get(req.image_index))
                    .ok_or(BAD_IMAGE)?;
                (Asset::from_metadata(metadata)?, None)
            }
        };
        let mut file = dir
            .open_file(OsStr::new(&asset.name), false)
            .map_err(|_| ARTIFACT)?;
        let snapshot = file.snapshot().map_err(|_| ARTIFACT)?;
        if snapshot.length > IMAGE_LIMIT || req.offset as u64 >= snapshot.length {
            return Err(INVALID);
        }
        if known != Some(snapshot) {
            let bytes = super::files::read_open(&mut file, snapshot, IMAGE_LIMIT)?;
            asset.verify(&bytes)?;
            if file.snapshot().map_err(|_| ARTIFACT)? != snapshot {
                return Err(CHANGED);
            }
            let mut cache = self.0.lock().map_err(|_| ARTIFACT)?;
            cache.retain(|(p, _, _)| *p != pin);
            if cache.len() >= 32 {
                cache.pop_front();
            }
            cache.push_back((pin, asset.clone(), snapshot));
        }
        let end = (req.offset + PAGE).min(snapshot.length as usize);
        let bytes = file
            .read_range(snapshot, req.offset as u64, (end - req.offset) as u32)
            .map_err(|_| CHANGED)?;
        Ok(
            json!({"mime_type":asset.mime,"data_base64":STANDARD.encode(bytes),"sha256":asset.digest,
            "total_bytes":snapshot.length,"offset":req.offset,"next_offset":(end < snapshot.length as usize).then_some(end)}),
        )
    }
}
