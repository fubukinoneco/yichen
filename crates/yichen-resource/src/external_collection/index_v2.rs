//! External index v2 core model.
//!
//! This additive module implements the user-confirmed v2 semantics without
//! disturbing the v1 skeleton:
//!
//! - module-internal positive ids with freed-hole reuse;
//! - composite identity `module_id:module_resource_id`;
//! - roles `package` (default) and `item` (created by merge);
//! - merge keeps member ids (they never return to the reusable pool);
//! - split restores the old ids as independent packages;
//! - delete cascades package members but only the package id re-enters the pool;
//! - explicit import creates by exact source URL or replaces that URL's
//!   provider payload without changing the local resource identity/tree.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MODULE_BILIBILI: &str = "bilibili";
pub const MODULE_NETMUSIC_MUSIC: &str = "netmusic_music";
pub const MODULE_WEB_PAGE: &str = "web_page";

pub const PROVIDER_NETEASE: &str = "netease";
pub const PROVIDER_QQ: &str = "qq";

/// Deterministic aggregation order for the total external index table.
/// Every sub-module table is synced into the aggregate in this order, so a
/// broken sub-table only hides itself and never blocks the remaining modules.
pub const EXTERNAL_INDEX_V2_MODULE_ORDER: &[&str] =
    &[MODULE_NETMUSIC_MUSIC, MODULE_BILIBILI, MODULE_WEB_PAGE];

pub const PIPELINE_AUDIO: &str = "external.audio";
pub const PIPELINE_VIDEO: &str = "external.video";
pub const PIPELINE_WEB: &str = "external.web";

pub const EXTERNAL_INDEX_V2_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalIndexRoleV2 {
    Package,
    Item,
}

impl ExternalIndexRoleV2 {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Package => "package",
            Self::Item => "item",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "package" => Some(Self::Package),
            "item" => Some(Self::Item),
            _ => None,
        }
    }
}

/// Stable composite identity used by the aggregated external index table.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExternalIndexCompositeId {
    pub owner_id: String,
    pub module_id: String,
    pub module_resource_id: u64,
}

impl ExternalIndexCompositeId {
    #[must_use]
    pub fn new(
        owner_id: impl Into<String>,
        module_id: impl Into<String>,
        module_resource_id: u64,
    ) -> Self {
        Self {
            owner_id: owner_id.into(),
            module_id: module_id.into(),
            module_resource_id,
        }
    }

    /// Renders the public identity without the owner, e.g. `bilibili:7`.
    #[must_use]
    pub fn public_key(&self) -> String {
        format!("{}:{}", self.module_id, self.module_resource_id)
    }
}

impl fmt::Display for ExternalIndexCompositeId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.public_key())
    }
}

