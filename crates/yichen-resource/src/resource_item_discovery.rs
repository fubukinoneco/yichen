//! Bounded, deterministic resource-item candidate discovery.
//!
//! This stage reads directory shape and file-system metadata only. It never
//! opens resource content and deliberately produces candidates rather than
//! final semantic boundaries.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceBoundaryKind, ResourceManagerFactCompleteness, ResourceManagerItemScriptFacts,
    ResourceManagerItemSummary, ResourceManagerResourceInfo, ResourceManagerResourceItem,
    ResourceManagerSourceRef,
};

use crate::lightweight_technical_facts::{ResourceSourceDisposition, resource_source_disposition};

pub const RESOURCE_ITEM_DISCOVERY_MAX_ITEMS: usize = 32;
/// Changes only when the stable resource namespace or mechanical boundary
/// inputs used for identity change. File membership and mutable metadata are
/// deliberately excluded.
pub const RESOURCE_ITEM_IDENTITY_BASIS_VERSION: u16 = 2;
const RESOURCE_ITEM_DISCOVERY_MAX_ENTRIES: usize = 4_096;
const RESOURCE_ITEM_DISCOVERY_MAX_DEPTH: usize = 16;
const RESOURCE_ITEM_DISCOVERY_CONTROL_INTERVAL: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceItemDiscoveryErrorKind {
    InvalidRequest,
    SourceUnavailable,
    ProjectionInvalid,
    EntryLimitExceeded,
    DepthLimitExceeded,
    Interrupted,
}

#[derive(Debug)]
pub struct ResourceItemDiscoveryError {
    kind: ResourceItemDiscoveryErrorKind,
}

/// One bounded mechanical inspection and the fingerprint derived from that
/// exact, complete inspection. Sources outside the entry or depth bounds return
/// an error rather than a prefix fingerprint. The fingerprint covers every
/// source file's relative path, byte length, and modification time without
/// reading file contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceItemDiscoveryProjection {
    pub resource: ResourceManagerResourceInfo,
    pub source_fingerprint: String,
}

impl ResourceItemDiscoveryError {
    #[must_use]
    pub const fn kind(&self) -> ResourceItemDiscoveryErrorKind {
        self.kind
    }
}

impl fmt::Display for ResourceItemDiscoveryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "resource item discovery error: {:?}", self.kind)
    }
}

impl std::error::Error for ResourceItemDiscoveryError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MechanicalFamily {
    Audio,
    Document,
    Image,
    Software,
    Video,
    Other,
}

impl MechanicalFamily {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Document => "document",
            Self::Image => "image",
            Self::Software => "software",
            Self::Video => "video",
            Self::Other => "other",
        }
    }
}

#[derive(Default)]
struct CandidateBucket {
    relative_refs: Vec<String>,
    total_size_bytes: u64,
    modified_at_unix_ms: Option<u64>,
    extensions: BTreeSet<String>,
    families: BTreeSet<MechanicalFamily>,
}

