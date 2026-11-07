use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::canonical::{canonical_sha256, sha256_bytes, sha256_parts};
use crate::model::{MAX_TEXT_BYTES, validate_identifier, validate_text};
use crate::{XingshiFormalError, XingshiFormalErrorKind};

pub const MAX_SOURCE_FRAGMENT_BYTES: usize = 24 * 1024;
pub const DEFAULT_BATCH_MAX_BYTES: usize = MAX_SOURCE_FRAGMENT_BYTES;
const MAX_SOURCE_RECORDS: usize = 100_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRecord {
    pub record_id: String,
    pub source_adapter: String,
    pub session_id: String,
    pub occurred_at_unix_ms: u64,
    pub content: String,
    pub content_sha256: String,
}

impl SourceRecord {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.record_id)?;
        validate_identifier(&self.source_adapter)?;
        validate_identifier(&self.session_id)?;
        crate::model::validate_hash(&self.content_sha256)?;
        validate_text(&self.content, false, MAX_TEXT_BYTES)?;
        if self.occurred_at_unix_ms == 0
            || sha256_bytes(self.content.as_bytes()) != self.content_sha256
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceManifestEntry {
    pub record_id: String,
    pub source_adapter: String,
    pub session_id: String,
    pub occurred_at_unix_ms: u64,
    pub content_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceManifest {
    pub schema_version: u32,
    pub entries: Vec<SourceManifestEntry>,
    pub manifest_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFragment {
    pub record_id: String,
    pub fragment_index: u32,
    pub fragment_count: u32,
    pub char_start: usize,
    pub char_end_exclusive: usize,
    pub utf8_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceBatch {
    pub schema_version: u32,
    pub batch_id: String,
    pub ordinal: u32,
    pub source_adapter: String,
    pub session_id: String,
    pub record_ids: Vec<String>,
    pub first_record_id: String,
    pub last_record_id: String,
    pub fragments: Vec<SourceFragment>,
    pub char_count: usize,
    pub content_sha256: String,
}

pub fn build_source_manifest(
    records: &[SourceRecord],
) -> Result<SourceManifest, XingshiFormalError> {
    if records.len() > MAX_SOURCE_RECORDS {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    let sorted = sorted_records(records)?;
    let entries = sorted
        .into_iter()
        .map(|record| SourceManifestEntry {
            record_id: record.record_id.clone(),
            source_adapter: record.source_adapter.clone(),
            session_id: record.session_id.clone(),
            occurred_at_unix_ms: record.occurred_at_unix_ms,
            content_sha256: record.content_sha256.clone(),
        })
        .collect::<Vec<_>>();
    let manifest_sha256 = canonical_sha256(&(1_u32, &entries))?;
    Ok(SourceManifest {
        schema_version: 1,
        entries,
        manifest_sha256,
    })
}

pub fn build_source_batches(
    records: &[SourceRecord],
    max_bytes: usize,
) -> Result<Vec<SourceBatch>, XingshiFormalError> {
    if max_bytes == 0 || max_bytes > DEFAULT_BATCH_MAX_BYTES || records.len() > MAX_SOURCE_RECORDS {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    let sorted = sorted_records(records)?;
    let mut groups: BTreeMap<(&str, &str), Vec<&SourceRecord>> = BTreeMap::new();
    for record in sorted {
        groups
            .entry((&record.source_adapter, &record.session_id))
            .or_default()
            .push(record);
    }

    let mut batches = Vec::new();
    for ((source_adapter, session_id), records) in groups {
        let mut current = Vec::<SourceFragment>::new();
        let mut current_chars = 0_usize;
        let mut current_bytes = 0_usize;
        for record in records {
            for fragment in split_record(record, max_bytes)? {
                let fragment_chars = fragment
                    .char_end_exclusive
                    .checked_sub(fragment.char_start)
                    .ok_or_else(|| {
                        XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
                    })?;
                let fragment_bytes = fragment.utf8_bytes as usize;
                let separator_bytes = usize::from(!current.is_empty());
                if !current.is_empty()
                    && current_bytes
                        .saturating_add(separator_bytes)
                        .saturating_add(fragment_bytes)
                        > max_bytes
                {
                    batches.push(make_batch(
                        batches.len(),
                        source_adapter,
                        session_id,
                        &current,
                        current_chars,
                    )?);
                    current.clear();
                    current_chars = 0;
                    current_bytes = 0;
                }
                if !current.is_empty() {
                    current_chars = current_chars.saturating_add(1);
                    current_bytes = current_bytes.saturating_add(1);
                }
                current.push(fragment);
                current_chars = current_chars.saturating_add(fragment_chars);
                current_bytes = current_bytes.saturating_add(fragment_bytes);
            }
        }
        if !current.is_empty() {
            batches.push(make_batch(
                batches.len(),
                source_adapter,
                session_id,
                &current,
                current_chars,
            )?);
        }
    }
    Ok(batches)
}

fn sorted_records(records: &[SourceRecord]) -> Result<Vec<&SourceRecord>, XingshiFormalError> {
    let mut identifiers = BTreeSet::new();
    for record in records {
        record.validate()?;
        if !identifiers.insert(record.record_id.as_str()) {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
    }
    let mut sorted = records.iter().collect::<Vec<_>>();
    sorted.sort_by(|left, right| {
        (
            left.source_adapter.as_str(),
            left.session_id.as_str(),
            left.occurred_at_unix_ms,
            left.record_id.as_str(),
        )
            .cmp(&(
                right.source_adapter.as_str(),
                right.session_id.as_str(),
                right.occurred_at_unix_ms,
                right.record_id.as_str(),
            ))
    });
    Ok(sorted)
}

fn make_batch(
    ordinal: usize,
    source_adapter: &str,
    session_id: &str,
    fragments: &[SourceFragment],
    char_count: usize,
) -> Result<SourceBatch, XingshiFormalError> {
    let first = fragments
        .first()
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    let last = fragments
        .last()
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    let record_ids = fragments
        .iter()
        .map(|fragment| fragment.record_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let content_sha256 = canonical_sha256(&fragments.to_vec())?;
    let ordinal = u32::try_from(ordinal + 1)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
    let batch_hash = sha256_parts(&[
        source_adapter,
        session_id,
        &ordinal.to_string(),
        &content_sha256,
    ]);
    Ok(SourceBatch {
        schema_version: 1,
        batch_id: format!("xbatch_{batch_hash}"),
        ordinal,
        source_adapter: source_adapter.to_owned(),
        session_id: session_id.to_owned(),
        record_ids,
        first_record_id: first.record_id.clone(),
        last_record_id: last.record_id.clone(),
        fragments: fragments.to_vec(),
        char_count,
        content_sha256,
    })
}

fn split_record(
    record: &SourceRecord,
    max_bytes: usize,
) -> Result<Vec<SourceFragment>, XingshiFormalError> {
    let mut chunks = Vec::<(usize, usize, String)>::new();
    let mut current = String::new();
    let mut char_start = 0_usize;
    let mut char_end_exclusive = 0_usize;
    for character in record.content.chars() {
        let character_bytes = character.len_utf8();
        if character_bytes > max_bytes {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        if !current.is_empty() && current.len().saturating_add(character_bytes) > max_bytes {
            chunks.push((char_start, char_end_exclusive, current));
            current = String::new();
            char_start = char_end_exclusive;
        }
        current.push(character);
        char_end_exclusive = char_end_exclusive
            .checked_add(1)
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
    }
    if !current.is_empty() {
        chunks.push((char_start, char_end_exclusive, current));
    }

    let fragment_count = chunks.len();
    let fragment_count = u32::try_from(fragment_count)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
    let mut fragments = Vec::with_capacity(fragment_count as usize);
    for (index, (char_start, char_end_exclusive, content)) in chunks.into_iter().enumerate() {
        let utf8_bytes = u32::try_from(content.len())
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
        fragments.push(SourceFragment {
            record_id: record.record_id.clone(),
            fragment_index: u32::try_from(index + 1)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?,
            fragment_count,
            char_start,
            char_end_exclusive,
            utf8_bytes,
        });
    }
    Ok(fragments)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(
        id: &str,
        adapter: &str,
        session: &str,
        occurred_at_unix_ms: u64,
        content: &str,
    ) -> SourceRecord {
        SourceRecord {
            record_id: id.to_owned(),
            source_adapter: adapter.to_owned(),
            session_id: session.to_owned(),
            occurred_at_unix_ms,
            content: content.to_owned(),
            content_sha256: sha256_bytes(content.as_bytes()),
        }
    }

    #[test]
    fn manifest_and_batches_do_not_depend_on_input_order() {
        let a = record("record-a", "qq", "session-a", 2, "alpha");
        let b = record("record-b", "qq", "session-a", 1, "beta");
        let c = record("record-c", "mail", "session-b", 3, "gamma");
        let left = vec![a.clone(), b.clone(), c.clone()];
        let right = vec![c, b, a];

        assert_eq!(
            build_source_manifest(&left).expect("left manifest"),
            build_source_manifest(&right).expect("right manifest")
        );
        assert_eq!(
            build_source_batches(&left, 9).expect("left batches"),
            build_source_batches(&right, 9).expect("right batches")
        );
    }

    #[test]
    fn oversized_records_are_split_losslessly_under_the_hard_limit() {
        let records = vec![
            record("record-a", "qq", "session-a", 1, "12345"),
            record("record-b", "qq", "session-a", 2, "12345678901"),
        ];
        let batches = build_source_batches(&records, 10).expect("batches");
        assert_eq!(batches.len(), 3);
        assert!(batches.iter().all(|batch| batch.char_count <= 10));
        let fragments = batches
            .iter()
            .flat_map(|batch| batch.fragments.iter())
            .filter(|fragment| fragment.record_id == "record-b")
            .collect::<Vec<_>>();
        assert_eq!(fragments.len(), 2);
        assert_eq!(fragments[0].fragment_index, 1);
        assert_eq!(fragments[0].char_start, 0);
        assert_eq!(fragments[0].char_end_exclusive, 10);
        assert_eq!(fragments[0].utf8_bytes, 10);
        assert_eq!(fragments[1].fragment_index, 2);
        assert_eq!(fragments[1].char_start, 10);
        assert_eq!(fragments[1].char_end_exclusive, 11);
        assert_eq!(fragments[1].utf8_bytes, 1);
        let original = "12345678901".chars().collect::<Vec<_>>();
        let rebuilt = fragments
            .iter()
            .flat_map(|fragment| {
                original[fragment.char_start..fragment.char_end_exclusive]
                    .iter()
                    .copied()
            })
            .collect::<String>();
        assert_eq!(rebuilt, "12345678901");
    }

    #[test]
    fn source_fragments_ignore_legacy_process_hashes_without_emitting_them() {
        let fragment: SourceFragment = serde_json::from_value(serde_json::json!({
            "record_id": "record-a",
            "fragment_index": 1,
            "fragment_count": 1,
            "char_start": 0,
            "char_end_exclusive": 5,
            "utf8_bytes": 5,
            "fragment_sha256": "a".repeat(64),
            "record_content_sha256": "b".repeat(64)
        }))
        .expect("legacy process hashes are ignored");
        let serialized = serde_json::to_value(fragment).expect("serialize current fragment");
        assert!(serialized.get("fragment_sha256").is_none());
        assert!(serialized.get("record_content_sha256").is_none());
    }

    #[test]
    fn cjk_fragments_use_exact_utf8_byte_boundaries() {
        let content = "中文日本語한국어".repeat(2_000);
        let records = vec![record("record-a", "qq", "session-a", 1, &content)];

        let batches = build_source_batches(&records, MAX_SOURCE_FRAGMENT_BYTES)
            .expect("UTF-8 byte bounded batches");
        let characters = content.chars().collect::<Vec<_>>();
        let fragments = batches
            .iter()
            .flat_map(|batch| batch.fragments.iter())
            .collect::<Vec<_>>();

        assert!(fragments.len() > 1);
        assert_eq!(
            fragments.first().expect("first fragment").utf8_bytes as usize,
            MAX_SOURCE_FRAGMENT_BYTES
        );
        assert!(
            fragments
                .iter()
                .all(|fragment| fragment.utf8_bytes as usize <= MAX_SOURCE_FRAGMENT_BYTES)
        );
        let rebuilt = fragments
            .iter()
            .flat_map(|fragment| {
                characters[fragment.char_start..fragment.char_end_exclusive]
                    .iter()
                    .copied()
            })
            .collect::<String>();
        assert_eq!(rebuilt, content);
    }

    #[test]
    fn duplicate_source_ids_are_rejected() {
        let records = vec![
            record("record-a", "qq", "session-a", 1, "first"),
            record("record-a", "qq", "session-a", 2, "second"),
        ];
        assert_eq!(
            build_source_manifest(&records)
                .expect_err("duplicate")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
    }
}
