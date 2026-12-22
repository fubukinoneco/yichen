//! Exact operation results. Large document receipts share content-defined chunks.

use std::borrow::Cow;
use std::collections::{HashMap, hash_map::Entry};

use rusqlite::types::{ToSqlOutput, ValueRef};

use super::*;

const MIN_CHUNK: usize = 4 * 1024;
const MAX_CHUNK: usize = 32 * 1024;
const CUT_MASK: u64 = (1 << 13) - 1;
pub(super) const PACK_THRESHOLD: usize = 2 * MAX_CHUNK;
const MAX_RESULT: usize = NOTEBOOK_MAX_DOCUMENT_BYTES + 1024;
const DIGEST_LEN: usize = 32;
const MANIFEST_TAG: &[u8; 5] = b"YNBR\x01";
const HEADER_LEN: usize = MANIFEST_TAG.len() + 4 + DIGEST_LEN;
const MAX_MANIFEST: usize = HEADER_LEN + MAX_RESULT.div_ceil(MIN_CHUNK) * DIGEST_LEN;

pub(super) const CREATE_CHUNKS: &str = "CREATE TABLE receipt_chunks (
    digest BLOB PRIMARY KEY CHECK(typeof(digest)='blob' AND length(digest)=32),
    bytes BLOB NOT NULL CHECK(typeof(bytes)='blob' AND length(bytes) BETWEEN 1 AND 32768)
) WITHOUT ROWID";

// The gear hash only selects boundaries. An insertion stops affecting examined
// boundaries once its bytes shift out of the 64-bit accumulator.
const fn gear_table() -> [u64; 256] {
    let mut values = [0; 256];
    let mut state = 0x6a09e667f3bcc909_u64;
    let mut index = 0;
    while index < values.len() {
        state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut value = state;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
        values[index] = value ^ (value >> 31);
        index += 1;
    }
    values
}

fn chunks(mut remaining: &[u8]) -> impl Iterator<Item = &[u8]> {
    const GEAR: [u64; 256] = gear_table();
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        let end = remaining.len().min(MAX_CHUNK);
        let start = end.min(MIN_CHUNK - u64::BITS as usize);
        let mut gear = 0_u64;
        let length = remaining[start..end]
            .iter()
            .enumerate()
            .find_map(|(offset, &byte)| {
                gear = (gear << 1).wrapping_add(GEAR[usize::from(byte)]);
                let length = start + offset + 1;
                (length >= MIN_CHUNK && gear & CUT_MASK == 0).then_some(length)
            })
            .unwrap_or(end);
        let (chunk, rest) = remaining.split_at(length);
        remaining = rest;
        Some(chunk)
    })
}

fn pack(db: &Connection, bytes: &[u8]) -> Result<Vec<u8>> {
    let length = u32::try_from(bytes.len()).map_err(|_| invalid())?;
    if bytes.is_empty() || bytes.len() > MAX_RESULT {
        return Err(invalid());
    }
    let mut manifest =
        Vec::with_capacity(HEADER_LEN + bytes.len().div_ceil(MAX_CHUNK) * DIGEST_LEN);
    manifest.extend_from_slice(MANIFEST_TAG);
    manifest.extend_from_slice(&length.to_le_bytes());
    manifest.extend_from_slice(&Sha256::digest(bytes));

    let mut insert = db
        .prepare(
            "INSERT INTO receipt_chunks(digest,bytes) VALUES(?1,?2) ON CONFLICT(digest) DO NOTHING",
        )
        .map_err(storage)?;
    let mut lookup = db
        .prepare("SELECT bytes FROM receipt_chunks WHERE digest=?1")
        .map_err(storage)?;
    let mut seen = HashMap::new();
    for chunk in chunks(bytes) {
        let key: [u8; DIGEST_LEN] = Sha256::digest(chunk).into();
        match seen.entry(key) {
            Entry::Occupied(previous) if *previous.get() != chunk => return Err(corrupt()),
            Entry::Occupied(_) => {}
            Entry::Vacant(slot) => {
                if insert.execute(params![&key[..], chunk]).map_err(storage)? == 0 {
                    let matches = lookup
                        .query_row([&key[..]], |row| {
                            Ok(row.get_ref(0)? == ValueRef::Blob(chunk))
                        })
                        .optional()
                        .map_err(storage)?;
                    if matches != Some(true) {
                        return Err(corrupt());
                    }
                }
                slot.insert(chunk);
            }
        }
        manifest.extend_from_slice(&key);
    }
    Ok(manifest)
}