/// Rebuilds bounded mechanical candidates and reconciles them with the prior
/// projection. A stable boundary keeps its item identity and semantic state;
/// source membership and script facts always reflect the latest inspection.
///
/// Staged executors must call [`prepare_resource_item_rediscovery_input`]
/// first. Embedded index-stage and artifact projections are bound to the old
/// item set and are not valid input to a fresh mechanical projection.
pub fn discover_resource_item_candidates(
    resource: &ResourceManagerResourceInfo,
    inspected_at_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ResourceItemDiscoveryError> {
    discover_resource_item_candidates_with_fingerprint(resource, inspected_at_unix_ms)
        .map(|projection| projection.resource)
}

/// Creates the transient input used by a fresh mechanical rediscovery.
///
/// The source record is never mutated or persisted here. Prior items remain so
/// stable mechanical boundaries can retain their LLM semantics, while the
/// projections whose integrity is bound to the complete old item set are
/// removed before candidate replacement and final validation.
pub fn prepare_resource_item_rediscovery_input(
    source: &ResourceManagerResourceInfo,
) -> Result<ResourceManagerResourceInfo, ResourceItemDiscoveryError> {
    source
        .validate()
        .map_err(|_| discovery_error(ResourceItemDiscoveryErrorKind::InvalidRequest))?;
    let mut transient = source.clone();
    transient.artifact_refs.clear();
    transient.orphaned_artifacts.clear();
    transient.index_document_revision = None;
    transient.index_stage = Default::default();
    transient
        .validate()
        .map_err(|_| discovery_error(ResourceItemDiscoveryErrorKind::ProjectionInvalid))?;
    Ok(transient)
}

/// Rebuilds candidates and derives a source fence from the same bounded walk.
/// Keeping both results together prevents the executor and commit path from
/// accidentally applying different notions of the indexed source.
pub fn discover_resource_item_candidates_with_fingerprint(
    resource: &ResourceManagerResourceInfo,
    inspected_at_unix_ms: u64,
) -> Result<ResourceItemDiscoveryProjection, ResourceItemDiscoveryError> {
    discover_resource_item_candidates_with_fingerprint_controlled(
        resource,
        inspected_at_unix_ms,
        || true,
    )
}

/// Rebuilds candidates while periodically yielding to a caller-owned control
/// check. Returning `false` stops the walk before any partial projection or
/// fingerprint can escape.
pub fn discover_resource_item_candidates_with_fingerprint_controlled(
    resource: &ResourceManagerResourceInfo,
    inspected_at_unix_ms: u64,
    should_continue: impl FnMut() -> bool,
) -> Result<ResourceItemDiscoveryProjection, ResourceItemDiscoveryError> {
    discover_resource_item_candidates_with_limits(
        resource,
        inspected_at_unix_ms,
        DiscoveryLimits {
            max_entries: RESOURCE_ITEM_DISCOVERY_MAX_ENTRIES,
            max_depth: RESOURCE_ITEM_DISCOVERY_MAX_DEPTH,
        },
        should_continue,
    )
}

#[derive(Clone, Copy)]
struct DiscoveryLimits {
    max_entries: usize,
    max_depth: usize,
}

fn discover_resource_item_candidates_with_limits(
    resource: &ResourceManagerResourceInfo,
    inspected_at_unix_ms: u64,
    limits: DiscoveryLimits,
    mut should_continue: impl FnMut() -> bool,
) -> Result<ResourceItemDiscoveryProjection, ResourceItemDiscoveryError> {
    if resource.validate().is_err() || inspected_at_unix_ms == 0 {
        return Err(discovery_error(
            ResourceItemDiscoveryErrorKind::InvalidRequest,
        ));
    }
    if !should_continue() {
        return Err(discovery_error(ResourceItemDiscoveryErrorKind::Interrupted));
    }
    let root = Path::new(&resource.absolute_folder_path)
        .canonicalize()
        .map_err(|_| discovery_error(ResourceItemDiscoveryErrorKind::SourceUnavailable))?;
    if !root.is_dir() {
        return Err(discovery_error(
            ResourceItemDiscoveryErrorKind::SourceUnavailable,
        ));
    }
    let credential_path = Path::new(&resource.credential_absolute_path)
        .canonicalize()
        .ok();
    let mut buckets = BTreeMap::<String, CandidateBucket>::new();
    let mut stack = vec![(root.clone(), 0_usize)];
    let mut visited = 0_usize;
    let mut discovered_files = 0_u64;
    let mut source_digest = Sha256::new();
    source_digest.update(b"yichen.resource_item_mechanical_source\0");
    source_digest.update(1_u16.to_be_bytes());
    source_digest.update(resource.resource_id.to_be_bytes());

    while let Some((directory, depth)) = stack.pop() {
        if !should_continue() {
            return Err(discovery_error(ResourceItemDiscoveryErrorKind::Interrupted));
        }
        let remaining = limits.max_entries.saturating_sub(visited);
        let mut entries = Vec::with_capacity(remaining.saturating_add(1).min(256));
        for (index, entry) in fs::read_dir(&directory)
            .map_err(|_| discovery_error(ResourceItemDiscoveryErrorKind::SourceUnavailable))?
            .take(remaining.saturating_add(1))
            .enumerate()
        {
            if index > 0
                && index % RESOURCE_ITEM_DISCOVERY_CONTROL_INTERVAL == 0
                && !should_continue()
            {
                return Err(discovery_error(ResourceItemDiscoveryErrorKind::Interrupted));
            }
            entries.push(
                entry.map_err(|_| {
                    discovery_error(ResourceItemDiscoveryErrorKind::SourceUnavailable)
                })?,
            );
        }
        if entries.len() > remaining {
            return Err(discovery_error(
                ResourceItemDiscoveryErrorKind::EntryLimitExceeded,
            ));
        }
        entries.sort_by_key(fs::DirEntry::file_name);
        let mut child_directories = Vec::new();
        for (index, entry) in entries.into_iter().enumerate() {
            if index > 0
                && index % RESOURCE_ITEM_DISCOVERY_CONTROL_INTERVAL == 0
                && !should_continue()
            {
                return Err(discovery_error(ResourceItemDiscoveryErrorKind::Interrupted));
            }
            visited = visited.saturating_add(1);
            let file_type = entry
                .file_type()
                .map_err(|_| discovery_error(ResourceItemDiscoveryErrorKind::SourceUnavailable))?;
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                if depth == 0
                    && entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name == crate::RESOURCE_DATABASE_MANAGED_ROOT)
                {
                    continue;
                }
                if depth < limits.max_depth {
                    child_directories.push(path);
                } else {
                    return Err(discovery_error(
                        ResourceItemDiscoveryErrorKind::DepthLimitExceeded,
                    ));
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let canonical = path
                .canonicalize()
                .map_err(|_| discovery_error(ResourceItemDiscoveryErrorKind::SourceUnavailable))?;
            if !canonical.starts_with(&root)
                || credential_path
                    .as_ref()
                    .is_some_and(|value| value == &canonical)
            {
                continue;
            }
            let relative = canonical
                .strip_prefix(&root)
                .map_err(|_| discovery_error(ResourceItemDiscoveryErrorKind::SourceUnavailable))?;
            let relative_ref = portable_relative_ref(relative)?;
            let extension = normalized_extension(relative);
            let metadata = fs::metadata(&canonical)
                .map_err(|_| discovery_error(ResourceItemDiscoveryErrorKind::SourceUnavailable))?;
            let modified_at_unix_ms = metadata.modified().ok().and_then(system_time_ms);
            discovered_files = discovered_files.saturating_add(1);
            source_digest.update((relative_ref.len() as u64).to_be_bytes());
            source_digest.update(relative_ref.as_bytes());
            source_digest.update(metadata.len().to_be_bytes());
            source_digest.update([u8::from(modified_at_unix_ms.is_some())]);
            source_digest.update(modified_at_unix_ms.unwrap_or_default().to_be_bytes());
            if resource_source_disposition(relative)
                == ResourceSourceDisposition::AuxiliarySystemFile
            {
                continue;
            }
            let family = mechanical_family(extension.as_deref());
            let key = candidate_bucket_key(relative, family);
            let bucket = buckets.entry(key).or_default();
            bucket.relative_refs.push(relative_ref);
            bucket.total_size_bytes = bucket.total_size_bytes.saturating_add(metadata.len());
            bucket.modified_at_unix_ms =
                max_optional_time(bucket.modified_at_unix_ms, modified_at_unix_ms);
            bucket
                .extensions
                .insert(extension.unwrap_or_else(|| "none".to_owned()));
            bucket.families.insert(family);
        }
        child_directories.reverse();
        stack.extend(child_directories.into_iter().map(|path| (path, depth + 1)));
    }

    let buckets = coalesce_candidate_buckets(buckets);
    let existing_by_boundary = existing_items_by_boundary(resource);
    let mut items = buckets
        .into_iter()
        .filter(|(_, bucket)| !bucket.relative_refs.is_empty())
        .map(|(bucket_key, mut bucket)| {
            bucket.relative_refs.sort();
            let item_id = candidate_id(resource.resource_id, &bucket_key);
            let formats_truncated = bucket.extensions.len() > 64;
            let detected_formats = bucket.extensions.into_iter().take(64).collect::<Vec<_>>();
            let source_refs = bucket
                .relative_refs
                .into_iter()
                .map(|relative_ref| ResourceManagerSourceRef {
                    relative_ref,
                    role: "candidate_source".to_owned(),
                })
                .collect::<Vec<_>>();
            let source_labels = source_refs
                .iter()
                .filter_map(|source| {
                    Path::new(&source.relative_ref)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned)
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(64)
                .collect::<Vec<_>>();
            let containing_groups = source_refs
                .iter()
                .filter_map(|source| {
                    let mut components = Path::new(&source.relative_ref).components();
                    let first = components.next()?;
                    components.next()?;
                    match first {
                        Component::Normal(value) => value.to_str().map(str::to_owned),
                        _ => None,
                    }
                })
                .collect::<BTreeSet<_>>();
            let containing_group = (containing_groups.len() == 1)
                .then(|| containing_groups.into_iter().next())
                .flatten();
            let boundary_kind = if containing_group.is_some() {
                ResourceBoundaryKind::Directory
            } else if source_refs.len() > 1 {
                ResourceBoundaryKind::MultipleEntries
            } else {
                ResourceBoundaryKind::SingleFile
            };
            let existing_item = resource
                .items
                .iter()
                .find(|item| item.item_id == item_id)
                .or_else(|| existing_by_boundary.get(&bucket_key).copied().flatten());
            let llm_semantics = existing_item
                .map(|item| item.llm_semantics.clone())
                .unwrap_or_default();
            let indexing_note = existing_item
                .map(|item| item.indexing_note.clone())
                .unwrap_or_default();
            ResourceManagerResourceItem {
                item_id,
                source_labels,
                boundary_kind: Some(boundary_kind),
                containing_group,
                indexing_note,
                source_refs,
                script_facts: ResourceManagerItemScriptFacts {
                    total_size_bytes: bucket.total_size_bytes,
                    modified_at_unix_ms: bucket.modified_at_unix_ms,
                    inspected_at_unix_ms,
                    detected_formats,
                    facets: Vec::new(),
                    completeness: if formats_truncated {
                        ResourceManagerFactCompleteness::Partial
                    } else {
                        ResourceManagerFactCompleteness::Complete
                    },
                    lightweight_technical: None,
                },
                llm_semantics,
                knowledge_indexed: false,
                information_indexed: false,
            }
        })
        .collect::<Vec<_>>();
    items.sort_by(|left, right| left.item_id.cmp(&right.item_id));

    // An empty directory still represents one explicit package-level item. It
    // is a truthful fallback, not a semantic claim about mixed content.
    if items.is_empty() {
        items.push(ResourceManagerResourceItem {
            item_id: candidate_id(resource.resource_id, "empty-package"),
            source_labels: vec![
                resource
                    .script_facts
                    .primary_entry_ref
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(".")
                    .to_owned(),
            ],
            boundary_kind: Some(ResourceBoundaryKind::Directory),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: resource.script_facts.primary_entry_ref.clone(),
                role: "package_root".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: resource.total_size_bytes.unwrap_or(0),
                modified_at_unix_ms: resource.script_facts.folder_modified_at_unix_ms,
                inspected_at_unix_ms,
                detected_formats: vec!["empty_or_unresolved_package".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Partial,
                lightweight_technical: None,
            },
            llm_semantics: existing_by_boundary
                .get("empty-package")
                .copied()
                .flatten()
                .map(|item| item.llm_semantics.clone())
                .unwrap_or_default(),
            knowledge_indexed: false,
            information_indexed: false,
        });
    }

    let mut next = resource.clone();
    next.item_count = u64::try_from(items.len())
        .map_err(|_| discovery_error(ResourceItemDiscoveryErrorKind::ProjectionInvalid))?;
    next.items = items;
    next.item_summary = next
        .items
        .iter()
        .filter_map(|item| {
            item.llm_semantics
                .name
                .as_ref()
                .map(|name| ResourceManagerItemSummary {
                    item_id: item.item_id.clone(),
                    name: name.clone(),
                    category: item.llm_semantics.category.clone(),
                })
        })
        .collect();
    next.validate()
        .map_err(|_| discovery_error(ResourceItemDiscoveryErrorKind::ProjectionInvalid))?;
    source_digest.update(discovered_files.to_be_bytes());
    // Version 1 fingerprints ended with this completeness byte. A successful
    // v2 walk is always complete, so retaining zero preserves existing fences
    // for sources that were already within both limits.
    source_digest.update([0]);
    Ok(ResourceItemDiscoveryProjection {
        resource: next,
        source_fingerprint: format!("{:x}", source_digest.finalize()),
    })
}

fn candidate_bucket_key(relative: &Path, family: MechanicalFamily) -> String {
    let components = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => value.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>();
    if components.len() > 1 {
        // A top-level folder is a package grouping hint, not a semantic item
        // boundary. Split its mechanically distinct families so a game,
        // soundtrack, art book, and video extras cannot be forced through one
        // domain pipeline merely because they share a directory.
        format!(
            "directory:{}:family:{}",
            components[0].to_ascii_lowercase(),
            family.as_str()
        )
    } else {
        format!("root:{}", family.as_str())
    }
}

fn coalesce_candidate_buckets(
    buckets: BTreeMap<String, CandidateBucket>,
) -> Vec<(String, CandidateBucket)> {
    if buckets.len() <= RESOURCE_ITEM_DISCOVERY_MAX_ITEMS {
        return buckets.into_iter().collect();
    }
    let keep = RESOURCE_ITEM_DISCOVERY_MAX_ITEMS.saturating_sub(1);
    let mut retained = Vec::with_capacity(RESOURCE_ITEM_DISCOVERY_MAX_ITEMS);
    let mut remainder = CandidateBucket::default();
    for (index, pair) in buckets.into_iter().enumerate() {
        if index < keep {
            retained.push(pair);
        } else {
            merge_bucket(&mut remainder, pair.1);
        }
    }
    retained.push(("overflow:remaining".to_owned(), remainder));
    retained
}

fn merge_bucket(target: &mut CandidateBucket, source: CandidateBucket) {
    target.relative_refs.extend(source.relative_refs);
    target.total_size_bytes = target
        .total_size_bytes
        .saturating_add(source.total_size_bytes);
    target.modified_at_unix_ms =
        max_optional_time(target.modified_at_unix_ms, source.modified_at_unix_ms);
    target.extensions.extend(source.extensions);
    target.families.extend(source.families);
}

fn candidate_id(resource_id: u64, bucket_key: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"yichen.resource_item_identity\0");
    digest.update(RESOURCE_ITEM_IDENTITY_BASIS_VERSION.to_be_bytes());
    digest.update(b"\0");
    digest.update(resource_id.to_be_bytes());
    digest.update(b"\0");
    digest.update(bucket_key.as_bytes());
    let encoded = format!("{:x}", digest.finalize());
    format!("resource-item-{}", &encoded[..24])
}

fn existing_items_by_boundary(
    resource: &ResourceManagerResourceInfo,
) -> BTreeMap<String, Option<&ResourceManagerResourceItem>> {
    let mut items = BTreeMap::new();
    for item in &resource.items {
        let Some(boundary_key) = existing_item_boundary_key(item) else {
            continue;
        };
        items
            .entry(boundary_key)
            .and_modify(|existing| *existing = None)
            .or_insert(Some(item));
    }
    items
}

fn existing_item_boundary_key(item: &ResourceManagerResourceItem) -> Option<String> {
    if item.source_refs.len() == 1
        && item.source_refs[0].role == "package_root"
        && item.source_refs[0].relative_ref == "."
    {
        return Some("empty-package".to_owned());
    }
    let keys = item
        .source_refs
        .iter()
        .filter(|source| source.role == "candidate_source")
        .map(|source| {
            let relative = Path::new(&source.relative_ref);
            candidate_bucket_key(
                relative,
                mechanical_family(normalized_extension(relative).as_deref()),
            )
        })
        .collect::<BTreeSet<_>>();
    match keys.len() {
        0 => None,
        1 => keys.into_iter().next(),
        // The previous discovery basis could combine only overflow buckets
        // across mechanical boundaries. Preserve its semantics during the
        // one-time identity-basis migration when that mapping is unambiguous.
        _ => Some("overflow:remaining".to_owned()),
    }
}

fn portable_relative_ref(path: &Path) -> Result<String, ResourceItemDiscoveryError> {
    let values = path
        .components()
        .map(|component| match component {
            Component::Normal(value) => value.to_str().map(str::to_owned),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| discovery_error(ResourceItemDiscoveryErrorKind::SourceUnavailable))?;
    if values.is_empty() {
        return Err(discovery_error(
            ResourceItemDiscoveryErrorKind::SourceUnavailable,
        ));
    }
    Ok(values.join("/"))
}

fn normalized_extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty() && value.len() <= 32)
        .map(str::to_ascii_lowercase)
}