/// Parses a public key like `bilibili:7` into a composite identity.
pub fn parse_external_index_public_key(
    owner_id: &str,
    public_key: &str,
) -> Result<ExternalIndexCompositeId, ExternalIndexV2Error> {
    let (module_id, resource_id) = public_key
        .split_once(':')
        .ok_or(ExternalIndexV2Error::InvalidPublicKey)?;
    let module_resource_id = resource_id
        .parse::<u64>()
        .map_err(|_| ExternalIndexV2Error::InvalidPublicKey)?;
    if module_resource_id == 0 {
        return Err(ExternalIndexV2Error::InvalidPublicKey);
    }
    validate_module_id(module_id)?;
    Ok(ExternalIndexCompositeId::new(
        owner_id,
        module_id,
        module_resource_id,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalIndexEntryV2 {
    pub id: ExternalIndexCompositeId,
    pub role: ExternalIndexRoleV2,
    pub module_resource_kind: String,
    pub remote_provider: Option<String>,
    pub remote_id: String,
    pub canonical_url: Option<String>,
    pub user_display_name: Option<String>,
    pub mechanical_name: String,
    pub source_fields: Value,
    pub usage_pipeline: Option<String>,
    /// Present only when `role == Item`; points at the containing package.
    pub parent_id: Option<ExternalIndexCompositeId>,
    pub remote_status: String,
    pub row_revision: u64,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

impl ExternalIndexEntryV2 {
    /// Legacy remote identity retained for diagnostics. Explicit re-import
    /// identity is the exact, non-empty canonical URL within an owner/module.
    #[must_use]
    pub fn remote_identity_key(&self) -> (String, Option<String>, String, String) {
        (
            self.id.module_id.clone(),
            self.remote_provider.clone(),
            self.module_resource_kind.clone(),
            self.remote_id.clone(),
        )
    }

    #[must_use]
    pub fn is_package(&self) -> bool {
        self.role == ExternalIndexRoleV2::Package
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalIndexImportCandidateV2 {
    pub module_resource_kind: String,
    pub remote_provider: Option<String>,
    pub remote_id: String,
    pub canonical_url: Option<String>,
    pub mechanical_name: String,
    pub source_fields: Value,
    pub usage_pipeline: Option<String>,
    pub remote_status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalIndexImportOutcomeV2 {
    pub created: Vec<ExternalIndexCompositeId>,
    pub existing: Vec<ExternalIndexCompositeId>,
    pub skipped: Vec<ExternalIndexSkippedV2>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalIndexSkippedV2 {
    pub remote_id: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalIndexV2Error {
    InvalidModuleId,
    InvalidPublicKey,
    NotFound,
    MergeRequiresLeafPackages,
    SplitRequiresItems,
    CrossModuleMerge,
    Conflict,
}

impl fmt::Display for ExternalIndexV2Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidModuleId => "invalid module id",
            Self::InvalidPublicKey => "invalid public key",
            Self::NotFound => "external entry not found",
            Self::MergeRequiresLeafPackages => "merge requires leaf packages",
            Self::SplitRequiresItems => "split requires package items",
            Self::CrossModuleMerge => "cross-module merge is not allowed",
            Self::Conflict => "external index conflict",
        };
        formatter.write_str(message)
    }
}

pub(crate) fn validate_module_id(module_id: &str) -> Result<(), ExternalIndexV2Error> {
    if module_id.is_empty()
        || module_id.len() > 64
        || !module_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(ExternalIndexV2Error::InvalidModuleId);
    }
    Ok(())
}

/// Per-module id pool. Freed ids are reused in ascending order; merged item ids
/// never enter this pool.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalIndexModuleIdPool {
    next_id: u64,
    freed: BTreeSet<u64>,
}

impl ExternalIndexModuleIdPool {
    #[must_use]
    pub const fn next_id(&self) -> u64 {
        self.next_id
    }

    /// Allocates the smallest available positive integer.
    pub fn allocate(&mut self) -> u64 {
        if let Some(first) = self.freed.pop_first() {
            return first;
        }
        self.next_id += 1;
        self.next_id
    }

    /// Returns a manually deleted package id to the reusable pool.
    pub fn release(&mut self, id: u64) -> bool {
        if id == 0 {
            return false;
        }
        self.freed.insert(id)
    }

    /// True when the id is still available for allocation: either it was
    /// freed or it has never been handed out.
    #[must_use]
    pub fn is_available(&self, id: u64) -> bool {
        id != 0 && (id > self.next_id || self.freed.contains(&id))
    }
}

/// In-memory v2 catalog used by unit tests and as the reference semantics for
/// the future PostgreSQL adapter.
#[derive(Clone, Debug, Default)]
pub struct ExternalIndexCatalogV2 {
    entries: BTreeMap<(String, String, u64), ExternalIndexEntryV2>,
    pools: BTreeMap<(String, String), ExternalIndexModuleIdPool>,
    now_unix_ms: u64,
}

impl ExternalIndexCatalogV2 {
    #[must_use]
    pub fn new(now_unix_ms: u64) -> Self {
        Self {
            entries: BTreeMap::new(),
            pools: BTreeMap::new(),
            now_unix_ms,
        }
    }

    pub fn set_now(&mut self, now_unix_ms: u64) {
        self.now_unix_ms = now_unix_ms;
    }

    #[must_use]
    pub fn entry(&self, id: &ExternalIndexCompositeId) -> Option<&ExternalIndexEntryV2> {
        self.entries.get(&key_of(id))
    }

    pub fn entries(&self) -> impl Iterator<Item = &ExternalIndexEntryV2> {
        self.entries.values()
    }

    #[must_use]
    pub fn pool(&self, owner_id: &str, module_id: &str) -> Option<&ExternalIndexModuleIdPool> {
        self.pools.get(&(owner_id.to_owned(), module_id.to_owned()))
    }

    fn pool_mut(&mut self, owner_id: &str, module_id: &str) -> &mut ExternalIndexModuleIdPool {
        self.pools
            .entry((owner_id.to_owned(), module_id.to_owned()))
            .or_default()
    }

    /// Imports candidates using exact canonical URLs. A single URL match is
    /// replaced in place (and returned as `existing`); entries with a different
    /// URL are created even when a provider happens to reuse its remote id.
    pub fn import(
        &mut self,
        owner_id: &str,
        module_id: &str,
        candidates: impl IntoIterator<Item = ExternalIndexImportCandidateV2>,
    ) -> Result<ExternalIndexImportOutcomeV2, ExternalIndexV2Error> {
        validate_module_id(module_id)?;
        let mut outcome = ExternalIndexImportOutcomeV2::default();
        for candidate in candidates {
            if candidate.remote_id.trim().is_empty() {
                outcome.skipped.push(ExternalIndexSkippedV2 {
                    remote_id: candidate.remote_id,
                    reason: "empty remote id".to_owned(),
                });
                continue;
            }
            if candidate
                .canonical_url
                .as_deref()
                .is_none_or(|value| value.is_empty())
            {
                outcome.skipped.push(ExternalIndexSkippedV2 {
                    remote_id: candidate.remote_id.clone(),
                    reason: "empty canonical url".to_owned(),
                });
                continue;
            }
            if matches!(candidate.remote_status.as_str(), "removed" | "unavailable") {
                outcome.skipped.push(ExternalIndexSkippedV2 {
                    remote_id: candidate.remote_id.clone(),
                    reason: "remote resource is not available".to_owned(),
                });
                continue;
            }
            let matches = self.find_canonical(owner_id, module_id, &candidate);
            if matches.len() > 1 {
                outcome.skipped.push(ExternalIndexSkippedV2 {
                    remote_id: candidate.remote_id.clone(),
                    reason: "ambiguous canonical url".to_owned(),
                });
                continue;
            }
            if let Some(existing_id) = matches.first().cloned() {
                let existing = self
                    .entries
                    .get_mut(&key_of(&existing_id))
                    .expect("canonical match must remain present");
                if existing.module_resource_kind != candidate.module_resource_kind
                    || existing.usage_pipeline.as_deref() != candidate.usage_pipeline.as_deref()
                {
                    outcome.skipped.push(ExternalIndexSkippedV2 {
                        remote_id: candidate.remote_id.clone(),
                        reason: "canonical url type conflict".to_owned(),
                    });
                    continue;
                }
                existing.user_display_name = None;
                existing.remote_provider = candidate.remote_provider;
                existing.remote_id = candidate.remote_id;
                existing.mechanical_name = candidate.mechanical_name;
                existing.source_fields = candidate.source_fields;
                existing.remote_status = candidate.remote_status;
                existing.row_revision = existing.row_revision.saturating_add(1);
                existing.updated_at_unix_ms = self.now_unix_ms;
                outcome.existing.push(existing_id);
                continue;
            }
            let id = self.create_package(owner_id, module_id, candidate)?;
            outcome.created.push(id);
        }
        Ok(outcome)
    }

    fn find_canonical(
        &self,
        owner_id: &str,
        module_id: &str,
        candidate: &ExternalIndexImportCandidateV2,
    ) -> Vec<ExternalIndexCompositeId> {
        let Some(canonical_url) = candidate.canonical_url.as_deref() else {
            return Vec::new();
        };
        self.entries
            .values()
            .filter(|entry| {
                entry.id.owner_id == owner_id
                    && entry.id.module_id == module_id
                    && entry.canonical_url.as_deref() == Some(canonical_url)
            })
            .map(|entry| entry.id.clone())
            .collect()
    }

    fn create_package(
        &mut self,
        owner_id: &str,
        module_id: &str,
        candidate: ExternalIndexImportCandidateV2,
    ) -> Result<ExternalIndexCompositeId, ExternalIndexV2Error> {
        let module_resource_id = self.pool_mut(owner_id, module_id).allocate();
        let id = ExternalIndexCompositeId::new(owner_id, module_id, module_resource_id);
        let now = self.now_unix_ms;
        self.entries.insert(
            key_of(&id),
            ExternalIndexEntryV2 {
                id: id.clone(),
                role: ExternalIndexRoleV2::Package,
                module_resource_kind: candidate.module_resource_kind,
                remote_provider: candidate.remote_provider,
                remote_id: candidate.remote_id,
                canonical_url: candidate.canonical_url,
                user_display_name: None,
                mechanical_name: candidate.mechanical_name,
                source_fields: candidate.source_fields,
                usage_pipeline: candidate.usage_pipeline,
                parent_id: None,
                remote_status: candidate.remote_status,
                row_revision: 1,
                created_at_unix_ms: now,
                updated_at_unix_ms: now,
            },
        );
        Ok(id)
    }

    /// Merges leaf packages into one named package. Member ids are preserved
    /// and never return to the reusable pool.
    pub fn merge_packages(
        &mut self,
        owner_id: &str,
        module_id: &str,
        package_ids: &[u64],
        new_name: &str,
    ) -> Result<ExternalIndexCompositeId, ExternalIndexV2Error> {
        if new_name.trim().is_empty() {
            return Err(ExternalIndexV2Error::Conflict);
        }
        if package_ids.len() < 2 {
            return Err(ExternalIndexV2Error::MergeRequiresLeafPackages);
        }
        let package_keys: BTreeSet<(String, String, u64)> = package_ids
            .iter()
            .map(|id| (owner_id.to_owned(), module_id.to_owned(), *id))
            .collect();
        let mut members: Vec<ExternalIndexCompositeId> = Vec::new();
        for key in &package_keys {
            let entry = self
                .entries
                .get(key)
                .ok_or(ExternalIndexV2Error::NotFound)?;
            if !entry.is_package()
                || entry.parent_id.is_some()
                || self
                    .entries
                    .values()
                    .any(|candidate| candidate.parent_id.as_ref() == Some(&entry.id))
            {
                return Err(ExternalIndexV2Error::MergeRequiresLeafPackages);
            }
            members.push(entry.id.clone());
        }
        let new_package_id = self.pool_mut(owner_id, module_id).allocate();
        let new_package = ExternalIndexCompositeId::new(owner_id, module_id, new_package_id);
        let now = self.now_unix_ms;
        self.entries.insert(
            key_of(&new_package),
            ExternalIndexEntryV2 {
                id: new_package.clone(),
                role: ExternalIndexRoleV2::Package,
                module_resource_kind: "package".to_owned(),
                remote_provider: None,
                remote_id: format!("local:{}", new_package.public_key()),
                canonical_url: None,
                user_display_name: Some(new_name.trim().to_owned()),
                mechanical_name: new_name.trim().to_owned(),
                source_fields: serde_json::json!({}),
                usage_pipeline: None,
                parent_id: None,
                remote_status: "active".to_owned(),
                row_revision: 1,
                created_at_unix_ms: now,
                updated_at_unix_ms: now,
            },
        );
        for member in members {
            let entry = self
                .entries
                .get_mut(&key_of(&member))
                .ok_or(ExternalIndexV2Error::NotFound)?;
            entry.role = ExternalIndexRoleV2::Item;
            entry.parent_id = Some(new_package.clone());
            entry.row_revision += 1;
            entry.updated_at_unix_ms = now;
        }
        Ok(new_package)
    }

    /// Splits selected items back into independent packages using their old ids.
    pub fn split_items(
        &mut self,
        package_id: &ExternalIndexCompositeId,
        item_ids: &[u64],
    ) -> Result<Vec<ExternalIndexCompositeId>, ExternalIndexV2Error> {
        let package = self
            .entries
            .get(&key_of(package_id))
            .ok_or(ExternalIndexV2Error::NotFound)?;
        if !package.is_package() {
            return Err(ExternalIndexV2Error::SplitRequiresItems);
        }
        let now = self.now_unix_ms;
        let mut split = Vec::new();
        for item_id in item_ids {
            let key = (
                package_id.owner_id.clone(),
                package_id.module_id.clone(),
                *item_id,
            );
            let entry = self
                .entries
                .get_mut(&key)
                .ok_or(ExternalIndexV2Error::NotFound)?;
            if entry.role != ExternalIndexRoleV2::Item
                || entry.parent_id.as_ref() != Some(package_id)
            {
                return Err(ExternalIndexV2Error::SplitRequiresItems);
            }
            entry.role = ExternalIndexRoleV2::Package;
            entry.parent_id = None;
            entry.row_revision += 1;
            entry.updated_at_unix_ms = now;
            split.push(entry.id.clone());
        }
        Ok(split)
    }

    /// Deletes a package and its members. Only the package id re-enters the
    /// reusable pool; member ids stay retired forever.
    pub fn delete_package(
        &mut self,
        package_id: &ExternalIndexCompositeId,
    ) -> Result<usize, ExternalIndexV2Error> {
        let package = self
            .entries
            .get(&key_of(package_id))
            .ok_or(ExternalIndexV2Error::NotFound)?;
        if !package.is_package() {
            return Err(ExternalIndexV2Error::Conflict);
        }
        let member_keys: Vec<(String, String, u64)> = self
            .entries
            .values()
            .filter(|entry| entry.parent_id.as_ref() == Some(package_id))
            .map(|entry| key_of(&entry.id))
            .collect();
        let mut removed = 0;
        for key in member_keys {
            self.entries.remove(&key);
            removed += 1;
        }
        self.entries.remove(&key_of(package_id));
        self.pool_mut(&package_id.owner_id, &package_id.module_id)
            .release(package_id.module_resource_id);
        Ok(removed + 1)
    }
}

fn key_of(id: &ExternalIndexCompositeId) -> (String, String, u64) {
    (
        id.owner_id.clone(),
        id.module_id.clone(),
        id.module_resource_id,
    )
}

/// Idempotent migration SQL for the v2 tables. The real adapter will run this
/// inside the existing migration framework; it is kept here as the contract.
pub const EXTERNAL_INDEX_V2_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.external_index_entries_v2 (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    module_id text NOT NULL CHECK (module_id ~ '^[a-z0-9_]{1,64}$'),
    module_resource_id bigint NOT NULL CHECK (module_resource_id > 0),
    role text NOT NULL CHECK (role IN ('package', 'item')),
    module_resource_kind text NOT NULL CHECK (length(module_resource_kind) BETWEEN 1 AND 64),
    remote_provider text,
    remote_id text NOT NULL CHECK (length(remote_id) BETWEEN 1 AND 2048),
    canonical_url text,
    user_display_name text,
    mechanical_name text NOT NULL CHECK (length(mechanical_name) BETWEEN 1 AND 256),
    source_fields_json jsonb NOT NULL CHECK (jsonb_typeof(source_fields_json) = 'object'),
    usage_pipeline text,
    parent_module_id text,
    parent_module_resource_id bigint,
    remote_status text NOT NULL CHECK (remote_status IN ('active','private','removed','auth_required','unavailable','unknown')),
    row_revision bigint NOT NULL CHECK (row_revision > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (owner_id, module_id, module_resource_id),
    CHECK (
        (role = 'item' AND parent_module_id IS NOT NULL AND parent_module_resource_id IS NOT NULL)
        OR (role = 'package' AND parent_module_id IS NULL AND parent_module_resource_id IS NULL)
    ),
    CHECK (
        (usage_pipeline IS NULL AND module_resource_kind = 'package')
        OR (usage_pipeline IN ('external.audio','external.video','external.web'))
    )
);

CREATE UNIQUE INDEX IF NOT EXISTS external_index_entries_v2_remote_identity
ON yichen_resource.external_index_entries_v2(
    owner_id, module_id, remote_provider, module_resource_kind, remote_id
);

CREATE INDEX IF NOT EXISTS external_index_entries_v2_parent
ON yichen_resource.external_index_entries_v2(owner_id, parent_module_id, parent_module_resource_id);

CREATE TABLE IF NOT EXISTS yichen_resource.external_import_sources_v2 (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    module_id text NOT NULL CHECK (module_id ~ '^[a-z0-9_]{1,64}$'),
    source_kind text NOT NULL CHECK (length(source_kind) BETWEEN 1 AND 64),
    remote_source_id text NOT NULL CHECK (length(remote_source_id) BETWEEN 1 AND 2048),
    title text NOT NULL CHECK (length(title) BETWEEN 1 AND 256),
    last_synced_at_unix_ms bigint NOT NULL CHECK (last_synced_at_unix_ms > 0),
    reported_count bigint NOT NULL CHECK (reported_count >= 0),
    PRIMARY KEY (owner_id, module_id, source_kind, remote_source_id)
);

CREATE TABLE IF NOT EXISTS yichen_resource.external_module_id_pools_v2 (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    module_id text NOT NULL CHECK (module_id ~ '^[a-z0-9_]{1,64}$'),
    next_id bigint NOT NULL CHECK (next_id > 0),
    PRIMARY KEY (owner_id, module_id)
);

CREATE TABLE IF NOT EXISTS yichen_resource.external_index_retired_ids_v2 (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    module_id text NOT NULL CHECK (module_id ~ '^[a-z0-9_]{1,64}$'),
    module_resource_id bigint NOT NULL CHECK (module_resource_id > 0),
    PRIMARY KEY (owner_id, module_id, module_resource_id)
);
"#;

/// Data migration that makes `module_resource_id` globally unique per owner
/// across all modules. The v2 entry table still keeps the composite primary
/// key `(owner_id, module_id, module_resource_id)`, but the desktop logic
/// snapshot requires a single numeric id per external resource. Older rows
/// were allocated per module and could collide (e.g. `bilibili:1` and
/// `web_page:1`), which made the aggregated external directory invalid.
///
/// The migration renumbers every entry per owner (deterministic module order),
/// fixes parent references with the same mapping, resets per-module pools to
/// the global high-water mark, and drops invalid persisted `cid: 0` fields so
/// playback refetches real page information.
pub const EXTERNAL_INDEX_V2_GLOBAL_IDS_MIGRATION_SQL: &str = r#"
CREATE TEMP TABLE _yichen_v2_global_ids (
    owner_id text,
    module_id text,
    old_id bigint,
    new_id bigint
);

INSERT INTO _yichen_v2_global_ids (owner_id, module_id, old_id, new_id)
SELECT owner_id, module_id, module_resource_id,
       row_number() OVER (
           PARTITION BY owner_id
           ORDER BY module_id, module_resource_id
       )::bigint
FROM yichen_resource.external_index_entries_v2;

-- Two-phase renumbering avoids transient primary-key collisions.
UPDATE yichen_resource.external_index_entries_v2 e
SET module_resource_id = m.new_id + 1000000000
FROM _yichen_v2_global_ids m
WHERE e.owner_id = m.owner_id
  AND e.module_id = m.module_id
  AND e.module_resource_id = m.old_id
  AND e.module_resource_id <> m.new_id;

UPDATE yichen_resource.external_index_entries_v2 e
SET module_resource_id = m.new_id
FROM _yichen_v2_global_ids m
WHERE e.owner_id = m.owner_id
  AND e.module_id = m.module_id
  AND e.module_resource_id = m.new_id + 1000000000;

UPDATE yichen_resource.external_index_entries_v2 e
SET parent_module_resource_id = m.new_id
FROM _yichen_v2_global_ids m
WHERE e.parent_module_id IS NOT NULL
  AND e.parent_module_id = m.module_id
  AND e.parent_module_resource_id = m.old_id
  AND e.parent_module_resource_id <> m.new_id;

UPDATE yichen_resource.external_module_id_pools_v2 p
SET next_id = COALESCE(g.max_id, 0) + 1
FROM (
    SELECT owner_id, MAX(used) AS max_id
    FROM (
        SELECT owner_id, module_resource_id AS used
        FROM yichen_resource.external_index_entries_v2
        UNION ALL
        SELECT owner_id, module_resource_id
        FROM yichen_resource.external_index_retired_ids_v2
    ) u
    GROUP BY owner_id
) g
WHERE p.owner_id = g.owner_id
  AND p.next_id <= g.max_id;

-- Persisted cid=0 makes playurl fail with -400; let prepare refetch it.
UPDATE yichen_resource.external_index_entries_v2
SET source_fields_json = source_fields_json - 'cid'
WHERE source_fields_json ? 'cid'
  AND jsonb_typeof(source_fields_json->'cid') = 'number'
  AND (source_fields_json->>'cid')::bigint = 0;

DROP TABLE _yichen_v2_global_ids;
"#;

/// v4: per-module health state plus the aggregate (total) external index
/// cache.  The aggregate mirrors the sub-module partitions of
/// ``external_index_entries_v2`` so a module error can hide only its own rows
/// while every other module keeps serving data.
pub const EXTERNAL_INDEX_V2_AGGREGATE_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.external_index_module_state_v2 (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    module_id text NOT NULL CHECK (module_id ~ '^[a-z0-9_]{1,64}$'),
    module_order bigint NOT NULL CHECK (module_order >= 0),
    status text NOT NULL CHECK (status IN ('healthy', 'error', 'hidden')),
    error_code text CHECK (error_code IS NULL OR length(error_code) BETWEEN 1 AND 128),
    error_message text CHECK (
        error_message IS NULL OR length(error_message) BETWEEN 1 AND 2048
    ),
    last_aggregate_sync_at_unix_ms bigint CHECK (
        last_aggregate_sync_at_unix_ms IS NULL OR last_aggregate_sync_at_unix_ms > 0
    ),
    sync_revision bigint NOT NULL CHECK (sync_revision > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (owner_id, module_id)
);

CREATE TABLE IF NOT EXISTS yichen_resource.external_index_aggregate_v2 (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    module_id text NOT NULL CHECK (module_id ~ '^[a-z0-9_]{1,64}$'),
    module_resource_id bigint NOT NULL CHECK (module_resource_id > 0),
    role text NOT NULL CHECK (role IN ('package', 'item')),
    module_resource_kind text NOT NULL CHECK (length(module_resource_kind) BETWEEN 1 AND 64),
    remote_provider text,
    remote_id text NOT NULL CHECK (length(remote_id) BETWEEN 1 AND 2048),
    canonical_url text,
    user_display_name text,
    mechanical_name text NOT NULL CHECK (length(mechanical_name) BETWEEN 1 AND 256),
    source_fields_json jsonb NOT NULL CHECK (jsonb_typeof(source_fields_json) = 'object'),
    usage_pipeline text,
    parent_module_id text,
    parent_module_resource_id bigint,
    remote_status text NOT NULL CHECK (remote_status IN ('active','private','removed','auth_required','unavailable','unknown')),
    row_revision bigint NOT NULL CHECK (row_revision > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    content_fingerprint text NOT NULL CHECK (length(content_fingerprint) BETWEEN 32 AND 128),
    PRIMARY KEY (owner_id, module_id, module_resource_id),
    CHECK (
        (role = 'item' AND parent_module_id IS NOT NULL AND parent_module_resource_id IS NOT NULL)
        OR (role = 'package' AND parent_module_id IS NULL AND parent_module_resource_id IS NULL)
    ),
    CHECK (
        (usage_pipeline IS NULL AND module_resource_kind = 'package')
        OR (usage_pipeline IN ('external.audio','external.video','external.web'))
    )
);

CREATE INDEX IF NOT EXISTS external_index_aggregate_v2_owner_order
ON yichen_resource.external_index_aggregate_v2(owner_id, module_id, module_resource_id);
"#;

/// Records row-level decode failures without retaining the damaged payload.
///
/// A single malformed row must not make its whole provider module unavailable.
/// The primary table remains the repair authority; this table is only a
/// circuit breaker and a bounded diagnostic index. Successful writes and
/// successful decodes remove the matching marker.
pub const EXTERNAL_INDEX_V2_QUARANTINE_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.external_index_quarantine_v2 (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    module_id text NOT NULL CHECK (module_id ~ '^[a-z0-9_]{1,64}$'),
    module_resource_id bigint NOT NULL CHECK (module_resource_id > 0),
    error_code text NOT NULL CHECK (length(error_code) BETWEEN 1 AND 128),
    first_seen_at_unix_ms bigint NOT NULL CHECK (first_seen_at_unix_ms > 0),
    last_seen_at_unix_ms bigint NOT NULL CHECK (
        last_seen_at_unix_ms >= first_seen_at_unix_ms
    ),
    occurrence_count bigint NOT NULL CHECK (occurrence_count > 0),
    PRIMARY KEY (owner_id, module_id, module_resource_id)
);

CREATE INDEX IF NOT EXISTS external_index_quarantine_v2_owner_module
ON yichen_resource.external_index_quarantine_v2(owner_id, module_id, module_resource_id);

CREATE OR REPLACE FUNCTION yichen_resource.clear_external_index_quarantine_v2()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        DELETE FROM yichen_resource.external_index_quarantine_v2
        WHERE owner_id = OLD.owner_id
          AND module_id = OLD.module_id
          AND module_resource_id = OLD.module_resource_id;
        RETURN OLD;
    END IF;

    IF TG_OP = 'UPDATE' THEN
        DELETE FROM yichen_resource.external_index_quarantine_v2
        WHERE owner_id = OLD.owner_id
          AND module_id = OLD.module_id
          AND module_resource_id = OLD.module_resource_id;
    END IF;

    DELETE FROM yichen_resource.external_index_quarantine_v2
    WHERE owner_id = NEW.owner_id
      AND module_id = NEW.module_id
      AND module_resource_id = NEW.module_resource_id;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS external_index_entries_v2_clear_quarantine
ON yichen_resource.external_index_entries_v2;

CREATE TRIGGER external_index_entries_v2_clear_quarantine
AFTER INSERT OR UPDATE OR DELETE ON yichen_resource.external_index_entries_v2
FOR EACH ROW EXECUTE FUNCTION yichen_resource.clear_external_index_quarantine_v2();
"#;

/// Scalable table navigation and owner-wide ID allocation. This is a new
/// migration rather than an edit to v2/v4 so deployed checksum history stays
/// valid.
pub const EXTERNAL_INDEX_V2_SCALE_MIGRATION_SQL: &str = r#"
CREATE EXTENSION IF NOT EXISTS pg_trgm;

CREATE TABLE IF NOT EXISTS yichen_resource.external_owner_id_pools_v2 (
    owner_id text PRIMARY KEY CHECK (length(owner_id) BETWEEN 1 AND 128),
    next_id bigint NOT NULL CHECK (next_id > 0)
);

ALTER TABLE yichen_resource.external_index_entries_v2
ADD COLUMN IF NOT EXISTS search_text text GENERATED ALWAYS AS (
    lower(
        COALESCE(user_display_name, '') || ' ' || mechanical_name || ' ' ||
        remote_id || ' ' || COALESCE(remote_provider, '') || ' ' ||
        COALESCE(canonical_url, '') || ' ' || module_id || ' ' ||
        COALESCE(source_fields_json ->> 'name', '') || ' ' ||
        COALESCE(source_fields_json ->> 'title', '') || ' ' ||
        COALESCE(source_fields_json ->> 'artist', '') || ' ' ||
        COALESCE(source_fields_json ->> 'artists', '') || ' ' ||
        COALESCE(source_fields_json ->> 'upper', '') || ' ' ||
        COALESCE(source_fields_json ->> 'album', '') || ' ' ||
        COALESCE(source_fields_json ->> 'folder_path', '') || ' ' ||
        COALESCE(source_fields_json ->> 'path', '') || ' ' ||
        COALESCE(source_fields_json ->> 'description', '')
    )
) STORED;

ALTER TABLE yichen_resource.external_index_aggregate_v2
ADD COLUMN IF NOT EXISTS search_text text GENERATED ALWAYS AS (
    lower(
        COALESCE(user_display_name, '') || ' ' || mechanical_name || ' ' ||
        remote_id || ' ' || COALESCE(remote_provider, '') || ' ' ||
        COALESCE(canonical_url, '') || ' ' || module_id || ' ' ||
        COALESCE(source_fields_json ->> 'name', '') || ' ' ||
        COALESCE(source_fields_json ->> 'title', '') || ' ' ||
        COALESCE(source_fields_json ->> 'artist', '') || ' ' ||
        COALESCE(source_fields_json ->> 'artists', '') || ' ' ||
        COALESCE(source_fields_json ->> 'upper', '') || ' ' ||
        COALESCE(source_fields_json ->> 'album', '') || ' ' ||
        COALESCE(source_fields_json ->> 'folder_path', '') || ' ' ||
        COALESCE(source_fields_json ->> 'path', '') || ' ' ||
        COALESCE(source_fields_json ->> 'description', '')
    )
) STORED;

CREATE INDEX IF NOT EXISTS external_index_entries_v2_search
ON yichen_resource.external_index_entries_v2 USING GIN(search_text gin_trgm_ops);

CREATE INDEX IF NOT EXISTS external_index_aggregate_v2_search
ON yichen_resource.external_index_aggregate_v2 USING GIN(search_text gin_trgm_ops);

CREATE UNIQUE INDEX IF NOT EXISTS external_index_entries_v2_owner_global_id
ON yichen_resource.external_index_entries_v2(owner_id, module_resource_id);

CREATE INDEX IF NOT EXISTS external_index_entries_v2_module_provider_order
ON yichen_resource.external_index_entries_v2(
    owner_id, module_id, remote_provider, module_resource_id
)
WHERE parent_module_resource_id IS NULL;

CREATE INDEX IF NOT EXISTS external_index_entries_v2_module_parent_order
ON yichen_resource.external_index_entries_v2(
    owner_id, module_id, parent_module_resource_id, module_resource_id
);

CREATE UNIQUE INDEX IF NOT EXISTS external_index_aggregate_v2_owner_global_id
ON yichen_resource.external_index_aggregate_v2(owner_id, module_resource_id);

CREATE INDEX IF NOT EXISTS external_index_aggregate_v2_module_provider_order
ON yichen_resource.external_index_aggregate_v2(
    owner_id, module_id, remote_provider, module_resource_id
)
WHERE parent_module_resource_id IS NULL;

CREATE INDEX IF NOT EXISTS external_index_retired_ids_v2_owner_order
ON yichen_resource.external_index_retired_ids_v2(owner_id, module_resource_id);
"#;

/// Insert-only local cover references. Blobs live in the identity-scoped
/// filesystem store; this table binds a newly indexed raw row to its immutable
/// local content digest. Deleting the raw row drops only the binding, never the
/// blob, so cache cleanup remains an explicit user action.
pub const EXTERNAL_INDEX_V2_COVER_REF_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.external_index_cover_refs_v2 (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    module_id text NOT NULL CHECK (module_id IN ('netmusic_music', 'bilibili')),
    module_resource_id bigint NOT NULL CHECK (module_resource_id > 0),
    cache_provider text NOT NULL CHECK (cache_provider IN ('netease','qq','kugou','bilibili')),
    remote_provider text,
    remote_id text NOT NULL CHECK (length(remote_id) BETWEEN 1 AND 2048),
    cover_ref text NOT NULL CHECK (
        cover_ref ~ '^(netease|qq|kugou|bilibili):[0-9a-f]{64}$'
        AND split_part(cover_ref, ':', 1) = cache_provider
    ),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    PRIMARY KEY (owner_id, module_id, module_resource_id),
    FOREIGN KEY (owner_id, module_id, module_resource_id)
        REFERENCES yichen_resource.external_index_entries_v2(
            owner_id, module_id, module_resource_id
        ) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS external_index_cover_refs_v2_provider_ref
ON yichen_resource.external_index_cover_refs_v2(owner_id, cache_provider, cover_ref);

CREATE OR REPLACE FUNCTION yichen_resource.reject_external_cover_ref_update_v2()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'external cover references are insert-only'
        USING ERRCODE = 'check_violation';
END;
$$;

DROP TRIGGER IF EXISTS external_index_cover_refs_v2_insert_only
ON yichen_resource.external_index_cover_refs_v2;

CREATE TRIGGER external_index_cover_refs_v2_insert_only
BEFORE UPDATE ON yichen_resource.external_index_cover_refs_v2
FOR EACH ROW EXECUTE FUNCTION yichen_resource.reject_external_cover_ref_update_v2();

CREATE OR REPLACE FUNCTION yichen_resource.reject_external_remote_payload_update_v2()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF (OLD.module_id IN ('netmusic_music', 'bilibili')
        OR NEW.module_id IN ('netmusic_music', 'bilibili')) AND (
        NEW.owner_id IS DISTINCT FROM OLD.owner_id
        OR NEW.module_id IS DISTINCT FROM OLD.module_id
        OR NEW.module_resource_id IS DISTINCT FROM OLD.module_resource_id
        OR NEW.module_resource_kind IS DISTINCT FROM OLD.module_resource_kind
        OR NEW.remote_provider IS DISTINCT FROM OLD.remote_provider
        OR NEW.remote_id IS DISTINCT FROM OLD.remote_id
        OR NEW.canonical_url IS DISTINCT FROM OLD.canonical_url
        OR NEW.mechanical_name IS DISTINCT FROM OLD.mechanical_name
        OR NEW.source_fields_json IS DISTINCT FROM OLD.source_fields_json
        OR NEW.usage_pipeline IS DISTINCT FROM OLD.usage_pipeline
        OR NEW.remote_status IS DISTINCT FROM OLD.remote_status
        OR NEW.created_at_unix_ms IS DISTINCT FROM OLD.created_at_unix_ms
    ) THEN
        RAISE EXCEPTION 'remote external payload is immutable; delete and reindex it'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS external_index_entries_v2_remote_payload_immutable
ON yichen_resource.external_index_entries_v2;

CREATE TRIGGER external_index_entries_v2_remote_payload_immutable
BEFORE UPDATE ON yichen_resource.external_index_entries_v2
FOR EACH ROW EXECUTE FUNCTION yichen_resource.reject_external_remote_payload_update_v2();

CREATE OR REPLACE FUNCTION yichen_resource.external_index_cover_ref_v2(
    p_owner_id text,
    p_module_id text,
    p_module_resource_id bigint
) RETURNS text
LANGUAGE sql
STABLE
PARALLEL SAFE
AS $$
    SELECT cover_ref
    FROM yichen_resource.external_index_cover_refs_v2
    WHERE owner_id = p_owner_id
      AND module_id = p_module_id
      AND module_resource_id = p_module_resource_id
$$;
"#;

/// Adds the user-authored text layer to the existing external rows. Platform
/// payloads remain in `source_fields_json` and are still protected by the
/// remote-payload trigger; this column is the only editable content surface.
pub const EXTERNAL_INDEX_V2_USER_CONTENT_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_resource.external_index_entries_v2
ADD COLUMN IF NOT EXISTS user_content_json jsonb NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE yichen_resource.external_index_aggregate_v2
ADD COLUMN IF NOT EXISTS user_content_json jsonb NOT NULL DEFAULT '{}'::jsonb;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'external_index_entries_v2_user_content_shape'
          AND conrelid = 'yichen_resource.external_index_entries_v2'::regclass
    ) THEN
        ALTER TABLE yichen_resource.external_index_entries_v2
        ADD CONSTRAINT external_index_entries_v2_user_content_shape CHECK (
            jsonb_typeof(user_content_json) = 'object'
            AND octet_length(user_content_json::text) <= 65536
        );
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'external_index_aggregate_v2_user_content_shape'
          AND conrelid = 'yichen_resource.external_index_aggregate_v2'::regclass
    ) THEN
        ALTER TABLE yichen_resource.external_index_aggregate_v2
        ADD CONSTRAINT external_index_aggregate_v2_user_content_shape CHECK (
            jsonb_typeof(user_content_json) = 'object'
            AND octet_length(user_content_json::text) <= 65536
        );
    END IF;
END
$$;
"#;

/// v9 changes explicit import identity from mutable provider ids to the exact
/// source URL supplied by the channel adapter. Historical duplicate URLs are
/// intentionally retained: the import transaction detects them and reports an
/// ambiguity instead of silently merging resource/package relationships.
pub const EXTERNAL_INDEX_V2_REIMPORT_MIGRATION_SQL: &str = r#"
DROP INDEX IF EXISTS yichen_resource.external_index_entries_v2_remote_identity;

DROP TRIGGER IF EXISTS external_index_entries_v2_remote_payload_immutable
ON yichen_resource.external_index_entries_v2;

DROP TRIGGER IF EXISTS external_index_cover_refs_v2_insert_only
ON yichen_resource.external_index_cover_refs_v2;

CREATE INDEX IF NOT EXISTS external_index_entries_v2_canonical_url
ON yichen_resource.external_index_entries_v2(owner_id, module_id, canonical_url)
WHERE canonical_url IS NOT NULL;

CREATE INDEX IF NOT EXISTS external_index_entries_v2_remote_lookup
ON yichen_resource.external_index_entries_v2(
    owner_id, module_id, remote_provider, module_resource_kind, remote_id
);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(
        module_resource_kind: &str,
        remote_provider: Option<&str>,
        remote_id: &str,
        mechanical_name: &str,
    ) -> ExternalIndexImportCandidateV2 {
        ExternalIndexImportCandidateV2 {
            module_resource_kind: module_resource_kind.to_owned(),
            remote_provider: remote_provider.map(str::to_owned),
            remote_id: remote_id.to_owned(),
            canonical_url: Some(format!("https://example.invalid/resource/{remote_id}")),
            mechanical_name: mechanical_name.to_owned(),
            source_fields: serde_json::json!({}),
            usage_pipeline: Some(PIPELINE_AUDIO.to_owned()),
            remote_status: "active".to_owned(),
        }
    }

    #[test]
    fn public_key_round_trip_and_zero_rejected() {
        let id = parse_external_index_public_key("owner-a", "bilibili:7").expect("valid");
        assert_eq!(id.public_key(), "bilibili:7");
        assert!(parse_external_index_public_key("owner-a", "bilibili:0").is_err());
        assert!(parse_external_index_public_key("owner-a", "no-separator").is_err());
    }

    #[test]
    fn id_pool_reuses_freed_holes_in_ascending_order() {
        let mut pool = ExternalIndexModuleIdPool::default();
        assert_eq!(pool.allocate(), 1);
        assert_eq!(pool.allocate(), 2);
        assert_eq!(pool.allocate(), 3);
        assert!(pool.release(2));
        assert_eq!(pool.allocate(), 2);
        assert_eq!(pool.allocate(), 4);
        assert!(!pool.release(0));
    }

    #[test]
    fn import_replaces_exact_url_but_preserves_resource_identity_and_creates_new_url() {
        let mut catalog = ExternalIndexCatalogV2::new(1_000);
        let mut first = candidate("song", Some("netease"), "song-1", "歌一");
        first.canonical_url = Some("https://music.example/song/1?source=a#raw".to_owned());
        let mut replacement = candidate("song", Some("qq"), "song-new-id", "歌一更新");
        replacement.canonical_url = first.canonical_url.clone();
        replacement.source_fields = serde_json::json!({"title": "新资料"});
        let mut different_url = candidate("song", Some("netease"), "song-new-id", "另一个资源");
        different_url.canonical_url = Some("https://music.example/song/2".to_owned());
        let gone = ExternalIndexImportCandidateV2 {
            remote_status: "removed".to_owned(),
            ..candidate("song", Some("netease"), "song-2", "已失效")
        };
        let outcome = catalog
            .import(
                "owner-a",
                MODULE_NETMUSIC_MUSIC,
                vec![first, replacement, different_url, gone],
            )
            .expect("import");
        assert_eq!(outcome.created.len(), 2);
        assert_eq!(outcome.existing.len(), 1);
        assert_eq!(outcome.skipped.len(), 1);
        assert_eq!(catalog.entries().count(), 2);
        assert_eq!(outcome.created[0].public_key(), "netmusic_music:1");
        assert_eq!(outcome.created[1].public_key(), "netmusic_music:2");
        let replaced = catalog.entry(&outcome.existing[0]).expect("replacement");
        assert_eq!(replaced.remote_provider.as_deref(), Some("qq"));
        assert_eq!(replaced.remote_id, "song-new-id");
        assert_eq!(replaced.mechanical_name, "歌一更新");
        assert_eq!(replaced.source_fields["title"], "新资料");
        assert_eq!(replaced.row_revision, 2);
    }

    #[test]
    fn import_requires_a_non_empty_canonical_url() {
        let mut catalog = ExternalIndexCatalogV2::new(1_000);
        let mut missing = candidate("song", Some("netease"), "song-1", "缺失网址");
        missing.canonical_url = None;
        let mut empty = candidate("song", Some("netease"), "song-2", "空网址");
        empty.canonical_url = Some(String::new());

        let outcome = catalog
            .import("owner-a", MODULE_NETMUSIC_MUSIC, vec![missing, empty])
            .expect("invalid candidates are reported as skipped business results");

        assert!(outcome.created.is_empty());
        assert!(outcome.existing.is_empty());
        assert_eq!(outcome.skipped.len(), 2);
        assert!(
            outcome
                .skipped
                .iter()
                .all(|entry| entry.reason == "empty canonical url")
        );
    }

    #[test]
    fn import_rejects_exact_url_type_changes_without_mutating_the_entry() {
        let mut catalog = ExternalIndexCatalogV2::new(1_000);
        let mut original = candidate("video", None, "BV1", "视频");
        original.canonical_url = Some("https://www.bilibili.com/video/BV1".to_owned());
        original.usage_pipeline = Some(PIPELINE_VIDEO.to_owned());
        let id = catalog
            .import("owner-a", MODULE_BILIBILI, vec![original])
            .expect("initial import")
            .created
            .remove(0);
        let mut conflicting = candidate("article", None, "cv1", "专栏");
        conflicting.canonical_url = Some("https://www.bilibili.com/video/BV1".to_owned());
        conflicting.usage_pipeline = Some(PIPELINE_WEB.to_owned());
        let outcome = catalog
            .import("owner-a", MODULE_BILIBILI, vec![conflicting])
            .expect("conflict is a skipped business result");
        assert!(outcome.created.is_empty());
        assert!(outcome.existing.is_empty());
        assert_eq!(outcome.skipped.len(), 1);
        let unchanged = catalog.entry(&id).expect("original entry");
        assert_eq!(unchanged.module_resource_kind, "video");
        assert_eq!(unchanged.remote_id, "BV1");
        assert_eq!(unchanged.row_revision, 1);
    }

    #[test]
    fn delete_cascades_members_and_reuses_only_package_id() {
        let mut catalog = ExternalIndexCatalogV2::new(1_000);
        let a = catalog
            .import(
                "owner-a",
                MODULE_BILIBILI,
                vec![candidate("video", None, "bv-1", "视频A")],
            )
            .expect("import")
            .created
            .remove(0);
        let b = catalog
            .import(
                "owner-a",
                MODULE_BILIBILI,
                vec![candidate("video", None, "bv-2", "视频B")],
            )
            .expect("import")
            .created
            .remove(0);
        let merged = catalog
            .merge_packages(
                "owner-a",
                MODULE_BILIBILI,
                &[a.module_resource_id, b.module_resource_id],
                "合集",
            )
            .expect("merge");
        assert_eq!(
            catalog.entry(&a).expect("member a").role,
            ExternalIndexRoleV2::Item
        );
        assert_eq!(
            catalog.entry(&b).expect("member b").role,
            ExternalIndexRoleV2::Item
        );
        let removed = catalog.delete_package(&merged).expect("delete");
        assert_eq!(removed, 3);
        assert!(catalog.entry(&merged).is_none());
        assert!(catalog.entry(&a).is_none());
        let next = catalog
            .import(
                "owner-a",
                MODULE_BILIBILI,
                vec![candidate("video", None, "bv-3", "新视频")],
            )
            .expect("import")
            .created
            .remove(0);
        // The package hole (3) is reused; member ids 1 and 2 are retired forever.
        assert_eq!(next.module_resource_id, merged.module_resource_id);
        assert!(
            !catalog
                .pool("owner-a", MODULE_BILIBILI)
                .expect("pool")
                .is_available(a.module_resource_id)
        );
    }

    #[test]
    fn split_restores_old_ids_as_packages() {
        let mut catalog = ExternalIndexCatalogV2::new(1_000);
        let a = catalog
            .import(
                "owner-a",
                MODULE_NETMUSIC_MUSIC,
                vec![candidate("song", Some("netease"), "s1", "一")],
            )
            .expect("import")
            .created
            .remove(0);
        let b = catalog
            .import(
                "owner-a",
                MODULE_NETMUSIC_MUSIC,
                vec![candidate("song", Some("netease"), "s2", "二")],
            )
            .expect("import")
            .created
            .remove(0);
        let merged = catalog
            .merge_packages(
                "owner-a",
                MODULE_NETMUSIC_MUSIC,
                &[a.module_resource_id, b.module_resource_id],
                "合并",
            )
            .expect("merge");
        let split = catalog
            .split_items(&merged, &[a.module_resource_id, b.module_resource_id])
            .expect("split");
        assert_eq!(split.len(), 2);
        assert_eq!(split[0], a);
        assert_eq!(split[1], b);
        assert!(catalog.entry(&a).expect("a").is_package());
        assert_eq!(catalog.entry(&a).expect("a").parent_id, None);
        assert!(catalog.entry(&b).expect("b").is_package());
    }

    #[test]
    fn merge_rejects_non_leaf_packages_and_cross_module() {
        let mut catalog = ExternalIndexCatalogV2::new(1_000);
        let a = catalog
            .import(
                "owner-a",
                MODULE_WEB_PAGE,
                vec![candidate("web_page", None, "u1", "页A")],
            )
            .expect("import")
            .created
            .remove(0);
        let b = catalog
            .import(
                "owner-a",
                MODULE_WEB_PAGE,
                vec![candidate("web_page", None, "u2", "页B")],
            )
            .expect("import")
            .created
            .remove(0);
        let c = catalog
            .import(
                "owner-a",
                MODULE_WEB_PAGE,
                vec![candidate("web_page", None, "u3", "页C")],
            )
            .expect("import")
            .created
            .remove(0);
        catalog
            .merge_packages(
                "owner-a",
                MODULE_WEB_PAGE,
                &[a.module_resource_id, b.module_resource_id],
                "子合集",
            )
            .expect("merge");
        // c is a leaf, but a is now an item -> merge of a+c must fail.
        assert_eq!(
            catalog.merge_packages(
                "owner-a",
                MODULE_WEB_PAGE,
                &[a.module_resource_id, c.module_resource_id],
                "非法合并",
            ),
            Err(ExternalIndexV2Error::MergeRequiresLeafPackages)
        );
    }
}