fn unpack(db: &Connection, manifest: &[u8]) -> Result<String> {
    let tag_length = MANIFEST_TAG.len();
    if !(HEADER_LEN + DIGEST_LEN..=MAX_MANIFEST).contains(&manifest.len())
        || &manifest[..tag_length] != MANIFEST_TAG
    {
        return Err(corrupt());
    }
    let length = u32::from_le_bytes(
        manifest[tag_length..tag_length + 4]
            .try_into()
            .map_err(|_| corrupt())?,
    ) as usize;
    let keys = &manifest[HEADER_LEN..];
    let count = keys.len() / DIGEST_LEN;
    if !(1..=MAX_RESULT).contains(&length)
        || keys.len() % DIGEST_LEN != 0
        || !(length.div_ceil(MAX_CHUNK)..=length.div_ceil(MIN_CHUNK)).contains(&count)
    {
        return Err(corrupt());
    }

    let mut lookup = db
        .prepare("SELECT bytes FROM receipt_chunks WHERE digest=?1")
        .map_err(storage)?;
    let mut bytes = Vec::with_capacity(length);
    for (index, key) in keys.chunks_exact(DIGEST_LEN).enumerate() {
        let found = lookup
            .query_row([key], |row| {
                let ValueRef::Blob(chunk) = row.get_ref(0)? else {
                    return Ok(false);
                };
                let minimum = if index + 1 == count { 1 } else { MIN_CHUNK };
                if !(minimum..=MAX_CHUNK).contains(&chunk.len())
                    || chunk.len() > length - bytes.len()
                    || &Sha256::digest(chunk)[..] != key
                {
                    return Ok(false);
                }
                bytes.extend_from_slice(chunk);
                Ok(true)
            })
            .optional()
            .map_err(storage)?;
        if found != Some(true) {
            return Err(corrupt());
        }
    }
    if bytes.len() != length || Sha256::digest(&bytes)[..] != manifest[tag_length + 4..HEADER_LEN] {
        return Err(corrupt());
    }
    String::from_utf8(bytes).map_err(|_| corrupt())
}

pub(super) fn pack_legacy(db: &Connection, id: &str, raw: &str) -> Result<Option<Vec<u8>>> {
    let document = {
        let result = parse(raw)?;
        validate_operation_result(id, &result)?;
        result.get("document").is_some()
    };
    (document && (PACK_THRESHOLD..=MAX_RESULT).contains(&raw.len()))
        .then(|| pack(db, raw.as_bytes()))
        .transpose()
}

pub(super) fn decode_raw<'r>(db: &Connection, stored: ValueRef<'r>) -> Result<Cow<'r, str>> {
    match stored {
        ValueRef::Text(raw) => std::str::from_utf8(raw)
            .map(Cow::Borrowed)
            .map_err(|_| corrupt()),
        ValueRef::Blob(raw) => unpack(db, raw).map(Cow::Owned),
        _ => Err(corrupt()),
    }
}

pub(super) struct StoredReceipt {
    pub fingerprint: String,
    pub result: Value,
}

pub(super) fn lookup(
    db: &Connection,
    id: &str,
    expected: Option<&str>,
) -> Result<Option<StoredReceipt>> {
    validate_key(id)?;
    let row: Option<Result<StoredReceipt>> = db
        .query_row(
            "SELECT fingerprint,result FROM operations_v3 WHERE id=?1",
            [id],
            |row| {
                let fingerprint: String = row.get(0)?;
                if expected.is_some_and(|expected| expected != fingerprint) {
                    return Ok(Err(NotebookError::new("notebook.operation_mismatch")));
                }
                let encoded = row.get_ref(1)?;
                Ok((|| {
                    let result = parse(&decode_raw(db, encoded)?)?;
                    validate_operation_result(id, &result)?;
                    Ok(StoredReceipt {
                        fingerprint,
                        result,
                    })
                })())
            },
        )
        .optional()
        .map_err(storage)?;
    row.transpose()
}

// The caller still admits and commits the document, draft and operation together.
// A local savepoint also protects callers from leaving chunks on a failed insert.
pub(super) fn record(
    tx: &mut Transaction<'_>,
    id: &str,
    fingerprint: &str,
    result: &NotebookCommitResult,
) -> Result<()> {
    let raw = serde_json::to_string(result).map_err(|_| invalid())?;
    if raw.len() > MAX_RESULT {
        return Err(invalid());
    }
    let save = tx.savepoint().map_err(storage)?;
    let manifest = (raw.len() >= PACK_THRESHOLD)
        .then(|| pack(&save, raw.as_bytes()))
        .transpose()?;
    let encoded = manifest
        .as_deref()
        .map_or(ValueRef::Text(raw.as_bytes()), ValueRef::Blob);
    save.execute(
        "INSERT INTO operations_v3(id,fingerprint,result) VALUES(?1,?2,?3)",
        params![id, fingerprint, ToSqlOutput::Borrowed(encoded)],
    )
    .map_err(storage)?;
    save.commit().map_err(storage)
}

#[cfg(test)]
mod tests;
