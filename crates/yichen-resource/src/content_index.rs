//! Portable, user-approved content columns and folder-backed review/article references.
//!
//! The host supplies a registered credential and the original Task binding. This store
//! never submits a Task, opens a remote source, or decides whether an answer is useful.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;
use yichen_contracts::{RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES, ResourceExtensionDeclaration};

use crate::manager::{index_document_matches_credential, package_name_for_directory};
use crate::temporary_index_commit::read_existing_index_document;
use crate::{
    CredentialFileLock, RESOURCE_DATABASE_MANAGED_ROOT, ResourceCredentialErrorKind,
    ResourceCredentialPackage, begin_replace_package, canonical_lock_identity,
    metadata_is_link_like, read_package, sha256_hex,
};

mod pending_slot;
mod shared_snapshots;
pub use pending_slot::{PendingDelivery, PendingReplacement};

const SOURCES_DIR: &str = "索引资料";
const EXTENSION: &str = "yichen.resource_content_index";
const EXTENSION_REF: &str = "extensions/yichen-resource-content.json";
const SCHEMA_VERSION: u32 = 1;

type Cells = BTreeMap<String, Value>;
type Result<T> = std::result::Result<T, ContentIndexError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentIndexError {
    CredentialUnavailable,
    CredentialChanged,
    ItemUnavailable,
    PendingCandidate,
    CandidateChanged,
    InvalidTable,
    InvalidStore,
    CredentialCapacity,
    MaterialUnavailable,
    StorageUnavailable,
}

impl ContentIndexError {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::CredentialUnavailable => "resource.content_index.credential_unavailable",
            Self::CredentialChanged => "resource.content_index.credential_changed",
            Self::ItemUnavailable => "resource.content_index.item_unavailable",
            Self::PendingCandidate => "resource.content_index.pending_candidate",
            Self::CandidateChanged => "resource.content_index.candidate_changed",
            Self::InvalidTable => "resource.content_index.invalid_table",
            Self::InvalidStore => "resource.content_index.invalid_store",
            Self::CredentialCapacity => "resource.content_index.credential_capacity",
            Self::MaterialUnavailable => "resource.content_index.material_unavailable",
            Self::StorageUnavailable => "resource.content_index.storage_unavailable",
        }
    }
}

