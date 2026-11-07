use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    Retryability, XingshiKnowledgeMaterialIngestRequest, XingshiKnowledgeMaterialSourceKind,
    YichenDiagnosticCode,
};
use yichen_resource::{PostgresResourceIdentityStore, read_all_resource_database_documents};
use yichen_xingshi_bridge::{PostgresXingshiKnowledgeStore, XingshiKnowledgeErrorKind};

use crate::diagnostics::DesktopDiagnosticsState;
use crate::ipc::random_hex;

const DATABASE_CACHE_BOUNDARY_WAIT: Duration = Duration::from_secs(30);
const DATABASE_CACHE_BOUNDARY_POLL: Duration = Duration::from_millis(25);
type DatabaseCacheWorkspaceKey = (String, String);

static DATABASE_CACHE_WORKSPACE_LOCKS: OnceLock<
    Mutex<BTreeMap<DatabaseCacheWorkspaceKey, Weak<Mutex<()>>>>,
> = OnceLock::new();

/// Serializes one owner's authoritative YCR snapshot with Stage 3 publication
/// and its immediate cache projection. Callers must acquire this boundary
/// before any narrower source lock.
pub(crate) fn database_cache_workspace_lock(owner_id: &str, workspace_id: &str) -> Arc<Mutex<()>> {
    let registry = DATABASE_CACHE_WORKSPACE_LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut locks = registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    let key = (owner_id.to_owned(), workspace_id.to_owned());
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

fn acquire_query_cache_boundary(
    lock: &Mutex<()>,
) -> Result<MutexGuard<'_, ()>, DatabaseQueryCacheError> {
    acquire_query_cache_boundary_until(
        lock,
        Instant::now() + DATABASE_CACHE_BOUNDARY_WAIT,
        DATABASE_CACHE_BOUNDARY_POLL,
    )
}

fn acquire_query_cache_boundary_until(
    lock: &Mutex<()>,
    deadline: Instant,
    poll_interval: Duration,
) -> Result<MutexGuard<'_, ()>, DatabaseQueryCacheError> {
    loop {
        match lock.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(poll_interval);
            }
            Err(TryLockError::WouldBlock) => {
                return Err(DatabaseQueryCacheError::CacheUnavailable);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatabaseQueryCacheError {
    CatalogUnavailable,
    CacheInvalid,
    CacheUnavailable,
    CacheConflict,
}

impl DatabaseQueryCacheError {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::CatalogUnavailable => "resource.database_query.catalog_unavailable",
            Self::CacheInvalid => "resource.database_query.cache_manifest_invalid",
            Self::CacheUnavailable => "resource.database_query.cache_unavailable",
            Self::CacheConflict => "resource.database_query.cache_conflict",
        }
    }
}

