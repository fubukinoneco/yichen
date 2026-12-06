use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_contracts::{
    ServerPixelRoomAssetKind, ServerPixelRoomAssetMetadata, ServerPixelRoomAssetState,
};

use super::{APPEARANCE_ASSET_MAX_BYTES, CacheError, CacheSourceIdentity, is_lower_hex};

// These are the original Host appearance contract limits.
pub(super) const PART_BYTES: usize = 16 * 1024;
pub(super) const MANIFEST_MAX_BYTES: usize = 512 * 1024;
const ASSET_MAX_COUNT: usize = 512;
const APPEARANCE_MAX_BYTES: u64 = 12 * 1024 * 1024;
const CATALOGUE_MAX_ENTRIES: usize = 8;
const CATALOGUE_MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AppearanceDescribe {
    pub member_id: String,
    pub person_id: String,
    pub content_version: Option<String>,
    pub total_byte_length: usize,
    #[serde(default)]
    unique_uploaded_asset_bytes: Option<u64>,
}

impl AppearanceDescribe {
    pub(super) fn validate(&self, target_member: &str) -> Result<(), CacheError> {
        if self.member_id != target_member
            || !is_lower_hex(&self.member_id, 32)
            || !is_lower_hex(&self.person_id, 64)
            || self.total_byte_length > MANIFEST_MAX_BYTES
            || self
                .content_version
                .as_ref()
                .is_some_and(|version| !is_lower_hex(version, 64))
            || self.content_version.is_some() != (self.total_byte_length != 0)
        {
            return Err(CacheError::Integrity);
        }
        // This accounting field is not object authority or a cache budget.
        let _ = self.unique_uploaded_asset_bytes;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManifestFragment {
    member_id: String,
    person_id: String,
    content_version: String,
    total_byte_length: usize,
    byte_offset: usize,
    next_byte_offset: usize,
    eof: bool,
    cached: bool,
    fragment: String,
}

pub(super) struct ManifestAssembler<'a> {
    describe: &'a AppearanceDescribe,
    bytes: Vec<u8>,
}

impl<'a> ManifestAssembler<'a> {
    pub(super) fn new(describe: &'a AppearanceDescribe) -> Result<Self, CacheError> {
        describe.validate(&describe.member_id)?;
        if describe.content_version.is_none() {
            return Err(CacheError::Denied);
        }
        Ok(Self {
            describe,
            bytes: Vec::with_capacity(describe.total_byte_length),
        })
    }

    pub(super) fn offset(&self) -> usize {
        self.bytes.len()
    }

    pub(super) fn push(&mut self, fragment: ManifestFragment) -> Result<usize, CacheError> {
        let length = fragment.fragment.len();
        let end = self
            .bytes
            .len()
            .checked_add(length)
            .ok_or(CacheError::Integrity)?;
        if fragment.member_id != self.describe.member_id
            || fragment.person_id != self.describe.person_id
            || Some(fragment.content_version.as_str()) != self.describe.content_version.as_deref()
            || fragment.total_byte_length != self.describe.total_byte_length
            || fragment.byte_offset != self.bytes.len()
            || fragment.next_byte_offset != end
            || end > self.describe.total_byte_length
            || length == 0
            || length > PART_BYTES
            || fragment.cached
            || fragment.eof != (end == self.describe.total_byte_length)
            // The original text_range only backs up at most three UTF-8 bytes.
            || end < self.describe.total_byte_length && length < PART_BYTES - 3
        {
            return Err(CacheError::Integrity);
        }
        self.bytes.extend_from_slice(fragment.fragment.as_bytes());
        Ok(length)
    }

    pub(super) fn complete(&self) -> bool {
        self.bytes.len() == self.describe.total_byte_length
    }