impl std::fmt::Display for ContentIndexError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ContentIndexError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentSourceReference {
    pub relative_ref: String,
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_fragment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContentIndexCandidate {
    pub execution_ref: String,
    pub values: Cells,
    pub references: Vec<ContentSourceReference>,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContentIndexView {
    pub values: Cells,
    pub references: Vec<ContentSourceReference>,
    pub candidate: Option<ContentIndexCandidate>,
    pub source_directory: Option<String>,
    pub credential_revision: u64,
    pub published: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContentSourceDocument {
    pub relative_ref: String,
    pub text: String,
    pub metadata: Cells,
}

#[derive(Serialize, Deserialize)]
struct Published {
    schema_version: u32,
    rows: BTreeMap<String, PublishedRow>,
}

impl Default for Published {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            rows: BTreeMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct PublishedRow {
    revision: u64,
    slot: u32,
    delivery: String,
    published_at_unix_ms: u64,
    values: Cells,
    buckets: Vec<u32>,
    references: Vec<ContentSourceReference>,
}

#[derive(Default, Serialize, Deserialize)]
struct LocalState {
    pending: BTreeMap<String, Pending>,
    cache: BTreeMap<String, ReferenceCache>,
    handled: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    execution_ref: String,
    credential_revision: u64,
    row_revision: u64,
    slot: u32,
    bucket: Option<u32>,
    values: Cells,
    references: Vec<ContentSourceReference>,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct ReferenceCache {
    row_revision: u64,
    references: Vec<ContentSourceReference>,
}

#[derive(Deserialize)]
struct Delivery {
    values: Cells,
    #[serde(default)]
    sources: Option<Vec<Cells>>,
}

struct DocumentToWrite {
    text: String,
    metadata: Cells,
}

impl Delivery {
    fn decode(raw: &str) -> Result<(Cells, Vec<DocumentToWrite>)> {
        let delivery: Self = serde_json::from_str(raw.strip_prefix('\u{feff}').unwrap_or(raw))
            .map_err(|_| ContentIndexError::InvalidTable)?;
        let documents = delivery
            .sources
            .unwrap_or_default()
            .into_iter()
            .map(|mut metadata| {
                let text = match metadata.remove("text") {
                    Some(Value::String(text)) => text,
                    Some(Value::Null) | None => String::new(),
                    Some(_) => return Err(ContentIndexError::InvalidTable),
                };
                Ok(DocumentToWrite { text, metadata })
            })
            .collect::<Result<_>>()?;
        Ok((delivery.values, documents))
    }
}

struct Package {
    path: PathBuf,
    archive: ResourceCredentialPackage,
    item_ids: BTreeSet<String>,
    published: Published,
    local_path: PathBuf,
    local: LocalState,
}

impl Package {
    fn revision(&self) -> u64 {
        self.archive.credential.credential_revision
    }

    fn root(&self) -> &Path {
        self.path
            .parent()
            .expect("registered credential has a parent")
    }

    fn require_item(&self, item_id: &str) -> Result<()> {
        if self.item_ids.contains(item_id) {
            Ok(())
        } else {
            Err(ContentIndexError::ItemUnavailable)
        }
    }

    fn pending(&self, item_id: &str) -> Option<&Pending> {
        let pending = self.local.pending.get(item_id)?;
        if self
            .published
            .rows
            .get(item_id)
            .is_some_and(|row| row.delivery == delivery_id(&pending.execution_ref))
        {
            // The portable commit survived a process interruption before local cleanup.
            return None;
        }
        Some(pending)
    }

    fn references(&self, item_id: &str) -> &[ContentSourceReference] {
        let Some(row) = self.published.rows.get(item_id) else {
            return &[];
        };
        if let Some(cached) = self
            .local
            .cache
            .get(item_id)
            .filter(|entry| entry.row_revision == row.revision)
        {
            &cached.references
        } else {
            &row.references
        }
    }

    fn view(&self, item_id: &str) -> ContentIndexView {
        let row = self.published.rows.get(item_id);
        let pending = self.pending(item_id);
        let slot = row
            .map(|record| record.slot)
            .or(pending.map(|candidate| candidate.slot));
        ContentIndexView {
            values: row.map(|record| record.values.clone()).unwrap_or_default(),
            references: self.references(item_id).to_vec(),
            candidate: pending.map(|pending| ContentIndexCandidate {
                execution_ref: pending.execution_ref.clone(),
                values: pending.values.clone(),
                references: pending.references.clone(),
                stale: pending.credential_revision != self.revision()
                    || pending.row_revision != row.map_or(0, |r| r.revision),
            }),
            credential_revision: self.revision(),
            source_directory: slot.map(slot_ref),
            published: row.is_some(),
        }
    }

    fn views(&self) -> BTreeMap<String, ContentIndexView> {
        self.item_ids
            .iter()
            .map(|item| (item.clone(), self.view(item)))
            .collect()
    }

    fn refresh_item(&mut self, item_id: &str) -> Result<bool> {
        let published = self.published.rows.get(item_id);
        // An externally replaced credential may leave a candidate bound to an older slot.
        let pending = self
            .pending(item_id)
            .filter(|pending| published.is_none_or(|row| row.slot == pending.slot));
        let Some(slot) = published
            .map(|row| row.slot)
            .or(pending.map(|row| row.slot))
        else {
            return Ok(false);
        };
        let known: BTreeMap<_, _> = self
            .references(item_id)
            .iter()
            .chain(pending.iter().flat_map(|row| &row.references))
            .filter_map(|reference| {
                reference
                    .kind
                    .as_deref()
                    .map(|kind| (reference.relative_ref.as_str(), kind))
            })
            .collect();
        // Loose files are the user's material for this item. The generated buckets
        // are private to their accepted or pending report until approval.
        let mut manual = BTreeMap::new();
        list_references(self.root(), &slot_ref(slot), &known, &mut manual)?;
        let scan_buckets = |buckets: &[u32],
                            mut references,
                            registered: &[ContentSourceReference]|
         -> Result<Vec<ContentSourceReference>> {
            for bucket in buckets {
                list_references(
                    self.root(),
                    &bucket_ref(slot, *bucket),
                    &known,
                    &mut references,
                )?;
            }
            shared_snapshots::retain_live(self.root(), registered, &mut references);
            Ok(references.into_values().collect())
        };
        let cache = if let Some(row) = published {
            Some(ReferenceCache {
                row_revision: row.revision,
                references: scan_buckets(&row.buckets, manual.clone(), &row.references)?,
            })
        } else {
            None
        };
        let draft = if let Some(row) = pending {
            let references = scan_buckets(row.bucket.as_slice(), manual, &row.references)?;
            (references != row.references).then_some(references)
        } else {
            None
        };
        let mut changed = false;
        if let Some(update) = cache.filter(|cache| self.local.cache.get(item_id) != Some(cache)) {
            self.local.cache.insert(item_id.to_owned(), update);
            changed = true;
        }
        if let Some(references) = draft
            && let Some(row) = self.local.pending.get_mut(item_id)
        {
            row.references = references;
            changed = true;
        }
        Ok(changed)
    }

    fn save_local(&self) -> Result<()> {
        let directory = self
            .local_path
            .parent()
            .ok_or(ContentIndexError::StorageUnavailable)?;
        fs::create_dir_all(directory).map_err(|_| ContentIndexError::StorageUnavailable)?;
        let tmp = write_temp(
            directory,
            &serde_json::to_vec(&self.local).map_err(|_| ContentIndexError::InvalidStore)?,
        )
        .map_err(|_| ContentIndexError::StorageUnavailable)?;
        tmp.persist(&self.local_path)
            .map_err(|_| ContentIndexError::StorageUnavailable)?;
        Ok(())
    }

    fn delivery_target(&self, id: &str) -> Option<&str> {
        self.local
            .handled
            .get(id)
            .map(String::as_str)
            .or_else(|| {
                self.published
                    .rows
                    .iter()
                    .find(|(_, row)| row.delivery == id)
                    .map(|(item, _)| item.as_str())
            })
            .or_else(|| {
                self.local
                    .pending
                    .iter()
                    .find(|(_, pending)| delivery_id(&pending.execution_ref) == id)
                    .map(|(item, _)| item.as_str())
            })
    }

    fn allocate_slot(&self) -> Result<u32> {
        let mut number = self
            .published
            .rows
            .values()
            .map(|row| row.slot)
            .chain(self.local.pending.values().map(|row| row.slot))
            .max()
            .unwrap_or(0);
        let head = ensure_directory(self.root(), &[RESOURCE_DATABASE_MANAGED_ROOT, SOURCES_DIR])?;
        loop {
            number = increment(number)?;
            // Directory creation itself is exclusive. Never adopt another item's slot or
            // an abandoned delivery by just finding a short name on disk.
            match fs::create_dir(head.join(number.to_string())) {
                Ok(()) => return Ok(number),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(ContentIndexError::StorageUnavailable),
            }
        }
    }

    fn snapshot_references(&self) -> BTreeSet<&str> {
        self.published
            .rows
            .values()
            .flat_map(|row| &row.references)
            .chain(self.local.pending.values().flat_map(|row| &row.references))
            .map(|reference| reference.relative_ref.as_str())
            .filter(|reference| shared_snapshots::is_reference(reference))
            .collect()
    }

    fn stage_pending(
        &mut self,
        item_id: &str,
        execution_ref: &str,
        mut values: Cells,
        documents: Vec<DocumentToWrite>,
    ) -> Result<()> {
        let credential_revision = self.revision();
        if let Some(previous) = self.local.pending.remove(item_id) {
            // Recover the previous accepted receipt after an interrupted cleanup.
            self.local
                .handled
                .insert(delivery_id(&previous.execution_ref), item_id.to_owned());
        }
        let (slot, row_revision, previous_bucket) = match self.published.rows.get(item_id) {
            Some(row) => (
                row.slot,
                row.revision,
                row.buckets.iter().copied().max().unwrap_or(0),
            ),
            None => (self.allocate_slot()?, 0, 0),
        };
        let (bucket, references) = shared_snapshots::write_delivery(
            self.root(),
            slot,
            previous_bucket,
            &mut values,
            documents,
            &self.snapshot_references(),
        )?;
        self.local.pending.insert(
            item_id.to_owned(),
            Pending {
                execution_ref: execution_ref.to_owned(),
                credential_revision,
                row_revision,
                slot,
                bucket,
                values,
                references,
            },
        );
        Ok(())
    }
}

pub struct ContentIndexStore {
    state_dir: PathBuf,
}

impl ContentIndexStore {
    /// The directory belongs to the calling resource owner (an isolated directory in tests).
    #[must_use]
    pub fn new(state_dir: PathBuf) -> Self {
        Self { state_dir }
    }

    pub fn load(
        &self,
        credential_path: &Path,
        resource_id: u64,
        item_id: &str,
    ) -> Result<ContentIndexView> {
        let package = self.read_package(credential_path, resource_id)?;
        package.require_item(item_id)?;
        Ok(package.view(item_id))
    }

    pub fn load_package(
        &self,
        credential_path: &Path,
        resource_id: u64,
    ) -> Result<BTreeMap<String, ContentIndexView>> {
        Ok(self.read_package(credential_path, resource_id)?.views())
    }

    pub fn refresh(
        &self,
        credential_path: &Path,
        resource_id: u64,
        item_id: &str,
    ) -> Result<ContentIndexView> {
        let _lock = lock(credential_path)?;
        let mut package = self.read_package(credential_path, resource_id)?;
        package.require_item(item_id)?;
        if package.refresh_item(item_id)? {
            package.save_local()?;
        }
        Ok(package.view(item_id))
    }

    pub fn refresh_package(
        &self,
        credential_path: &Path,
        resource_id: u64,
    ) -> Result<BTreeMap<String, ContentIndexView>> {
        let _lock = lock(credential_path)?;
        let mut package = self.read_package(credential_path, resource_id)?;
        let mut changed = false;
        for item in package.item_ids.clone() {
            changed |= package.refresh_item(&item)?;
        }
        if changed {
            package.save_local()?;
        }
        Ok(package.views())
    }

    /// Called only after the host verifies the terminal report against the original Task.
    /// Durable success here allows the caller to ACK; a later redelivery cannot recreate a file.
    pub fn receive(
        &self,
        credential_path: &Path,
        resource_id: u64,
        item_id: &str,
        expected_credential_revision: u64,
        execution_ref: &str,
        raw: &str,
    ) -> Result<ContentIndexView> {
        if execution_ref.is_empty() {
            return Err(ContentIndexError::InvalidTable);
        }
        let _lock = lock(credential_path)?;
        let mut package = self.read_package(credential_path, resource_id)?;
        package.require_item(item_id)?;
        let id = delivery_id(execution_ref);
        if let Some(target) = package.delivery_target(&id) {
            return if target == item_id {
                Ok(package.view(item_id))
            } else {
                Err(ContentIndexError::CandidateChanged)
            };
        }
        if expected_credential_revision != package.revision() {
            return Err(ContentIndexError::CredentialChanged);
        }
        if package.pending(item_id).is_some() {
            return Err(ContentIndexError::PendingCandidate);
        }
        let (values, documents) = Delivery::decode(raw)?;
        package.stage_pending(item_id, execution_ref, values, documents)?;
        package.save_local()?;
        Ok(package.view(item_id))
    }

    pub fn approve(
        &self,
        credential_path: &Path,
        resource_id: u64,
        item_id: &str,
        execution_ref: &str,
        edits: Option<Cells>,
        now_unix_ms: u64,
    ) -> Result<ContentIndexView> {
        let _lock = lock(credential_path)?;
        let mut package = self.read_package(credential_path, resource_id)?;
        package.require_item(item_id)?;
        let id = delivery_id(execution_ref);
        let previous = package.published.rows.get(item_id);
        if previous.is_some_and(|row| row.delivery == id) {
            return Ok(package.view(item_id));
        }
        let pending = package
            .pending(item_id)
            .filter(|pending| pending.execution_ref == execution_ref)
            .ok_or(ContentIndexError::CandidateChanged)?;
        if pending.credential_revision != package.revision()
            || pending.row_revision != previous.map_or(0, |row| row.revision)
        {
            return Err(ContentIndexError::CredentialChanged);
        }
        let mut values = previous.map(|row| row.values.clone()).unwrap_or_default();
        values.extend(pending.values.clone());
        let edited_sources = edits
            .as_ref()
            .is_some_and(shared_snapshots::replaces_archives);
        values.extend(edits.unwrap_or_default());
        let mut buckets = previous.map(|row| row.buckets.clone()).unwrap_or_default();
        buckets.extend(pending.bucket);
        let mut seen = BTreeSet::new();
        let references = package
            .references(item_id)
            .iter()
            .filter(|reference| {
                shared_snapshots::keep_approved(
                    reference,
                    edited_sources || shared_snapshots::replaces_archives(&pending.values),
                )
            })
            .chain(
                pending
                    .references
                    .iter()
                    .filter(|reference| shared_snapshots::keep_approved(reference, edited_sources)),
            )
            .filter(|reference| seen.insert(reference.relative_ref.as_str()))
            .cloned()
            .collect();
        let revision = pending
            .row_revision
            .checked_add(1)
            .ok_or(ContentIndexError::CredentialCapacity)?;
        package.published.rows.insert(
            item_id.to_owned(),
            PublishedRow {
                revision,
                slot: pending.slot,
                delivery: id.clone(),
                published_at_unix_ms: now_unix_ms,
                values,
                buckets,
                references,
            },
        );
        write_published(&mut package.archive, &package.published)?;
        begin_replace_package(&package.path, &package.archive)
            .map_err(|error| match error.kind() {
                ResourceCredentialErrorKind::InvalidPackage
                | ResourceCredentialErrorKind::ArchiveTooLarge => {
                    ContentIndexError::CredentialCapacity
                }
                _ => ContentIndexError::StorageUnavailable,
            })?
            .finalize();
        // The new reference snapshot is now portable. A stale local refresh
        // projection is ignored by its row revision even if cleanup is interrupted.
        package.local.pending.remove(item_id);
        package.local.cache.remove(item_id);
        package.local.handled.insert(id, item_id.to_owned());
        package.save_local()?;
        Ok(package.view(item_id))
    }

    pub fn discard(
        &self,
        credential_path: &Path,
        resource_id: u64,
        item_id: &str,
        execution_ref: &str,
    ) -> Result<ContentIndexView> {
        let _lock = lock(credential_path)?;
        let mut package = self.read_package(credential_path, resource_id)?;
        package.require_item(item_id)?;
        let id = delivery_id(execution_ref);
        if package
            .local
            .handled
            .get(&id)
            .is_some_and(|item| item == item_id)
            && package.pending(item_id).is_none()
        {
            return Ok(package.view(item_id));
        }
        if !package
            .pending(item_id)
            .is_some_and(|pending| pending.execution_ref == execution_ref)
        {
            return Err(ContentIndexError::CandidateChanged);
        }
        package.local.pending.remove(item_id);
        package.local.handled.insert(id, item_id.to_owned());
        package.save_local()?;
        Ok(package.view(item_id))
    }

    pub fn open(
        &self,
        credential_path: &Path,
        resource_id: u64,
        item_id: &str,
        relative_ref: &str,
    ) -> Result<ContentSourceDocument> {
        let package = self.read_package(credential_path, resource_id)?;
        package.require_item(item_id)?;
        let approved = package.published.rows.get(item_id).is_some_and(|row| {
            (reference_in_scope(relative_ref, row.slot, &row.buckets)
                || shared_snapshots::is_reference(relative_ref))
                && package
                    .references(item_id)
                    .iter()
                    .any(|reference| reference.relative_ref == relative_ref)
        });
        let candidate = package.pending(item_id).is_some_and(|candidate| {
            let buckets: Vec<_> = candidate.bucket.into_iter().collect();
            (reference_in_scope(relative_ref, candidate.slot, &buckets)
                || shared_snapshots::is_reference(relative_ref))
                && candidate
                    .references
                    .iter()
                    .any(|reference| reference.relative_ref == relative_ref)
        });
        if !(approved || candidate) {
            return Err(ContentIndexError::MaterialUnavailable);
        }
        read_document(package.root(), relative_ref)
    }

    fn read_package(&self, credential_path: &Path, resource_id: u64) -> Result<Package> {
        if resource_id == 0
            || !credential_path.is_absolute()
            || !credential_path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ycr"))
        {
            return Err(ContentIndexError::CredentialUnavailable);
        }
        let original = fs::symlink_metadata(credential_path)
            .map_err(|_| ContentIndexError::CredentialUnavailable)?;
        if !original.is_file() || metadata_is_link_like(&original) {
            return Err(ContentIndexError::CredentialUnavailable);
        }
        let path = fs::canonicalize(credential_path)
            .map_err(|_| ContentIndexError::CredentialUnavailable)?;
        let root = path
            .parent()
            .ok_or(ContentIndexError::CredentialUnavailable)?;
        let archive = read_package(&path).map_err(|_| ContentIndexError::CredentialUnavailable)?;
        if archive.credential.resource_id != resource_id {
            return Err(ContentIndexError::CredentialChanged);
        }
        let document =
            read_existing_index_document(&archive).map_err(|_| ContentIndexError::InvalidStore)?;
        let item_ids = if let Some(document) = document {
            if !index_document_matches_credential(
                &document,
                &archive,
                &package_name_for_directory(root),
            ) {
                return Err(ContentIndexError::InvalidStore);
            }
            document
                .items
                .into_iter()
                .map(|item| item.item_id)
                .collect()
        } else {
            BTreeSet::new()
        };
        let key = sha256_hex(
            &[
                canonical_lock_identity(&path).as_slice(),
                &resource_id.to_le_bytes(),
            ]
            .concat(),
        );
        let local_path = self.state_dir.join(format!("{key}.json"));
        let local = read_local(&local_path)?;
        let published = read_published(&archive)?;
        Ok(Package {
            path,
            archive,
            item_ids,
            published,
            local_path,
            local,
        })
    }
}

fn lock(credential_path: &Path) -> Result<CredentialFileLock> {
    CredentialFileLock::acquire(credential_path)
        .map_err(|_| ContentIndexError::CredentialUnavailable)
}

fn delivery_id(execution_ref: &str) -> String {
    sha256_hex(execution_ref.as_bytes())
}

fn increment(value: u32) -> Result<u32> {
    value
        .checked_add(1)
        .ok_or(ContentIndexError::StorageUnavailable)
}

fn slot_ref(slot: u32) -> String {
    format!("{RESOURCE_DATABASE_MANAGED_ROOT}/{SOURCES_DIR}/{slot}")
}

fn bucket_ref(slot: u32, bucket: u32) -> String {
    format!("{}/.r{bucket}", slot_ref(slot))
}

fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with([' ', '.'])
        && !name.contains(['/', '\\', ':', '\0'])
        && Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("txt"))
}

fn reference_in_scope(relative_ref: &str, slot: u32, buckets: &[u32]) -> bool {
    let Some((directory, file)) = relative_ref.rsplit_once('/') else {
        return false;
    };
    valid_filename(file)
        && (directory == slot_ref(slot)
            || buckets
                .iter()
                .any(|bucket| directory == bucket_ref(slot, *bucket)))
}

fn existing_directory(parent: &Path, name: &str) -> Result<Option<PathBuf>> {
    let path = parent.join(name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_dir() && !metadata_is_link_like(&metadata) => {
            let canonical =
                fs::canonicalize(&path).map_err(|_| ContentIndexError::MaterialUnavailable)?;
            if canonical.parent() != Some(parent) {
                return Err(ContentIndexError::MaterialUnavailable);
            }
            Ok(Some(canonical))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(ContentIndexError::MaterialUnavailable),
    }
}

fn ensure_directory(root: &Path, segments: &[&str]) -> Result<PathBuf> {
    let mut directory = root.to_path_buf();
    for name in segments {
        match fs::create_dir(directory.join(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(ContentIndexError::StorageUnavailable),
        }
        directory =
            existing_directory(&directory, name)?.ok_or(ContentIndexError::StorageUnavailable)?;
    }
    Ok(directory)
}

fn search_directory(root: &Path, relative: &str) -> Result<Option<PathBuf>> {
    let mut directory = root.to_path_buf();
    for segment in relative.split('/') {
        let Some(next) = existing_directory(&directory, segment)? else {
            return Ok(None);
        };
        directory = next;
    }
    Ok(Some(directory))
}

fn write_temp(directory: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let mut temp = tempfile::Builder::new()
        .prefix(".i")
        .rand_bytes(6)
        .tempfile_in(directory)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    Ok(temp)
}

fn write_document_file(directory: &Path, name: &str, data: &[u8]) -> Result<()> {
    write_temp(directory, data)
        .map_err(|_| ContentIndexError::StorageUnavailable)?
        .persist_noclobber(directory.join(name))
        .map_err(|_| ContentIndexError::StorageUnavailable)?;
    Ok(())
}

fn metadata_name(file_name: &str) -> String {
    format!(".{file_name}.json")
}

fn write_delivery_files(
    root: &Path,
    slot: u32,
    previous_bucket: u32,
    docs: Vec<DocumentToWrite>,
) -> Result<(Option<u32>, Vec<ContentSourceReference>)> {
    let directory = ensure_directory(
        root,
        &[
            RESOURCE_DATABASE_MANAGED_ROOT,
            SOURCES_DIR,
            &slot.to_string(),
        ],
    )?;
    if docs.is_empty() {
        return Ok((None, Vec::new()));
    }
    let mut bucket = increment(previous_bucket)?;
    let path = loop {
        let name = format!(".r{bucket}");
        match fs::create_dir(directory.join(&name)) {
            Ok(()) => {
                break existing_directory(&directory, &name)?
                    .ok_or(ContentIndexError::StorageUnavailable)?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                bucket = increment(bucket)?
            }
            Err(_) => return Err(ContentIndexError::StorageUnavailable),
        }
    };
    let mut references = Vec::with_capacity(docs.len());
    let prefix = bucket_ref(slot, bucket);
    for (index, doc) in docs.into_iter().enumerate() {
        let file = format!("{}.md", index + 1);
        write_document_file(&path, &file, doc.text.as_bytes())?;
        let metadata_bytes =
            serde_json::to_vec(&doc.metadata).map_err(|_| ContentIndexError::InvalidTable)?;
        write_document_file(&path, &metadata_name(&file), &metadata_bytes)?;
        references.push(ContentSourceReference {
            relative_ref: format!("{prefix}/{file}"),
            source_fragment: None,
            kind: doc
                .metadata
                .get("kind")
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    }
    // Only the exact slot and a registered bucket are enumerable. If a write or its
    // receipt was interrupted, these files can be inspected manually but not auto-imported.
    Ok((Some(bucket), references))
}

fn list_references(
    root: &Path,
    reference: &str,
    known: &BTreeMap<&str, &str>,
    out: &mut BTreeMap<String, ContentSourceReference>,
) -> Result<()> {
    let Some(directory) = search_directory(root, reference)? else {
        return Ok(());
    };
    for entry in fs::read_dir(directory).map_err(|_| ContentIndexError::MaterialUnavailable)? {
        let entry = entry.map_err(|_| ContentIndexError::MaterialUnavailable)?;
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| valid_filename(name)) else {
            continue;
        };
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err(ContentIndexError::MaterialUnavailable),
        };
        if !metadata.is_file() || metadata_is_link_like(&metadata) {
            continue;
        }
        let relative_ref = format!("{reference}/{name}");
        let kind = known
            .get(relative_ref.as_str())
            .map(|kind| (*kind).to_owned());
        out.insert(
            relative_ref.clone(),
            ContentSourceReference {
                relative_ref,
                kind,
                source_fragment: None,
            },
        );
    }
    Ok(())
}

fn read_written_file(directory: &Path, name: &str) -> Result<Option<String>> {
    let path = directory.join(name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() && !metadata_is_link_like(&metadata) => {
            let path =
                fs::canonicalize(path).map_err(|_| ContentIndexError::MaterialUnavailable)?;
            if path.parent() != Some(directory) {
                return Err(ContentIndexError::MaterialUnavailable);
            }
            fs::read_to_string(path)
                .map(Some)
                .map_err(|_| ContentIndexError::MaterialUnavailable)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(ContentIndexError::MaterialUnavailable),
    }
}

fn read_document(root: &Path, relative_ref: &str) -> Result<ContentSourceDocument> {
    let (parent, name) = relative_ref
        .rsplit_once('/')
        .ok_or(ContentIndexError::MaterialUnavailable)?;
    let directory =
        search_directory(root, parent)?.ok_or(ContentIndexError::MaterialUnavailable)?;
    let text =
        read_written_file(&directory, name)?.ok_or(ContentIndexError::MaterialUnavailable)?;
    let metadata = match read_written_file(&directory, &metadata_name(name))? {
        Some(metadata) => {
            serde_json::from_str(&metadata).map_err(|_| ContentIndexError::MaterialUnavailable)?
        }
        None => BTreeMap::new(),
    };
    Ok(ContentSourceDocument {
        relative_ref: relative_ref.to_owned(),
        text,
        metadata,
    })
}

fn read_local(path: &Path) -> Result<LocalState> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata_is_link_like(&metadata) => {
            let file = File::open(path).map_err(|_| ContentIndexError::StorageUnavailable)?;
            serde_json::from_reader(file).map_err(|_| ContentIndexError::InvalidStore)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(LocalState::default()),
        _ => Err(ContentIndexError::StorageUnavailable),
    }
}

fn read_published(package: &ResourceCredentialPackage) -> Result<Published> {
    match (
        package.credential.extensions.get(EXTENSION),
        package.extension_metadata.get(EXTENSION),
    ) {
        (None, None) => Ok(Published::default()),
        (Some(declaration), Some(bytes))
            if declaration.metadata_ref == EXTENSION_REF
                && declaration.schema_ref.as_deref() == Some(EXTENSION)
                && declaration.size_bytes == bytes.len() as u64 =>
        {
            let published: Published =
                serde_json::from_slice(bytes).map_err(|_| ContentIndexError::InvalidStore)?;
            if published.schema_version != SCHEMA_VERSION {
                return Err(ContentIndexError::InvalidStore);
            }
            let mut slots = BTreeSet::new();
            if published
                .rows
                .values()
                .any(|row| row.revision == 0 || row.slot == 0 || !slots.insert(row.slot))
            {
                return Err(ContentIndexError::InvalidStore);
            }
            Ok(published)
        }
        _ => Err(ContentIndexError::InvalidStore),
    }
}

fn write_published(package: &mut ResourceCredentialPackage, published: &Published) -> Result<()> {
    let bytes = serde_json::to_vec(published).map_err(|_| ContentIndexError::InvalidStore)?;
    if bytes.len() as u64 > RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES {
        return Err(ContentIndexError::CredentialCapacity);
    }
    package.credential.extensions.insert(
        EXTENSION.into(),
        ResourceExtensionDeclaration {
            metadata_ref: EXTENSION_REF.into(),
            schema_ref: Some(EXTENSION.into()),
            size_bytes: bytes.len() as u64,
        },
    );
    package.extension_metadata.insert(EXTENSION.into(), bytes);
    Ok(())
}

#[cfg(test)]
mod tests;
