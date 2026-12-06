//! A conservative read-only consumer of the original document-store v1 heads.
//! It never chooses a new head, repairs a store, or recursively deletes data.
use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use super::super::{
    ComponentUserDataMutationResult, MAX_FILE_BYTES, MAX_LIST_ENTRIES, relative_segments,
};

const REFUSED: &str = "component.user_data_gc_refused";
const UNKNOWN: &str = "component.user_data_write_outcome_unknown";
const HEAD_BYTES: usize = 16 * 1024;
const DOCUMENT_BYTES: u64 = 16 * 1024 * 1024;
const CHUNK_BYTES: u64 = 192 * 1024;
const DOCUMENT_VERSION: u16 = 1;
const FORMAT: &str = "yichen-user-data-document";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    format: String,
    version: u16,
    revision: u64,
    #[serde(rename = "sizeBytes")]
    size_bytes: u64,
    sha256: String,
    chunks: Vec<Chunk>,
    checksum: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Chunk {
    sha256: String,
    #[serde(rename = "sizeBytes")]
    size_bytes: u64,
}

// JSON.stringify preserves both head and chunk property order. Keep that order
// through Serde rather than changing the application's global JSON features.
#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Scalar {
    Text(String),
    Number(u64),
}

struct OrderedChunk(Vec<(String, Scalar)>);
impl<'de> Deserialize<'de> for OrderedChunk {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = OrderedChunk;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("two original chunk fields")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = Vec::new();
                while let Some(field) = map.next_entry::<String, Scalar>()? {
                    if fields.len() >= 2 {
                        return Err(serde::de::Error::custom("chunk fields exceeded"));
                    }
                    fields.push(field);
                }
                Ok(OrderedChunk(fields))
            }
        }
        deserializer.deserialize_map(Fields)
    }
}
impl Serialize for OrderedChunk {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum HeadValue {
    Scalar(Scalar),
    Chunks(Vec<OrderedChunk>),
}
struct UnsignedHead(Vec<(String, HeadValue)>);
impl<'de> Deserialize<'de> for UnsignedHead {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = UnsignedHead;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("seven original head fields")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = Vec::new();
                let mut seen = 0;
                while let Some(key) = map.next_key::<String>()? {
                    seen += 1;
                    if seen > 7 {
                        return Err(serde::de::Error::custom("head fields exceeded"));
                    }
                    if key == "checksum" {
                        let _: String = map.next_value()?;
                    } else {
                        fields.push((key, map.next_value()?));
                    }
                }
                Ok(UnsignedHead(fields))
            }
        }
        deserializer.deserialize_map(Fields)
    }
}
impl Serialize for UnsignedHead {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn decode_head(bytes: &[u8]) -> Result<Head, &'static str> {
    if bytes.is_empty() || bytes.len() > HEAD_BYTES {
        return Err(REFUSED);
    }
    let head: Head = yichen_interconnect::decode_strict_json(bytes).map_err(|_| REFUSED)?;
    if head.format != FORMAT
        || head.version != DOCUMENT_VERSION
        || head.revision == 0
        || head.revision > 9_007_199_254_740_991
        || head.size_bytes == 0
        || head.size_bytes > DOCUMENT_BYTES
        || !valid_sha(&head.sha256)
        || !valid_sha(&head.checksum)
        || head.chunks.is_empty()
        || head.chunks.len() > DOCUMENT_BYTES.div_ceil(CHUNK_BYTES) as usize
    {
        return Err(REFUSED);
    }
    let mut total = 0_u64;
    for chunk in &head.chunks {
        if !valid_sha(&chunk.sha256) || chunk.size_bytes == 0 || chunk.size_bytes > CHUNK_BYTES {
            return Err(REFUSED);
        }
        total = total.checked_add(chunk.size_bytes).ok_or(REFUSED)?;
    }
    let unsigned: UnsignedHead = serde_json::from_slice(bytes).map_err(|_| REFUSED)?;
    let checksum = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&unsigned).map_err(|_| REFUSED)?)
    );
    if total != head.size_bytes || checksum != head.checksum {
        return Err(REFUSED);
    }
    Ok(head)
}