fn mechanical_family(extension: Option<&str>) -> MechanicalFamily {
    match extension.unwrap_or_default() {
        "aac" | "aiff" | "alac" | "ape" | "flac" | "m4a" | "mp3" | "ogg" | "opus" | "wav" => {
            MechanicalFamily::Audio
        }
        "csv" | "doc" | "docx" | "epub" | "html" | "md" | "mobi" | "odt" | "pdf" | "rtf"
        | "tex" | "txt" => MechanicalFamily::Document,
        "avif" | "bmp" | "gif" | "heic" | "jpeg" | "jpg" | "png" | "tif" | "tiff" | "webp" => {
            MechanicalFamily::Image
        }
        "apk" | "appimage" | "deb" | "dll" | "dmg" | "exe" | "flatpak" | "msi" | "pkg" | "rpm" => {
            MechanicalFamily::Software
        }
        "avi" | "flv" | "m2ts" | "m4v" | "mkv" | "mov" | "mp4" | "mpeg" | "mpg" | "webm"
        | "wmv" => MechanicalFamily::Video,
        _ => MechanicalFamily::Other,
    }
}

fn max_optional_time(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

fn system_time_ms(value: SystemTime) -> Option<u64> {
    value
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

const fn discovery_error(kind: ResourceItemDiscoveryErrorKind) -> ResourceItemDiscoveryError {
    ResourceItemDiscoveryError { kind }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use yichen_contracts::{
        ResourceBoundaryKind, ResourceManagerIndexStatus, ResourceManagerPackageLlmSemantics,
        ResourceManagerPackageScriptFacts,
    };

    use super::*;

    #[test]
    fn candidates_cover_distinct_top_level_resource_dimensions_with_stable_ids() {
        let root = fixture_root("dimensions");
        fs::create_dir_all(root.join("book")).expect("book directory");
        fs::create_dir_all(root.join("soundtrack")).expect("soundtrack directory");
        fs::create_dir_all(root.join("application")).expect("application directory");
        fs::write(root.join("book/notes.pdf"), b"pdf").expect("document");
        fs::write(root.join("soundtrack/theme.flac"), b"flac").expect("audio");
        fs::write(root.join("application/setup.exe"), b"exe").expect("software");
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");
        let resource = resource(&root, &credential);

        let first = discover_resource_item_candidates(&resource, 10).expect("first discovery");
        let second = discover_resource_item_candidates(&resource, 11).expect("second discovery");
        assert_eq!(first.items.len(), 3);
        assert_eq!(
            first
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .collect::<Vec<_>>(),
            second
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .collect::<Vec<_>>()
        );
        let formats = first
            .items
            .iter()
            .flat_map(|item| item.script_facts.detected_formats.iter())
            .cloned()
            .collect::<BTreeSet<_>>();
        assert!(formats.contains("pdf"));
        assert!(formats.contains("flac"));
        assert!(formats.contains("exe"));
        assert!(
            first
                .items
                .iter()
                .flat_map(|item| &item.source_refs)
                .all(|source| source.relative_ref != "resource.ycr")
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn package_local_database_files_are_not_discovered_as_resource_items() {
        let root = fixture_root("database-managed-root");
        fs::create_dir_all(root.join("易辰数据/资源副本")).expect("copy directory");
        fs::create_dir_all(root.join("易辰数据/数据库")).expect("database directory");
        fs::write(root.join("source.txt"), b"source").expect("source file");
        fs::write(root.join("易辰数据/资源副本/copy.md"), b"copy").expect("copy file");
        fs::write(root.join("易辰数据/数据库/entry.json"), b"database").expect("database file");
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");

        let discovered = discover_resource_item_candidates(&resource(&root, &credential), 10)
            .expect("discovery");
        let refs = discovered
            .items
            .iter()
            .flat_map(|item| &item.source_refs)
            .map(|source| source.relative_ref.as_str())
            .collect::<Vec<_>>();
        assert_eq!(refs, vec!["source.txt"]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn root_files_are_grouped_by_mechanical_family_instead_of_one_item_per_file() {
        let root = fixture_root("root-groups");
        fs::create_dir_all(&root).expect("root");
        for name in ["track-01.flac", "track-02.flac", "track-03.mp3"] {
            fs::write(root.join(name), b"audio").expect("audio file");
        }
        fs::write(root.join("cover.jpg"), b"image").expect("cover");
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");

        let discovered = discover_resource_item_candidates(&resource(&root, &credential), 10)
            .expect("discovery");
        assert_eq!(discovered.items.len(), 2);
        assert!(
            discovered
                .items
                .iter()
                .any(|item| item.source_refs.len() == 3)
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn discovery_filters_system_metadata_without_reading_media_headers() {
        let root = fixture_root("technical-facts");
        fs::create_dir_all(&root).expect("root");
        let mp3 = synthetic_cbr_mp3(400);
        fs::write(root.join("track.mp3"), mp3).expect("audio file");
        fs::write(root.join("Thumbs.db"), b"system metadata").expect("system metadata");
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");

        let discovered = discover_resource_item_candidates(&resource(&root, &credential), 10)
            .expect("technical discovery");
        assert_eq!(discovered.items.len(), 1);
        assert_eq!(discovered.items[0].source_refs.len(), 1);
        assert_eq!(discovered.items[0].source_refs[0].relative_ref, "track.mp3");
        assert_eq!(discovered.items[0].script_facts.detected_formats, ["mp3"]);
        assert!(discovered.items[0].script_facts.facets.is_empty());
        assert_eq!(
            discovered.items[0].script_facts.completeness,
            ResourceManagerFactCompleteness::Complete
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn metadata_only_discovery_preserves_complete_source_enumeration() {
        let root = fixture_root("metadata-only");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("root");
        let mp3 = synthetic_cbr_mp3(3);
        let file_count = 257;
        for index in 0..file_count {
            fs::write(root.join(format!("track-{index:03}.mp3")), &mp3).expect("audio source");
        }
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");

        let discovered = discover_resource_item_candidates(&resource(&root, &credential), 10)
            .expect("bounded discovery");
        let audio = discovered
            .items
            .iter()
            .find(|item| item.script_facts.detected_formats == ["mp3"])
            .expect("audio candidate");
        assert_eq!(audio.source_refs.len(), file_count);
        assert_eq!(
            audio.script_facts.completeness,
            ResourceManagerFactCompleteness::Complete
        );
        assert!(audio.script_facts.facets.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn one_top_level_directory_keeps_distinct_resource_families_separate() {
        let root = fixture_root("mixed-directory");
        fs::create_dir_all(root.join("game-bundle/media")).expect("bundle directory");
        fs::write(root.join("game-bundle/game.exe"), b"exe").expect("software");
        fs::write(root.join("game-bundle/media/theme.flac"), b"flac").expect("audio");
        fs::write(root.join("game-bundle/media/art.png"), b"png").expect("image");
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");

        let discovered = discover_resource_item_candidates(&resource(&root, &credential), 10)
            .expect("mixed directory discovery");
        assert_eq!(discovered.items.len(), 3);
        let families = discovered
            .items
            .iter()
            .flat_map(|item| item.script_facts.detected_formats.iter())
            .cloned()
            .collect::<BTreeSet<_>>();
        assert_eq!(
            families,
            BTreeSet::from(["exe".to_owned(), "flac".to_owned(), "png".to_owned()])
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reconcile_keeps_identity_and_semantics_when_membership_changes_inside_one_boundary() {
        let root = fixture_root("stable-boundary-reconcile");
        fs::create_dir_all(root.join("book/chapters")).expect("book directory");
        fs::write(root.join("book/part-one.pdf"), b"one").expect("first document");
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");

        let first = discover_resource_item_candidates(&resource(&root, &credential), 10)
            .expect("initial discovery");
        assert_eq!(first.items.len(), 1);
        let stable_id = first.items[0].item_id.clone();
        let mut indexed = first;
        indexed.items[0].llm_semantics.name = Some("Preserved work".to_owned());
        indexed.items[0].llm_semantics.category = Some("resource.document".to_owned());
        indexed.item_summary = vec![ResourceManagerItemSummary {
            item_id: stable_id.clone(),
            name: "Preserved work".to_owned(),
            category: Some("resource.document".to_owned()),
        }];
        indexed.validate().expect("valid prior projection");

        fs::rename(
            root.join("book/part-one.pdf"),
            root.join("book/chapters/part-one.pdf"),
        )
        .expect("move within stable boundary");
        fs::write(root.join("book/part-two.pdf"), b"two").expect("new member");
        let reconciled =
            discover_resource_item_candidates(&indexed, 20).expect("reconciled discovery");

        assert_eq!(reconciled.items.len(), 1);
        assert_eq!(reconciled.items[0].item_id, stable_id);
        assert_eq!(reconciled.items[0].script_facts.inspected_at_unix_ms, 20);
        assert_eq!(reconciled.items[0].source_refs.len(), 2);
        assert_eq!(
            reconciled.items[0].llm_semantics.name.as_deref(),
            Some("Preserved work")
        );
        assert_eq!(reconciled.item_summary[0].item_id, stable_id);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reconcile_removes_absent_boundaries_and_adds_new_families() {
        let root = fixture_root("boundary-add-remove");
        fs::create_dir_all(root.join("book")).expect("book directory");
        fs::create_dir_all(root.join("soundtrack")).expect("soundtrack directory");
        fs::create_dir_all(root.join("application")).expect("application directory");
        fs::write(root.join("book/notes.pdf"), b"pdf").expect("document");
        fs::write(root.join("soundtrack/theme.flac"), b"flac").expect("audio");
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");

        let first = discover_resource_item_candidates(&resource(&root, &credential), 10)
            .expect("initial discovery");
        let document_id = item_id_for_format(&first, "pdf");
        let audio_id = item_id_for_format(&first, "flac");

        fs::remove_file(root.join("soundtrack/theme.flac")).expect("remove audio item");
        fs::write(root.join("application/setup.exe"), b"exe").expect("add software item");
        let reconciled =
            discover_resource_item_candidates(&first, 20).expect("reconciled discovery");

        assert_eq!(reconciled.items.len(), 2);
        assert_eq!(item_id_for_format(&reconciled, "pdf"), document_id);
        assert!(reconciled.items.iter().all(|item| item.item_id != audio_id));
        assert!(
            reconciled
                .items
                .iter()
                .any(|item| item.script_facts.detected_formats == ["exe"])
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn injected_entry_budget_accepts_the_exact_boundary_and_rejects_one_more() {
        let root = fixture_root("entry-budget");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("root");
        fs::write(root.join("notes.pdf"), b"one").expect("source");
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");
        let source = resource(&root, &credential);
        let exact = discover_resource_item_candidates_with_limits(
            &source,
            10,
            DiscoveryLimits {
                max_entries: 2,
                max_depth: 2,
            },
            || true,
        )
        .expect("exact entry boundary");
        assert_eq!(exact.resource.items.len(), 1);
        let repeated = discover_resource_item_candidates_with_limits(
            &source,
            11,
            DiscoveryLimits {
                max_entries: 2,
                max_depth: 2,
            },
            || true,
        )
        .expect("repeated exact entry boundary");
        assert_eq!(exact.source_fingerprint, repeated.source_fingerprint);
        assert_eq!(
            exact
                .resource
                .items
                .iter()
                .map(|item| &item.item_id)
                .collect::<Vec<_>>(),
            repeated
                .resource
                .items
                .iter()
                .map(|item| &item.item_id)
                .collect::<Vec<_>>()
        );

        fs::write(root.join("second.pdf"), b"two").expect("second source");
        let error = discover_resource_item_candidates_with_limits(
            &source,
            11,
            DiscoveryLimits {
                max_entries: 2,
                max_depth: 2,
            },
            || true,
        )
        .expect_err("one entry beyond the budget must fail closed");
        assert_eq!(
            error.kind(),
            ResourceItemDiscoveryErrorKind::EntryLimitExceeded
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn complete_scan_still_coalesces_candidates_to_thirty_two_stable_items() {
        let root = fixture_root("candidate-coalescing");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("root");
        for index in 0..35 {
            let directory = root.join(format!("package-{index:02}"));
            fs::create_dir(&directory).expect("candidate directory");
            fs::write(directory.join("notes.txt"), b"source").expect("candidate source");
        }
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");
        let source = resource(&root, &credential);

        let first = discover_resource_item_candidates_with_fingerprint(&source, 10)
            .expect("complete discovery");
        let second = discover_resource_item_candidates_with_fingerprint(&source, 11)
            .expect("stable repeated discovery");
        assert_eq!(
            first.resource.items.len(),
            RESOURCE_ITEM_DISCOVERY_MAX_ITEMS
        );
        assert_eq!(first.source_fingerprint, second.source_fingerprint);
        assert_eq!(
            first
                .resource
                .items
                .iter()
                .map(|item| &item.item_id)
                .collect::<Vec<_>>(),
            second
                .resource
                .items
                .iter()
                .map(|item| &item.item_id)
                .collect::<Vec<_>>()
        );
        let overflow_id = candidate_id(source.resource_id, "overflow:remaining");
        assert_eq!(
            first
                .resource
                .items
                .iter()
                .find(|item| item.item_id == overflow_id)
                .expect("coalesced overflow item")
                .source_refs
                .len(),
            4
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn injected_depth_budget_never_returns_a_partial_fingerprint() {
        let root = fixture_root("depth-budget");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("one/two")).expect("nested source");
        fs::write(root.join("one/two/notes.pdf"), b"notes").expect("source");
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");

        let error = discover_resource_item_candidates_with_limits(
            &resource(&root, &credential),
            10,
            DiscoveryLimits {
                max_entries: 8,
                max_depth: 1,
            },
            || true,
        )
        .expect_err("depth overflow must fail closed");
        assert_eq!(
            error.kind(),
            ResourceItemDiscoveryErrorKind::DepthLimitExceeded
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn control_hook_interrupts_a_scan_during_bounded_enumeration() {
        let root = fixture_root("control-hook");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("root");
        for index in 0..80 {
            fs::write(root.join(format!("file-{index:03}.txt")), b"source").expect("source");
        }
        let credential = root.join("resource.ycr");
        fs::write(&credential, b"credential").expect("credential");
        let mut control_checks = 0_u32;

        let error = discover_resource_item_candidates_with_limits(
            &resource(&root, &credential),
            10,
            DiscoveryLimits {
                max_entries: 128,
                max_depth: 2,
            },
            || {
                control_checks = control_checks.saturating_add(1);
                control_checks < 3
            },
        )
        .expect_err("control must interrupt the in-progress scan");
        assert_eq!(error.kind(), ResourceItemDiscoveryErrorKind::Interrupted);
        assert_eq!(control_checks, 3);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    #[ignore = "requires YICHEN_RESOURCE_SAMPLE_ROOT with the four acceptance samples"]
    fn operator_samples_produce_valid_direct_metadata_facts() {
        let root = PathBuf::from(
            std::env::var("YICHEN_RESOURCE_SAMPLE_ROOT").expect("sample root environment"),
        );
        for folder_name in [
            "cpuz",
            "Elden Ring",
            "Whisper of the House",
            "\u{7389}\u{54cd}",
        ] {
            let folder = root.join(folder_name);
            let credential = fs::read_dir(&folder)
                .expect("sample directory")
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .find(|path| path.extension().and_then(|value| value.to_str()) == Some("ycr"))
                .expect("sample credential");
            let mut source = resource(&folder, &credential);
            source.credential_file_name = credential
                .file_name()
                .and_then(|value| value.to_str())
                .expect("credential file name")
                .to_owned();
            let projection = discover_resource_item_candidates_with_fingerprint(&source, 10)
                .expect("complete sample discovery");
            projection.resource.validate().expect("valid sample facts");
            assert!(
                projection
                    .resource
                    .items
                    .iter()
                    .flat_map(|item| &item.source_refs)
                    .all(|source| !source.relative_ref.eq_ignore_ascii_case("Thumbs.db"))
            );
            assert!(projection.resource.items.iter().all(|item| {
                item.script_facts.facets.is_empty()
                    && item.script_facts.detected_formats.len() <= 64
            }));
        }
    }

    fn item_id_for_format(resource: &ResourceManagerResourceInfo, format: &str) -> String {
        resource
            .items
            .iter()
            .find(|item| {
                item.script_facts
                    .detected_formats
                    .iter()
                    .any(|candidate| candidate == format)
            })
            .map(|item| item.item_id.clone())
            .expect("format item")
    }

    fn fixture_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "yichen-resource-item-discovery-{label}-{}",
            std::process::id()
        ))
    }

    fn synthetic_cbr_mp3(frame_count: usize) -> Vec<u8> {
        let frame_len = 144 * 128_000 / 44_100;
        let mut bytes = Vec::with_capacity(frame_len * frame_count);
        for _ in 0..frame_count {
            bytes.extend_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
            bytes.resize(bytes.len() + frame_len - 4, 0);
        }
        bytes
    }

    fn resource(root: &Path, credential: &Path) -> ResourceManagerResourceInfo {
        ResourceManagerResourceInfo {
            entry_id: "resource-entry-test".to_owned(),
            resource_id: 1,
            record_revision: 1,
            package_name: "Test package".to_owned(),
            absolute_folder_path: root.to_string_lossy().into_owned(),
            credential_absolute_path: credential.to_string_lossy().into_owned(),
            credential_file_name: "resource.ycr".to_owned(),
            credential_revision: 1,
            credential_updated_at_unix_ms: 1,
            credential_modified_at_unix_ms: Some(1),
            credential_size_bytes: Some(10),
            status: ResourceManagerIndexStatus::Unindexed,
            source_issue: None,
            index_execution: Default::default(),
            total_size_bytes: Some(100),
            is_latest: None,
            category: None,
            keywords: Vec::new(),
            item_count: 0,
            item_summary: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            index_document_revision: None,
            index_stage: Default::default(),
            script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: Some(1),
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(100),
                observed_at_unix_ms: 1,
                extractor_id: "resource.item_discovery.test".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            llm_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            user_metadata_by_item_id: Default::default(),
            icon_descriptors_by_item_id: Default::default(),
            information_preview_by_item_id: Default::default(),
            stage2_admissions: Vec::new(),
            indexed_at_unix_ms: None,
            update_detected: None,
            knowledge_indexed: false,
            information_indexed: false,
        }
    }
}