/// Reconciles the complete authenticated catalog into the disposable query
/// cache. The package-local YCR sections and JSON documents remain authoritative.
pub fn refresh_database_query_cache(
    identities: &PostgresResourceIdentityStore,
    cache: &PostgresXingshiKnowledgeStore,
    diagnostics: &DesktopDiagnosticsState,
    person_id: &str,
    workspace_id: &str,
    trace_id: &str,
) -> Result<(), DatabaseQueryCacheError> {
    // The snapshot and destructive manifest sync are one serial operation.
    // Acquiring after the reads would allow a stale snapshot to prune a cache
    // entry published by a concurrent Stage 3 commit.
    let workspace_lock = database_cache_workspace_lock(person_id, workspace_id);
    let _workspace_guard = acquire_query_cache_boundary(&workspace_lock)?;
    let catalog = identities
        .load_catalog(person_id)
        .map_err(|_| DatabaseQueryCacheError::CatalogUnavailable)?;
    let resources = catalog.map_or_else(Vec::new, |catalog| {
        catalog
            .resources
            .into_iter()
            .map(|resource| DatabaseCatalogResource {
                resource_id: resource.resource_id,
                credential_path: resource.credential_absolute_path,
            })
            .collect()
    });
    reconcile_database_query_cache(
        &resources,
        workspace_id,
        |resource| {
            read_all_resource_database_documents(
                Path::new(&resource.credential_path),
                resource.resource_id,
            )
            .map_err(|error| error.code())
        },
        |resource, cause_code| {
            record_excluded_package_diagnostic(diagnostics, resource, trace_id, cause_code)
        },
        |requests| {
            cache
                .sync_resource_database_cache(workspace_id, requests)
                .map(|_| ())
                .map_err(cache_error)
        },
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DatabaseCatalogResource {
    resource_id: u64,
    credential_path: String,
}

fn reconcile_database_query_cache<Read, Diagnose, Sync>(
    resources: &[DatabaseCatalogResource],
    workspace_id: &str,
    mut read: Read,
    mut diagnose: Diagnose,
    sync: Sync,
) -> Result<(), DatabaseQueryCacheError>
where
    Read: FnMut(
        &DatabaseCatalogResource,
    )
        -> Result<Vec<yichen_resource::ResourceDatabasePublishedDocument>, &'static str>,
    Diagnose: FnMut(&DatabaseCatalogResource, &'static str),
    Sync: FnOnce(&[XingshiKnowledgeMaterialIngestRequest]) -> Result<(), DatabaseQueryCacheError>,
{
    let mut requests = Vec::new();
    for resource in resources {
        let publications = match read(resource) {
            Ok(publications) => publications,
            Err(code) => {
                diagnose(resource, code);
                continue;
            }
        };
        let package_requests = publications
            .into_iter()
            .map(|publication| {
                publication_cache_request(workspace_id, resource.resource_id, publication)
            })
            .collect::<Result<Vec<_>, _>>();
        match package_requests {
            Ok(mut package_requests) => requests.append(&mut package_requests),
            Err(error) => diagnose(resource, error.code()),
        }
    }
    requests.sort_by(|left, right| left.source_key.cmp(&right.source_key));
    sync(&requests)
}

fn record_excluded_package_diagnostic(
    diagnostics: &DesktopDiagnosticsState,
    resource: &DatabaseCatalogResource,
    trace_id: &str,
    cause_code: &'static str,
) {
    let instance_id = format!("resource-{}", resource.resource_id);
    if let Err(error) = diagnostics.record_with_context(
        YichenDiagnosticCode::ComponentMetadataReadFailed,
        Some("yichen.resource_database_query"),
        Some(&instance_id),
        Some(trace_id),
        Some(cause_code),
    ) {
        eprintln!(
            "YICHEN-DATABASE-QUERY-AUTHORITY-EXCLUDED resource_id={} cause_code={} diagnostic_error={}",
            resource.resource_id, cause_code, error
        );
    }
}

fn cache_error(error: yichen_xingshi_bridge::XingshiKnowledgeError) -> DatabaseQueryCacheError {
    match error.kind() {
        XingshiKnowledgeErrorKind::InvalidInput => DatabaseQueryCacheError::CacheInvalid,
        XingshiKnowledgeErrorKind::StorageUnavailable => DatabaseQueryCacheError::CacheUnavailable,
        _ => DatabaseQueryCacheError::CacheConflict,
    }
}

fn publication_cache_request(
    workspace_id: &str,
    resource_id: u64,
    publication: yichen_resource::ResourceDatabasePublishedDocument,
) -> Result<XingshiKnowledgeMaterialIngestRequest, DatabaseQueryCacheError> {
    let item_id = publication.section.source.item_id.clone();
    let source_sha256 = publication.section.source.source_sha256.clone();
    let request = XingshiKnowledgeMaterialIngestRequest {
        workspace_id: workspace_id.to_owned(),
        source_kind: XingshiKnowledgeMaterialSourceKind::LocalItem,
        source_key: format!("local:resource:{resource_id}:item:{item_id}"),
        source_revision: format!("content-{source_sha256}"),
        resource_id: Some(resource_id),
        item_id: Some(item_id),
        credential_revision: Some(publication.credential_revision),
        source_sha256,
        cleaned_copy_ref: publication.section.resource_copy.relative_ref.clone(),
        category: publication.document.classification_id,
        ingest_id: format!("database-cache-{}", publication.section.section_sha256),
        entries: publication.document.entries,
        indexed_at_unix_ms: publication.section.indexed_at_unix_ms,
    };
    request
        .validate()
        .map_err(|_| DatabaseQueryCacheError::CacheInvalid)?;
    Ok(request)
}

pub fn failed_response<T, P>(
    request: CommandEnvelope<P>,
    failure: DatabaseQueryCacheError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let code = failure.code();
    let (category, retryability) = cache_failure_policy(failure);
    let envelope = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    CommandResponseEnvelope::failed(trace, request.command_id, envelope)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn cache_failure_policy(failure: DatabaseQueryCacheError) -> (ErrorCategory, Retryability) {
    match failure {
        DatabaseQueryCacheError::CatalogUnavailable => {
            (ErrorCategory::TemporarilyUnavailable, Retryability::Manual)
        }
        DatabaseQueryCacheError::CacheUnavailable => (
            ErrorCategory::TemporarilyUnavailable,
            Retryability::AfterCondition,
        ),
        DatabaseQueryCacheError::CacheInvalid => {
            (ErrorCategory::Validation, Retryability::AfterCondition)
        }
        DatabaseQueryCacheError::CacheConflict => (ErrorCategory::Conflict, Retryability::Manual),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use serde_json::json;
    use yichen_contracts::{
        RESOURCE_DATABASE_DOCUMENT_SCHEMA_ID, RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
        RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID, RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION,
        ResourceDatabaseArtifactBinding, ResourceDatabaseDocument, ResourceDatabaseIndexSection,
        ResourceDatabaseSourceBinding, XingshiKnowledgeMaterialEntryInput,
    };
    use yichen_resource::ResourceDatabasePublishedDocument;

    use super::*;

    #[test]
    fn workspace_boundary_serializes_snapshot_before_commit_projection() {
        let owner_id = "owner-cache-race-test";
        let workspace_id = "workspace-cache-race-test";
        let authoritative = Arc::new(Mutex::new("old".to_owned()));
        let cache = Arc::new(Mutex::new("old".to_owned()));
        let (snapshot_tx, snapshot_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (commit_tx, commit_rx) = mpsc::channel();

        let query_authoritative = Arc::clone(&authoritative);
        let query_cache = Arc::clone(&cache);
        let query = thread::spawn(move || {
            let lock = database_cache_workspace_lock(owner_id, workspace_id);
            let _guard = acquire_query_cache_boundary(&lock).expect("query boundary");
            let snapshot = query_authoritative
                .lock()
                .expect("authoritative state")
                .clone();
            snapshot_tx.send(()).expect("snapshot notification");
            release_rx.recv().expect("release stale snapshot");
            *query_cache.lock().expect("query cache") = snapshot;
        });
        snapshot_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("query captured its old snapshot under the boundary");

        let commit_authoritative = Arc::clone(&authoritative);
        let commit_cache = Arc::clone(&cache);
        let commit = thread::spawn(move || {
            let lock = database_cache_workspace_lock(owner_id, workspace_id);
            let _guard = acquire_query_cache_boundary(&lock).expect("commit boundary");
            *commit_authoritative.lock().expect("authoritative state") = "new".to_owned();
            *commit_cache.lock().expect("commit cache") = "new".to_owned();
            commit_tx.send(()).expect("commit notification");
        });

        assert!(
            commit_rx.recv_timeout(Duration::from_millis(75)).is_err(),
            "commit must wait until the old snapshot has synced"
        );
        release_tx.send(()).expect("release query sync");
        commit_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("commit follows the old sync");
        query.join().expect("query thread");
        commit.join().expect("commit thread");
        assert_eq!(*cache.lock().expect("final cache"), "new");
    }

    #[test]
    fn workspace_boundary_is_owner_scoped_and_wait_is_bounded() {
        let first = database_cache_workspace_lock("owner-a", "workspace-boundary-test");
        let same = database_cache_workspace_lock("owner-a", "workspace-boundary-test");
        let other_owner = database_cache_workspace_lock("owner-b", "workspace-boundary-test");
        assert!(Arc::ptr_eq(&first, &same));
        assert!(!Arc::ptr_eq(&first, &other_owner));

        let _held = first.lock().expect("hold boundary");
        assert_eq!(
            acquire_query_cache_boundary_until(&first, Instant::now(), Duration::from_millis(1),)
                .expect_err("an occupied boundary cannot wait forever"),
            DatabaseQueryCacheError::CacheUnavailable
        );
        assert_eq!(
            cache_failure_policy(DatabaseQueryCacheError::CacheUnavailable),
            (
                ErrorCategory::TemporarilyUnavailable,
                Retryability::AfterCondition
            )
        );
    }

    #[test]
    fn package_publication_maps_to_stable_cache_identity() {
        let source = ResourceDatabaseSourceBinding {
            item_id: "chapter-1".to_owned(),
            item_projection_sha256: "1".repeat(64),
            source_relative_ref: "chapter-1.txt".to_owned(),
            source_sha256: "2".repeat(64),
        };
        let artifact = ResourceDatabaseArtifactBinding {
            relative_ref: "易辰数据/资源副本/chapter-1.txt".to_owned(),
            sha256: "3".repeat(64),
            size_bytes: 12,
        };
        let publication = ResourceDatabasePublishedDocument {
            credential_revision: 4,
            section: ResourceDatabaseIndexSection {
                schema_id: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID.to_owned(),
                schema_version: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION,
                publication_revision: 1,
                source: source.clone(),
                resource_copy: artifact.clone(),
                database: ResourceDatabaseArtifactBinding {
                    relative_ref: "易辰数据/数据库/chapter-1.json".to_owned(),
                    ..artifact
                },
                database_schema_version: RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
                classification_id: "narrative".to_owned(),
                entry_count: 1,
                indexed_at_unix_ms: 10,
                section_sha256: "4".repeat(64),
            },
            document: ResourceDatabaseDocument {
                schema_id: RESOURCE_DATABASE_DOCUMENT_SCHEMA_ID.to_owned(),
                schema_version: RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
                source,
                classification_id: "narrative".to_owned(),
                indexed_at_unix_ms: 10,
                entries: vec![XingshiKnowledgeMaterialEntryInput {
                    node_key: "root".to_owned(),
                    parent_node_key: None,
                    ordinal: 0,
                    node_type: "text".to_owned(),
                    title: "Chapter".to_owned(),
                    content_text: "Body".to_owned(),
                    summary: None,
                    attributes: json!({}),
                    tags: Vec::new(),
                    source_locator: json!({}),
                }],
            },
        };

        let request = publication_cache_request("workspace-main", 7, publication)
            .expect("valid cache request");
        assert_eq!(request.source_key, "local:resource:7:item:chapter-1");
        assert_eq!(
            request.source_revision,
            format!("content-{}", "2".repeat(64))
        );
        assert_eq!(
            request.ingest_id,
            format!("database-cache-{}", "4".repeat(64))
        );
        assert_eq!(request.cleaned_copy_ref, "易辰数据/资源副本/chapter-1.txt");
        assert_eq!(request.credential_revision, Some(4));
    }

    #[test]
    fn bad_package_is_excluded_and_its_old_cache_source_is_pruned() {
        let source = ResourceDatabaseSourceBinding {
            item_id: "chapter-1".to_owned(),
            item_projection_sha256: "1".repeat(64),
            source_relative_ref: "chapter-1.txt".to_owned(),
            source_sha256: "2".repeat(64),
        };
        let publication = ResourceDatabasePublishedDocument {
            credential_revision: 9,
            section: ResourceDatabaseIndexSection {
                schema_id: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID.to_owned(),
                schema_version: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION,
                publication_revision: 1,
                source: source.clone(),
                resource_copy: ResourceDatabaseArtifactBinding {
                    relative_ref: "易辰数据/资源副本/chapter-1.txt".to_owned(),
                    sha256: "3".repeat(64),
                    size_bytes: 12,
                },
                database: ResourceDatabaseArtifactBinding {
                    relative_ref: "易辰数据/数据库/chapter-1.json".to_owned(),
                    sha256: "5".repeat(64),
                    size_bytes: 120,
                },
                database_schema_version: RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
                classification_id: "narrative".to_owned(),
                entry_count: 1,
                indexed_at_unix_ms: 10,
                section_sha256: "4".repeat(64),
            },
            document: ResourceDatabaseDocument {
                schema_id: RESOURCE_DATABASE_DOCUMENT_SCHEMA_ID.to_owned(),
                schema_version: RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
                source,
                classification_id: "narrative".to_owned(),
                indexed_at_unix_ms: 10,
                entries: vec![XingshiKnowledgeMaterialEntryInput {
                    node_key: "root".to_owned(),
                    parent_node_key: None,
                    ordinal: 0,
                    node_type: "text".to_owned(),
                    title: "Chapter".to_owned(),
                    content_text: "Body".to_owned(),
                    summary: None,
                    attributes: json!({}),
                    tags: Vec::new(),
                    source_locator: json!({}),
                }],
            },
        };
        let resources = vec![
            DatabaseCatalogResource {
                resource_id: 7,
                credential_path: "good.ycr".to_owned(),
            },
            DatabaseCatalogResource {
                resource_id: 8,
                credential_path: "bad.ycr".to_owned(),
            },
        ];
        let mut excluded = Vec::new();
        let mut cached_sources = std::collections::BTreeSet::from([
            "local:resource:7:item:chapter-1".to_owned(),
            "local:resource:8:item:stale".to_owned(),
        ]);

        reconcile_database_query_cache(
            &resources,
            "workspace-main",
            |resource| {
                if resource.resource_id == 7 {
                    Ok(vec![publication.clone()])
                } else {
                    Err("resource.database_index.section_invalid")
                }
            },
            |resource, code| excluded.push((resource.resource_id, code)),
            |requests| {
                let manifest = requests
                    .iter()
                    .map(|request| request.source_key.as_str())
                    .collect::<std::collections::BTreeSet<_>>();
                cached_sources.retain(|source| manifest.contains(source.as_str()));
                Ok(())
            },
        )
        .expect("bad package does not block manifest sync");

        assert_eq!(
            cached_sources,
            std::collections::BTreeSet::from(["local:resource:7:item:chapter-1".to_owned()])
        );
        assert_eq!(
            excluded,
            vec![(8, "resource.database_index.section_invalid")]
        );
    }
}