fn unsafe_metadata(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

pub(super) fn reject_existing_reparse_chain(
    base: &Path,
    target: &Path,
) -> Result<(), &'static str> {
    const UNSAFE: &str = "component.user_data_path_unsafe";
    let metadata = fs::symlink_metadata(base).map_err(|_| UNSAFE)?;
    if unsafe_metadata(&metadata) || !metadata.is_dir() {
        return Err(UNSAFE);
    }
    let mut current = base.to_path_buf();
    let segments: Vec<_> = target
        .strip_prefix(base)
        .map_err(|_| UNSAFE)?
        .components()
        .collect();
    for (index, component) in segments.iter().enumerate() {
        let Component::Normal(segment) = component else {
            return Err(UNSAFE);
        };
        current.push(segment);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(UNSAFE),
        };
        if unsafe_metadata(&metadata)
            || index + 1 < segments.len() && !metadata.is_dir()
            || !metadata.is_dir() && !metadata.is_file()
        {
            return Err(UNSAFE);
        }
    }
    Ok(())
}

fn directory_chain(base: &Path, target: &Path) -> Result<(), &'static str> {
    let mut current = base.to_path_buf();
    let metadata = fs::symlink_metadata(&current).map_err(|_| REFUSED)?;
    if unsafe_metadata(&metadata) || !metadata.is_dir() {
        return Err(REFUSED);
    }
    for component in target.strip_prefix(base).map_err(|_| REFUSED)?.components() {
        let Component::Normal(segment) = component else {
            return Err(REFUSED);
        };
        current.push(segment);
        let metadata = fs::symlink_metadata(&current).map_err(|_| REFUSED)?;
        if unsafe_metadata(&metadata) || !metadata.is_dir() {
            return Err(REFUSED);
        }
    }
    Ok(())
}

fn bounded_file(path: &Path, maximum: usize) -> Result<Option<Vec<u8>>, &'static str> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(REFUSED),
    };
    if unsafe_metadata(&metadata) || !metadata.is_file() || metadata.len() > maximum as u64 {
        return Err(REFUSED);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|_| REFUSED)?
        .take(maximum as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| REFUSED)?;
    if bytes.len() > maximum || bytes.len() as u64 != metadata.len() {
        return Err(REFUSED);
    }
    Ok(Some(bytes))
}

fn refuse_pending(directory: &Path) -> Result<(), &'static str> {
    for (index, entry) in fs::read_dir(directory).map_err(|_| REFUSED)?.enumerate() {
        if index >= MAX_LIST_ENTRIES {
            return Err(REFUSED);
        }
        let entry = entry.map_err(|_| REFUSED)?;
        let name = entry.file_name();
        let name = name.to_str().ok_or(REFUSED)?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(|_| REFUSED)?;
        if unsafe_metadata(&metadata) || name.to_ascii_lowercase().starts_with("__yichen_") {
            return Err(REFUSED);
        }
    }
    Ok(())
}

pub(super) fn store_relative_path(path: &str) -> Result<String, &'static str> {
    let segments = relative_segments(path, false).map_err(|_| REFUSED)?;
    if segments.len() < 3 || segments[segments.len() - 2] != "chunks" {
        return Err(REFUSED);
    }
    let digest = segments
        .last()
        .unwrap()
        .strip_suffix(".bin")
        .ok_or(REFUSED)?;
    if !valid_sha(digest) {
        return Err(REFUSED);
    }
    Ok(segments[..segments.len() - 2].join("/"))
}

struct HeadSet {
    entries: Vec<(usize, Head)>,
    snapshots: Vec<(PathBuf, Option<Vec<u8>>)>,
}

fn read_head_set(store_root: &Path) -> Result<HeadSet, &'static str> {
    refuse_pending(store_root)?;
    refuse_pending(&store_root.join("chunks"))?;
    let mut entries = Vec::new();
    let mut snapshots = Vec::new();
    for slot in 0..2 {
        let path = store_root.join(format!("head-{slot}.json"));
        let bytes = bounded_file(&path, HEAD_BYTES)?;
        if let Some(bytes) = &bytes {
            entries.push((slot, decode_head(bytes)?));
        }
        snapshots.push((path, bytes));
    }
    if entries.is_empty()
        || entries.len() == 2
            && entries[0].1.revision == entries[1].1.revision
            && entries[0].1.checksum != entries[1].1.checksum
    {
        return Err(REFUSED);
    }
    Ok(HeadSet { entries, snapshots })
}