    pub(super) fn finish(self) -> Result<VerifiedAssets, CacheError> {
        if !self.complete() {
            return Err(CacheError::Integrity);
        }
        let manifest: AppearanceManifest =
            serde_json::from_slice(&self.bytes).map_err(|_| CacheError::Integrity)?;
        VerifiedAssets::from_manifest(manifest, self.describe)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppearanceManifest {
    character: Value,
    assets: Vec<ServerPixelRoomAssetMetadata>,
}

/// Only rendering-version-covered fields survive in this catalogue. Channel
/// owner/person and current readability must come from each actual describe.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub(super) struct VerifiedAsset {
    pub asset_id: String,
    pub byte_length: u64,
    pub sha256: String,
    pub mime_type: String,
}

pub(super) struct VerifiedAssets {
    assets: BTreeMap<String, VerifiedAsset>,
    encoded_bytes: usize,
}

impl VerifiedAssets {
    fn from_manifest(
        manifest: AppearanceManifest,
        describe: &AppearanceDescribe,
    ) -> Result<Self, CacheError> {
        if manifest.character["ownerId"] != describe.person_id
            || manifest.assets.len() > ASSET_MAX_COUNT
        {
            return Err(CacheError::Integrity);
        }
        let mut declared = BTreeSet::new();
        let mut assets = BTreeMap::new();
        let mut total_bytes = 0u64;
        for asset in manifest.assets {
            asset.validate().map_err(|_| CacheError::Integrity)?;
            if asset.owner_member_id != describe.member_id
                || asset.asset_kind != ServerPixelRoomAssetKind::Image
                || asset.state != ServerPixelRoomAssetState::Ready
                || asset.mime_type != "image/png"
                || asset.byte_length == 0
                || asset.byte_length > APPEARANCE_ASSET_MAX_BYTES
                || !declared.insert(asset.asset_id.clone())
            {
                return Err(CacheError::Integrity);
            }
            total_bytes = total_bytes
                .checked_add(asset.byte_length)
                .ok_or(CacheError::Integrity)?;
            if total_bytes > APPEARANCE_MAX_BYTES {
                return Err(CacheError::Integrity);
            }
            assets.insert(
                asset.asset_id.clone(),
                VerifiedAsset {
                    asset_id: asset.asset_id,
                    byte_length: asset.byte_length,
                    sha256: asset.sha256,
                    mime_type: asset.mime_type,
                },
            );
        }
        let encoded_bytes = serde_json::to_vec(&assets)
            .map_err(|_| CacheError::Integrity)?
            .len();
        if encoded_bytes > MANIFEST_MAX_BYTES {
            return Err(CacheError::Limited);
        }
        Ok(Self {
            assets,
            encoded_bytes,
        })
    }

    pub(super) fn asset(&self, asset_id: &str) -> Result<&VerifiedAsset, CacheError> {
        self.assets.get(asset_id).ok_or(CacheError::Denied)
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct CatalogueKey {
    pub source: CacheSourceIdentity,
    pub requesting_member: String,
    pub target_member: String,
    pub current_person: String,
    pub publication_version: String,
}

struct CatalogueEntry {
    assets: Arc<VerifiedAssets>,
    last_used: u64,
}

#[derive(Default)]
struct CatalogueState {
    entries: BTreeMap<CatalogueKey, CatalogueEntry>,
    encoded_bytes: usize,
    clock: u64,
}

/// Bounded metadata only, never a positive authorization cache. Callers may
/// query this only after a new bound native describe for the exact key.
pub(crate) struct AppearanceCatalogue {
    owner_id: String,
    state: Mutex<CatalogueState>,
}

impl AppearanceCatalogue {
    pub(crate) fn new(storage_owner: &str) -> Result<Arc<Self>, CacheError> {
        if !is_lower_hex(storage_owner, 64) {
            return Err(CacheError::InvalidRead);
        }
        Ok(Arc::new(Self {
            owner_id: storage_owner.into(),
            state: Mutex::new(CatalogueState::default()),
        }))
    }

    pub(super) fn owner_id(&self) -> &str {
        &self.owner_id
    }

    pub(super) fn get(
        &self,
        key: &CatalogueKey,
    ) -> Result<Option<Arc<VerifiedAssets>>, CacheError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        state.clock = state.clock.checked_add(1).ok_or(CacheError::Limited)?;
        let clock = state.clock;
        Ok(state.entries.get_mut(key).map(|entry| {
            entry.last_used = clock;
            entry.assets.clone()
        }))
    }

    pub(super) fn insert(
        &self,
        key: CatalogueKey,
        assets: VerifiedAssets,
    ) -> Result<Arc<VerifiedAssets>, CacheError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        if let Some(existing) = state.entries.get(&key) {
            // Two concurrent pinned readers must not publish conflicting fields
            // under one authoritative rendering version.
            if existing.assets.assets != assets.assets {
                return Err(CacheError::Integrity);
            }
            return Ok(existing.assets.clone());
        }
        while state.entries.len() >= CATALOGUE_MAX_ENTRIES
            || state
                .encoded_bytes
                .checked_add(assets.encoded_bytes)
                .is_none_or(|bytes| bytes > CATALOGUE_MAX_BYTES)
        {
            let victim = state
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
                .ok_or(CacheError::Limited)?;
            let removed = state.entries.remove(&victim).ok_or(CacheError::Integrity)?;
            state.encoded_bytes = state
                .encoded_bytes
                .saturating_sub(removed.assets.encoded_bytes);
        }
        state.clock = state.clock.checked_add(1).ok_or(CacheError::Limited)?;
        let last_used = state.clock;
        let assets = Arc::new(assets);
        state.encoded_bytes += assets.encoded_bytes;
        state.entries.insert(
            key,
            CatalogueEntry {
                assets: assets.clone(),
                last_used,
            },
        );
        Ok(assets)
    }
}

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;