fn confirm_head_set(heads: &HeadSet) -> Result<(), &'static str> {
    for (path, expected) in &heads.snapshots {
        if bounded_file(path, HEAD_BYTES)?.as_deref() != expected.as_deref() {
            return Err(REFUSED);
        }
    }
    Ok(())
}

fn head_pair_sha256(heads: &HeadSet) -> [Option<String>; 2] {
    std::array::from_fn(|index| {
        heads.snapshots[index]
            .1
            .as_ref()
            .map(|bytes| format!("{:x}", Sha256::digest(bytes)))
    })
}

/// Native readback facts, not a caller assertion or an authorization DTO.
pub(crate) struct ComponentUserDataDocumentReadback {
    pub(crate) revision: u64,
    pub(crate) body_sha256: String,
    pub(crate) head_sha256: String,
    pub(crate) head_pair_sha256: [Option<String>; 2],
    pub(crate) head_slot: u8,
    pub(crate) size_bytes: u64,
    pub(crate) bytes: Vec<u8>,
    pub(crate) verified_chunk_sha256s: Vec<String>,
}

/// A fully reconstructed original head observed before its slot is replaced.
pub(crate) struct ComponentUserDataCommittedHead {
    pub(crate) revision: u64,
    pub(crate) body_sha256: String,
    pub(crate) head_sha256: String,
    pub(crate) head_slot: u8,
    pub(crate) size_bytes: u64,
    pub(crate) verified_chunk_sha256s: Vec<String>,
}

fn document_root(component_root: &Path, store_path: &str) -> Result<PathBuf, &'static str> {
    Ok(relative_segments(store_path, false)
        .map_err(|_| REFUSED)?
        .iter()
        .fold(component_root.to_path_buf(), |mut path, segment| {
            path.push(segment);
            path
        }))
}

fn verified_body(store_root: &Path, head: &Head) -> Result<Vec<u8>, &'static str> {
    let mut bytes = Vec::with_capacity(head.size_bytes as usize);
    for chunk in &head.chunks {
        let path = store_root
            .join("chunks")
            .join(format!("{}.bin", chunk.sha256));
        let data = bounded_file(&path, CHUNK_BYTES as usize)?.ok_or(REFUSED)?;
        if data.len() as u64 != chunk.size_bytes
            || format!("{:x}", Sha256::digest(&data)) != chunk.sha256
        {
            return Err(REFUSED);
        }
        bytes.extend(data);
    }
    if bytes.len() as u64 != head.size_bytes
        || format!("{:x}", Sha256::digest(&bytes)) != head.sha256
    {
        return Err(REFUSED);
    }
    Ok(bytes)
}

pub(super) fn read_verified_document_head(
    identities_root: &Path,
    component_root: &Path,
    store_path: &str,
    head_slot: u8,
) -> Result<Option<ComponentUserDataCommittedHead>, &'static str> {
    if head_slot > 1 {
        return Err(REFUSED);
    }
    let store_root = document_root(component_root, store_path)?;
    reject_existing_reparse_chain(identities_root, &store_root).map_err(|_| REFUSED)?;
    match fs::symlink_metadata(&store_root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(REFUSED),
        Ok(metadata) if unsafe_metadata(&metadata) || !metadata.is_dir() => return Err(REFUSED),
        Ok(_) => {}
    }
    directory_chain(identities_root, &store_root)?;
    refuse_pending(&store_root)?;
    let head_path = store_root.join(format!("head-{head_slot}.json"));
    let Some(raw) = bounded_file(&head_path, HEAD_BYTES)? else {
        return Ok(None);
    };
    directory_chain(identities_root, &store_root.join("chunks"))?;
    refuse_pending(&store_root.join("chunks"))?;
    let head = decode_head(&raw)?;
    verified_body(&store_root, &head)?;
    if bounded_file(&head_path, HEAD_BYTES)?.as_deref() != Some(raw.as_slice()) {
        return Err(REFUSED);
    }
    Ok(Some(ComponentUserDataCommittedHead {
        revision: head.revision,
        body_sha256: head.sha256,
        head_sha256: format!("{:x}", Sha256::digest(&raw)),
        head_slot,
        size_bytes: head.size_bytes,
        verified_chunk_sha256s: head.chunks.into_iter().map(|chunk| chunk.sha256).collect(),
    }))
}

pub(super) fn read_verified_document(
    identities_root: &Path,
    component_root: &Path,
    store_relative_path: &str,
    expected_revision: u64,
    expected_body_sha256: &str,
) -> Result<ComponentUserDataDocumentReadback, &'static str> {
    if expected_revision == 0
        || expected_revision > 9_007_199_254_740_991
        || !valid_sha(expected_body_sha256)
    {
        return Err(REFUSED);
    }
    let store_root = document_root(component_root, store_relative_path)?;
    directory_chain(identities_root, &store_root.join("chunks"))?;
    let heads = read_head_set(&store_root)?;
    let (slot, head) = heads
        .entries
        .iter()
        .max_by_key(|(slot, head)| (head.revision, std::cmp::Reverse(*slot)))
        .ok_or(REFUSED)?;
    if head.revision != expected_revision || head.sha256 != expected_body_sha256 {
        return Err("component.user_data_document_readback_mismatch");
    }
    let bytes = verified_body(&store_root, head)?;
    confirm_head_set(&heads)?;
    let head_pair_sha256 = head_pair_sha256(&heads);
    Ok(ComponentUserDataDocumentReadback {
        revision: head.revision,
        body_sha256: head.sha256.clone(),
        head_sha256: head_pair_sha256[*slot].clone().ok_or(REFUSED)?,
        head_pair_sha256,
        head_slot: *slot as u8,
        size_bytes: head.size_bytes,
        bytes,
        verified_chunk_sha256s: head
            .chunks
            .iter()
            .map(|chunk| chunk.sha256.clone())
            .collect(),
    })
}

pub(super) fn delete_confirmed_chunk<G>(
    identities_root: &Path,
    component_root: &Path,
    relative_path: &str,
    before_effect: impl FnOnce(&[Option<String>; 2]) -> Result<G, &'static str>,
) -> Result<ComponentUserDataMutationResult, &'static str> {
    let store_path = store_relative_path(relative_path)?;
    let target = relative_segments(relative_path, false)
        .map_err(|_| REFUSED)?
        .iter()
        .fold(component_root.to_path_buf(), |mut path, segment| {
            path.push(segment);
            path
        });
    let store_root = relative_segments(&store_path, false)
        .map_err(|_| REFUSED)?
        .iter()
        .fold(component_root.to_path_buf(), |mut path, segment| {
            path.push(segment);
            path
        });
    directory_chain(identities_root, target.parent().ok_or(REFUSED)?)?;
    let Some(bytes) = bounded_file(&target, MAX_FILE_BYTES)? else {
        return Ok(ComponentUserDataMutationResult { applied: false });
    };
    let digest = target
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".bin"))
        .ok_or(REFUSED)?;
    if format!("{:x}", Sha256::digest(&bytes)) != digest {
        return Err(REFUSED);
    }
    let heads = read_head_set(&store_root)?;
    let mut references = BTreeSet::new();
    for (_, head) in &heads.entries {
        references.extend(head.chunks.iter().map(|chunk| chunk.sha256.clone()));
    }
    if references.contains(digest) {
        return Err(REFUSED);
    }
    let _effect = before_effect(&head_pair_sha256(&heads))?;
    directory_chain(identities_root, target.parent().ok_or(REFUSED)?)?;
    confirm_head_set(&heads)?;
    if bounded_file(&target, MAX_FILE_BYTES)?.as_deref() != Some(bytes.as_slice()) {
        return Err(REFUSED);
    }
    fs::remove_file(&target).map_err(|_| UNKNOWN)?;
    Ok(ComponentUserDataMutationResult { applied: true })
}

#[cfg(test)]
#[path = "component_user_data_gc_tests.rs"]
mod tests;
