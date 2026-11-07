//! Synthetic storage/authority only. These exercise the cache leaf, not native
//! filesystem qualification, authenticated network bytes, decoding, or Mac.
use std::{
    collections::BTreeSet,
    sync::{
        Barrier,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

use yichen_contracts::{
    TransferActor, TransferCommitReceipt, TransferCommitStatus, UnifiedTransferIdentity,
};

use super::*;

#[derive(Clone)]
struct StoredBody {
    reference: CompletedBodyRef,
    expected: BodyExpectation,
    bytes: Vec<u8>,
    owned_cache_parent: bool,
    actual_entity: String,
}

struct LoadGate {
    entered: Barrier,
    release: Barrier,
}

#[derive(Clone, Default)]
struct StorageState {
    manifest: Option<Vec<u8>>,
    load_error: Option<CacheError>,
    load_gate: Option<Arc<LoadGate>>,
    replacements: usize,
    fail_replace_at: Option<usize>,
    sink_full: bool,
    bodies: BTreeMap<String, StoredBody>,
    receipts: BTreeMap<String, CompletedBodyRef>,
    operations: Vec<String>,
}

struct MemoryStorage {
    owner: String,
    state: Mutex<StorageState>,
    manifest_loads: AtomicU64,
    network_bodies: AtomicU64,
    received_bytes: AtomicU64,
    sink_bytes: AtomicU64,
    deleted_bodies: AtomicU64,
}

impl MemoryStorage {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            owner: "a".repeat(64),
            state: Mutex::new(StorageState::default()),
            manifest_loads: AtomicU64::new(0),
            network_bodies: AtomicU64::new(0),
            received_bytes: AtomicU64::new(0),
            sink_bytes: AtomicU64::new(0),
            deleted_bodies: AtomicU64::new(0),
        })
    }

    fn receive(
        &self,
        read: &NativeAppearanceRead,
        intent: &CacheReceiveIntent,
        bytes: &[u8],
    ) -> Result<CompletedBodyRef, CacheError> {
        let mut state = self.state.lock().unwrap();
        state.operations.push(intent.operation_id().into());
        // Simulate recovery of the original actual receipt, not a fresh task.
        if let Some(reference) = state.receipts.get(intent.operation_id()) {
            return Ok(reference.clone());
        }
        self.network_bodies.fetch_add(1, Ordering::SeqCst);
        self.received_bytes
            .fetch_add(bytes.len() as u64, Ordering::SeqCst);
        if state.sink_full {
            return Err(CacheError::StorageUnavailable);
        }
        self.sink_bytes
            .fetch_add(bytes.len() as u64, Ordering::SeqCst);
        let record_id = digest(&("original-receiver", intent.operation_id())).unwrap();
        let entity_fingerprint = digest(&("actual-original-entity", &record_id)).unwrap();
        let reference = CompletedBodyRef::from_native_receipt(
            record_id.clone(),
            TransferCommitReceipt {
                identity: UnifiedTransferIdentity {
                    protocol_version: 1,
                    source_id: read.key.source.workspace_id.clone(),
                    transfer_id: record_id.clone(),
                    idempotency_key: intent.operation_id().into(),
                },
                status: TransferCommitStatus::Committed,
                object: TransferObjectRef {
                    domain: "system.local_file_manager".into(),
                    object_id: intent.operation_id().into(),
                    version: entity_fingerprint.clone(),
                    binding_generation: 1,
                },
                storage_owner: "original-private-owner".into(),
                actor: TransferActor::ServerMember {
                    member_id: read.member_id().into(),
                    device_id: "device-1".into(),
                },
                size_bytes: intent.expected().total_bytes,
                sha256: intent.expected().sha256.clone(),
                receipt_id: intent.operation_id().into(),
            },
            entity_fingerprint.clone(),
        )
        .unwrap();
        state
            .receipts
            .insert(intent.operation_id().into(), reference.clone());
        state.bodies.insert(
            record_id,
            StoredBody {
                reference: reference.clone(),
                expected: intent.expected().clone(),
                bytes: bytes.to_vec(),
                owned_cache_parent: true,
                actual_entity: entity_fingerprint,
            },
        );
        Ok(reference)
    }

    fn original(
        &self,
        reference: &CompletedBodyRef,
        expected: &BodyExpectation,
    ) -> Result<StoredBody, CacheError> {
        let state = self.state.lock().unwrap();
        let body = state
            .bodies
            .get(reference.record_id())
            .ok_or(CacheError::MissingBody)?;
        if !body.owned_cache_parent || body.actual_entity != reference.entity_fingerprint() {
            return Err(CacheError::OwnerChanged);
        }
        if body.reference != *reference || body.expected != *expected {
            return Err(CacheError::Integrity);
        }
        Ok(body.clone())
    }

    fn manifest(&self) -> Manifest {
        serde_json::from_slice(self.state.lock().unwrap().manifest.as_ref().unwrap()).unwrap()
    }

    fn body_count(&self) -> u64 {
        self.network_bodies.load(Ordering::SeqCst)
    }
}

impl ReceivedBodyStorage for MemoryStorage {
    fn owner_id(&self) -> &str {
        &self.owner
    }
    fn load_manifest(&self) -> Result<Option<Vec<u8>>, CacheError> {
        self.manifest_loads.fetch_add(1, Ordering::SeqCst);
        let (bytes, error, gate) = {
            let state = self.state.lock().unwrap();
            (
                state.manifest.clone(),
                state.load_error,
                state.load_gate.clone(),
            )
        };
        if let Some(gate) = gate {
            gate.entered.wait();
            gate.release.wait();
        }
        if let Some(error) = error {
            return Err(error);
        }
        Ok(bytes)
    }
    fn replace_manifest(&self, bytes: &[u8]) -> Result<(), CacheError> {
        assert!(bytes.len() <= MAX_MANIFEST_BYTES);
        let mut state = self.state.lock().unwrap();
        state.replacements += 1;
        if state.fail_replace_at == Some(state.replacements) {
            return Err(CacheError::StorageUnavailable);
        }
        state.manifest = Some(bytes.to_vec());
        Ok(())
    }
    fn inspect(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
    ) -> Result<(), CacheError> {
        self.original(body, expected).map(|_| ())
    }
    fn read_range(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
        offset: u64,
        max_bytes: u32,
    ) -> Result<Vec<u8>, CacheError> {
        assert!(max_bytes <= MAX_READ_BYTES);
        let body = self.original(body, expected)?;
        let start = usize::try_from(offset).map_err(|_| CacheError::Integrity)?;
        let end = start
            .checked_add(max_bytes as usize)
            .ok_or(CacheError::Integrity)?;
        body.bytes
            .get(start..end)
            .map(<[u8]>::to_vec)
            .ok_or(CacheError::Integrity)
    }
    fn remove_owned(
        &self,
        reference: &CompletedBodyRef,
        expected: &BodyExpectation,
    ) -> Result<(), CacheError> {
        self.original(reference, expected)?;
        self.state
            .lock()
            .unwrap()
            .bodies
            .remove(reference.record_id());
        self.deleted_bodies.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct AuthorityState {
    current: NativeAppearanceRead,
    online: bool,
    permitted: bool,
    views: BTreeSet<u64>,
}
struct Authority {
    state: Mutex<AuthorityState>,
    checks: AtomicU64,
}
impl Authority {
    fn new(read: &NativeAppearanceRead) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(AuthorityState {
                current: read.clone(),
                online: true,
                permitted: true,
                views: (1..=128).collect(),
            }),
            checks: AtomicU64::new(0),
        })
    }
    fn select(&self, read: &NativeAppearanceRead) {
        let mut state = self.state.lock().unwrap();
        state.current = read.clone();
        state.online = true;
        state.permitted = true;
    }
}
impl CacheReadAuthority for Authority {
    fn current_read(
        &self,
        expected: &NativeAppearanceRead,
    ) -> Result<NativeAppearanceRead, CacheError> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        let state = self.state.lock().unwrap();
        if !state.online {
            return Err(CacheError::Offline);
        }
        if !state.permitted {
            return Err(CacheError::Denied);
        }
        if state.current.key.source != expected.key.source
            || state.current.key.member_id != expected.key.member_id
            || !state.current.fence.same_activity(&expected.fence)
            || !state.views.contains(&expected.fence.view_generation)
        {
            return Err(CacheError::ContextChanged);
        }
        let mut current = state.current.clone();
        current.fence.view_generation = expected.fence.view_generation;
        Ok(current)
    }
}

fn read(bytes: &[u8], version: &str) -> NativeAppearanceRead {
    let source = CacheSourceIdentity {
        server_id: "1".repeat(32),
        workspace_id: "2".repeat(32),
        server_public_key: "3".repeat(64),
    };
    let target_member_id = "4".repeat(32);
    let asset_id = "5".repeat(32);
    let sha256 = hex(&Sha256::digest(bytes));
    let key = CacheKey {
        source,
        member_id: "6".repeat(32),
        domain: "pixel.appearance".into(),
        object_id: digest(&(&target_member_id, &asset_id)).unwrap(),
        representation: "original-image".into(),
        revision: version.into(),
        digest: sha256.clone(),
        protocol_abi: None,
    };
    let expected = BodyExpectation {
        source: TransferObjectRef {
            domain: "pixel.appearance".into(),
            object_id: digest(&(
                &key.source.workspace_id,
                &target_member_id,
                version,
                &asset_id,
            ))
            .unwrap(),
            version: sha256.clone(),
            binding_generation: 1,
        },
        total_bytes: bytes.len() as u64,
        sha256,
    };
    let read = NativeAppearanceRead {
        key,
        expected,
        fence: CacheFence {
            scope_epoch: "epoch-1".into(),
            source_revision: "source-revision-1".into(),
            session_id: "session-1".into(),
            policy_generation: 1,
            view_generation: 1,
        },
        target_member_id,
        publication_version: version.into(),
        asset_id,
    };
    read.validate().unwrap();
    read
}

fn get(
    cache: &Arc<ReceivedCache>,
    read: &NativeAppearanceRead,
    authority: &Authority,
    storage: &MemoryStorage,
    bytes: &[u8],
) -> CacheLease {
    cache
        .get_or_receive(read, authority, |read, intent, _origin| {
            storage.receive(read, intent, bytes)
        })
        .unwrap()
}

fn assert_error(result: Result<CacheLease, CacheError>, expected: CacheError) {
    match result {
        Err(error) => assert_eq!(error, expected),
        Ok(_) => panic!("unexpected cache publication"),
    }
}

fn assert_reopen_error(result: Result<Arc<ReceivedCache>, CacheError>, expected: CacheError) {
    match result {
        Err(error) => assert_eq!(error, expected),
        Ok(_) => panic!("unexpected active replacement cache"),
    }
}

#[test]
fn twenty_views_one_actual_body_and_one_resident_allocation() {
    let bytes = vec![42; 65_537];
    let read = read(&bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let barrier = Arc::new(Barrier::new(21));
    let workers = (1..=20)
        .map(|view| {
            let (cache, authority, storage, barrier, bytes) = (
                cache.clone(),
                authority.clone(),
                storage.clone(),
                barrier.clone(),
                bytes.clone(),
            );
            let mut read = read.clone();
            read.fence.view_generation = view;
            thread::spawn(move || {
                barrier.wait();
                get(&cache, &read, &authority, &storage, &bytes)
            })
        })
        .collect::<Vec<_>>();
    barrier.wait();
    let leases = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>();
    for lease in &leases {
        assert_eq!(
            lease
                .with_current_bytes(authority.as_ref(), |value| value.to_vec())
                .unwrap(),
            bytes
        );
    }
    assert_eq!(storage.body_count(), 1);
    assert_eq!(
        storage.state.lock().unwrap().operations.len(),
        1,
        "one receive consumer, not receiver idempotency alone"
    );
    assert_eq!(
        storage.received_bytes.load(Ordering::SeqCst),
        bytes.len() as u64
    );
    assert_eq!(
        storage.sink_bytes.load(Ordering::SeqCst),
        bytes.len() as u64
    );
    assert_eq!(
        cache.usage().unwrap().peak_encoded_bytes,
        bytes.len() as u64
    );
    drop(leases);
    assert_eq!(cache.usage().unwrap().encoded_bytes, 0);
}

#[test]
fn same_version_reopen_and_reauthentication_download_zero_new_bodies() {
    let bytes = b"original-authorized-appearance";
    let mut read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    drop(get(&cache, &read, &authority, &storage, bytes));
    cache.checkpoint_manifest().unwrap();
    drop(cache);
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    read.fence.scope_epoch = "epoch-2".into();
    read.fence.source_revision = "fresh-source-revision".into();
    read.fence.session_id = "session-2".into();
    authority.select(&read);
    drop(get(&cache, &read, &authority, &storage, bytes));
    assert_eq!(storage.body_count(), 1);
}

#[test]
fn version_update_fetches_once_and_old_view_cannot_read() {
    let first = read(b"old-bytes", "version-1");
    let second = read(b"new-bytes", "version-2");
    let authority = Authority::new(&first);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let old = get(&cache, &first, &authority, &storage, b"old-bytes");
    authority.select(&second);
    assert!(matches!(
        old.with_current_bytes(authority.as_ref(), |_| ()),
        Err(CacheError::ContextChanged)
    ));
    let new = get(&cache, &second, &authority, &storage, b"new-bytes");
    let again = get(&cache, &second, &authority, &storage, b"new-bytes");
    assert_eq!(
        new.with_current_bytes(authority.as_ref(), |bytes| bytes.to_vec())
            .unwrap(),
        b"new-bytes"
    );
    assert_eq!(storage.body_count(), 2);
    drop((old, new, again));
}

#[test]
fn member_source_and_local_owner_indexes_do_not_alias() {
    let first = read(b"same-bytes", "version-1");
    let authority = Authority::new(&first);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    drop(get(&cache, &first, &authority, &storage, b"same-bytes"));
    let mut other_member = first.clone();
    other_member.key.member_id = "7".repeat(32);
    other_member.fence.session_id = "other-member-session".into();
    authority.select(&other_member);
    drop(get(
        &cache,
        &other_member,
        &authority,
        &storage,
        b"same-bytes",
    ));
    let mut other_source = other_member.clone();
    other_source.key.source.server_public_key = "8".repeat(64);
    other_source.fence.source_revision = "other-trusted-source".into();
    authority.select(&other_source);
    drop(get(
        &cache,
        &other_source,
        &authority,
        &storage,
        b"same-bytes",
    ));
    assert_eq!(storage.body_count(), 3);
    assert_eq!(storage.manifest().records.len(), 3);
    let private_other = MemoryStorage::new();
    assert!(
        ReceivedCache::open(private_other, CacheLimits::default())
            .unwrap()
            .usage()
            .unwrap()
            .entries
            == 0
    );
    let mut manifest = storage.manifest();
    manifest.owner_id = "9".repeat(64);
    storage.state.lock().unwrap().manifest = Some(serde_json::to_vec(&manifest).unwrap());
    assert!(matches!(
        ReceivedCache::open(storage, CacheLimits::default()),
        Err(CacheError::InvalidManifest)
    ));
}

#[test]
fn revoke_and_offline_do_not_expose_cached_bytes_or_renew_authority() {
    let bytes = b"received-once";
    let mut read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let lease = get(&cache, &read, &authority, &storage, bytes);
    authority.state.lock().unwrap().permitted = false;
    let exposed = AtomicU64::new(0);
    assert!(matches!(
        lease.with_current_bytes(authority.as_ref(), |_| {
            exposed.fetch_add(1, Ordering::SeqCst);
        }),
        Err(CacheError::Denied)
    ));
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |_, _, _| {
            panic!("must not receive")
        }),
        CacheError::Denied,
    );
    authority.state.lock().unwrap().online = false;
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |_, _, _| {
            panic!("must not receive offline")
        }),
        CacheError::Offline,
    );
    assert_eq!(exposed.load(Ordering::SeqCst), 0);
    read.fence.session_id = "reauthenticated".into();
    read.fence.source_revision = "reconnected".into();
    authority.select(&read);
    drop(get(&cache, &read, &authority, &storage, bytes));
    assert_eq!(storage.body_count(), 1);
    assert_eq!(cache.usage().unwrap().entries, 1);
}

#[test]
fn late_old_account_completion_retains_original_locator_not_new_visibility() {
    let old_read = read(b"late-appearance", "version-1");
    let authority = Authority::new(&old_read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let worker = {
        let (cache, storage, authority, started, release, read) = (
            cache.clone(),
            storage.clone(),
            authority.clone(),
            started.clone(),
            release.clone(),
            old_read.clone(),
        );
        thread::spawn(move || {
            cache.get_or_receive(&read, authority.as_ref(), |read, intent, _origin| {
                let body = storage.receive(read, intent, b"late-appearance")?;
                started.wait();
                release.wait();
                Ok(body)
            })
        })
    };
    started.wait();
    cache
        .invalidate(old_read.source(), old_read.member_id())
        .unwrap();
    let mut new_read = old_read.clone();
    new_read.key.member_id = "7".repeat(32);
    new_read.fence.scope_epoch = "new-account-epoch".into();
    authority.select(&new_read);
    release.wait();
    assert_error(worker.join().unwrap(), CacheError::ContextChanged);
    let manifest = storage.manifest();
    assert_eq!(manifest.records.len(), 1);
    assert!(manifest.records[0].body.is_none());
    assert_eq!(manifest.records[0].key.member_id, old_read.member_id());
    assert_eq!(storage.state.lock().unwrap().receipts.len(), 1);
    drop(get(
        &cache,
        &new_read,
        &authority,
        &storage,
        b"late-appearance",
    ));
    assert_eq!(storage.body_count(), 2);
    assert_eq!(storage.manifest().records.len(), 2);
}

#[test]
fn corrupt_completed_bytes_refresh_once_and_bad_replacement_is_not_a_hit() {
    let bytes = b"verified-appearance";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    drop(get(&cache, &read, &authority, &storage, bytes));
    {
        let mut state = storage.state.lock().unwrap();
        let body = state.bodies.values_mut().next().unwrap();
        body.bytes[0] ^= 1;
    }
    drop(get(&cache, &read, &authority, &storage, bytes));
    assert_eq!(storage.body_count(), 2);
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 1);
    assert_eq!(storage.state.lock().unwrap().receipts.len(), 2);
    {
        let mut state = storage.state.lock().unwrap();
        state.bodies.values_mut().next().unwrap().bytes[0] ^= 1;
    }
    let mut bad = bytes.to_vec();
    bad[0] ^= 1;
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |read, intent, _origin| {
            storage.receive(read, intent, &bad)
        }),
        CacheError::Integrity,
    );
    assert_eq!(
        storage.body_count(),
        3,
        "at most one body attempt after a corrupt hit"
    );
    assert!(storage.manifest().records[0].body.is_none());
}

#[test]
fn disk_failure_preserves_unknown_original_operation_and_receipt() {
    let bytes = b"original-receipt";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    storage.state.lock().unwrap().fail_replace_at = Some(2);
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |read, intent, _origin| {
            storage.receive(read, intent, bytes)
        }),
        CacheError::StorageUnavailable,
    );
    let original = storage
        .state
        .lock()
        .unwrap()
        .receipts
        .values()
        .next()
        .unwrap()
        .clone();
    assert!(storage.manifest().records[0].body.is_none());
    drop(get(&cache, &read, &authority, &storage, bytes));
    let state = storage.state.lock().unwrap();
    assert_eq!(state.operations.len(), 2);
    assert_eq!(state.operations[0], state.operations[1]);
    assert_eq!(state.receipts.values().next().unwrap(), &original);
    assert_eq!(state.receipts.len(), 1);
    drop(state);
    assert_eq!(storage.body_count(), 1);
    assert_eq!(
        storage.manifest().records[0].body.as_ref().unwrap(),
        &original
    );
}

#[test]
fn unknown_acceptance_reuses_original_operation_across_cache_restart() {
    let bytes = b"accepted-but-ack-lost";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |read, intent, _origin| {
            storage.receive(read, intent, bytes)?;
            Err(CacheError::OutcomeUnknown)
        }),
        CacheError::OutcomeUnknown,
    );
    let original = storage
        .state
        .lock()
        .unwrap()
        .receipts
        .values()
        .next()
        .unwrap()
        .clone();
    cache.clear_unleased().unwrap();
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 0);
    drop(cache);
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    drop(get(&cache, &read, &authority, &storage, bytes));
    let state = storage.state.lock().unwrap();
    assert_eq!(state.operations[0], state.operations[1]);
    assert_eq!(state.receipts.len(), 1);
    assert_eq!(state.receipts.values().next().unwrap(), &original);
    drop(state);
    assert_eq!(storage.body_count(), 1);
}

#[test]
fn contract_only_first_persisted_attempt_is_fresh_and_unknown_reopens_original() {
    let bytes = b"original-cache-receiver";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let original = Mutex::new(None::<String>);
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |read, intent, origin| {
            assert_eq!(origin, CacheReceiveOrigin::Fresh);
            assert!(!origin.recover_original());
            *original.lock().unwrap() = Some(intent.operation_id().to_owned());
            storage.receive(read, intent, bytes)?;
            Err(CacheError::OutcomeUnknown)
        }),
        CacheError::OutcomeUnknown,
    );
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |_, intent, origin| {
            assert_eq!(origin, CacheReceiveOrigin::RecoverOriginal);
            assert!(origin.recover_original());
            assert_eq!(
                Some(intent.operation_id()),
                original.lock().unwrap().as_deref()
            );
            Err(CacheError::OutcomeUnknown)
        }),
        CacheError::OutcomeUnknown,
    );
    drop(cache);
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    drop(
        cache
            .get_or_receive(&read, authority.as_ref(), |read, intent, origin| {
                assert_eq!(origin, CacheReceiveOrigin::RecoverOriginal);
                assert_eq!(
                    Some(intent.operation_id()),
                    original.lock().unwrap().as_deref()
                );
                storage.receive(read, intent, bytes)
            })
            .unwrap(),
    );
    assert_eq!(storage.body_count(), 1);
    assert_eq!(storage.state.lock().unwrap().receipts.len(), 1);
}

#[test]
fn disk_full_before_manifest_calls_no_consumer_and_sink_full_publishes_no_half_body() {
    let bytes = b"bounded-body";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    storage.state.lock().unwrap().fail_replace_at = Some(1);
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |_, _, _| {
            panic!("unpersisted receive")
        }),
        CacheError::StorageUnavailable,
    );
    assert_eq!(storage.body_count(), 0);
    assert_eq!(cache.usage().unwrap().entries, 0);
    storage.state.lock().unwrap().sink_full = true;
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |read, intent, _origin| {
            storage.receive(read, intent, bytes)
        }),
        CacheError::StorageUnavailable,
    );
    assert!(storage.manifest().records[0].body.is_none());
    assert_eq!(storage.sink_bytes.load(Ordering::SeqCst), 0);
    assert_eq!(storage.state.lock().unwrap().receipts.len(), 0);
    storage.state.lock().unwrap().sink_full = false;
    drop(get(&cache, &read, &authority, &storage, bytes));
    let state = storage.state.lock().unwrap();
    assert_eq!(state.operations[0], state.operations[1]);
}

#[test]
fn lru_and_memory_bounds_pin_live_leases_and_never_delete_user_receipts() {
    let bytes = b"12345678";
    let first = read(bytes, "version-1");
    let second = read(bytes, "version-2");
    let third = read(bytes, "version-3");
    let authority = Authority::new(&first);
    let storage = MemoryStorage::new();
    let limits = CacheLimits {
        disk_bytes: 16,
        encoded_bytes: 16,
        object_bytes: 8,
        entries: 2,
        ..CacheLimits::default()
    };
    let cache = ReceivedCache::open(storage.clone(), limits).unwrap();
    let pinned_first = get(&cache, &first, &authority, &storage, bytes);
    authority.select(&second);
    let pinned_second = get(&cache, &second, &authority, &storage, bytes);
    authority.select(&third);
    assert_error(
        cache.get_or_receive(&third, authority.as_ref(), |_, _, _| {
            panic!("cannot evict leases")
        }),
        CacheError::Limited,
    );
    drop(pinned_first);
    let pinned_third = get(&cache, &third, &authority, &storage, bytes);
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 1);
    let usage = cache.usage().unwrap();
    assert_eq!(usage.accounted_disk_bytes, 16);
    assert_eq!(usage.peak_disk_bytes, 16);
    assert_eq!(usage.peak_encoded_bytes, 16);
    cache.clear_unleased().unwrap();
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 1);
    drop((pinned_second, pinned_third));
    cache.clear_unleased().unwrap();
    assert_eq!(cache.usage().unwrap().entries, 0);
    assert_eq!(
        storage.state.lock().unwrap().receipts.len(),
        3,
        "cache clear cannot remove original receipts"
    );
}

#[test]
fn replaced_parent_or_entity_is_not_read_or_deleted_and_pending_unknown_is_not_evicted() {
    let bytes = b"same-data";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    drop(get(&cache, &read, &authority, &storage, bytes));
    storage
        .state
        .lock()
        .unwrap()
        .bodies
        .values_mut()
        .next()
        .unwrap()
        .owned_cache_parent = false;
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |_, _, _| {
            panic!("foreign parent")
        }),
        CacheError::OwnerChanged,
    );
    assert_eq!(cache.clear_unleased(), Err(CacheError::OwnerChanged));
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 0);
    {
        let mut state = storage.state.lock().unwrap();
        let body = state.bodies.values_mut().next().unwrap();
        body.owned_cache_parent = true;
        body.actual_entity = "f".repeat(64);
    }
    assert_eq!(cache.clear_unleased(), Err(CacheError::OwnerChanged));
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 0);
    let unknown_store = MemoryStorage::new();
    let unknown_cache = ReceivedCache::open(
        unknown_store.clone(),
        CacheLimits {
            entries: 1,
            ..CacheLimits::default()
        },
    )
    .unwrap();
    assert_error(
        unknown_cache.get_or_receive(&read, authority.as_ref(), |_, _, _| {
            Err(CacheError::OutcomeUnknown)
        }),
        CacheError::OutcomeUnknown,
    );
    let next = super::tests::read(bytes, "version-2");
    authority.select(&next);
    assert_error(
        unknown_cache.get_or_receive(&next, authority.as_ref(), |_, _, _| {
            panic!("must retain unknown")
        }),
        CacheError::Limited,
    );
    assert_eq!(unknown_store.manifest().records.len(), 1);
    assert!(unknown_store.manifest().records[0].body.is_none());
}

#[test]
fn unused_or_invalid_objects_do_no_body_io_and_manifest_cannot_store_authority() {
    let bytes = b"not-requested";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    assert_eq!(storage.body_count(), 0);
    assert_eq!(cache.usage().unwrap().entries, 0);
    let mut invalid = read.clone();
    invalid.key.domain = "user.self_reported".into();
    assert_error(
        cache.get_or_receive(&invalid, authority.as_ref(), |_, _, _| {
            panic!("invalid domain")
        }),
        CacheError::InvalidRead,
    );
    let mut invalid = read.clone();
    invalid.target_member_id = "C:\\Users\\private".into();
    assert_error(
        cache.get_or_receive(&invalid, authority.as_ref(), |_, _, _| {
            panic!("invalid path")
        }),
        CacheError::InvalidRead,
    );
    drop(get(&cache, &read, &authority, &storage, bytes));
    let manifest =
        String::from_utf8(storage.state.lock().unwrap().manifest.clone().unwrap()).unwrap();
    for secret in [
        "scope_epoch",
        "source_revision",
        "session_id",
        "policy_generation",
        "join_password",
        "permission",
        "person_id",
    ] {
        assert!(
            !manifest.contains(secret),
            "manifest must not persist {secret}"
        );
    }
    let mut value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    value["permission"] = serde_json::json!(true);
    storage.state.lock().unwrap().manifest = Some(serde_json::to_vec(&value).unwrap());
    assert!(matches!(
        ReceivedCache::open(storage.clone(), CacheLimits::default()),
        Err(CacheError::InvalidManifest)
    ));
    assert_eq!(
        storage.deleted_bodies.load(Ordering::SeqCst),
        0,
        "invalid metadata is not cleanup authority"
    );
}

#[test]
fn consumer_unwind_releases_singleflight_but_preserves_original_operation() {
    let bytes = b"original-operation";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = cache.get_or_receive(&read, authority.as_ref(), |read, intent, _origin| {
            storage.receive(read, intent, bytes).unwrap();
            panic!("synthetic consumer unwind")
        });
    }));
    assert!(outcome.is_err());
    assert_eq!(cache.usage().unwrap().live_flights, 0);
    drop(get(&cache, &read, &authority, &storage, bytes));
    let state = storage.state.lock().unwrap();
    assert_eq!(state.operations[0], state.operations[1]);
    assert_eq!(state.receipts.len(), 1);
    drop(state);
    assert_eq!(storage.body_count(), 1);
}

#[test]
fn contract_completion_locator_requires_exact_original_bindings_not_record_id() {
    let bytes = b"bound-original-source";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    drop(get(&cache, &read, &authority, &storage, bytes));
    let record = storage.manifest().records.pop().unwrap();
    let original = record.body.unwrap();
    let receipt = original.receipt().clone();
    let mut variants = Vec::new();
    let mut changed = receipt.clone();
    changed.identity.source_id = "f".repeat(32);
    variants.push(changed);
    let mut changed = receipt.clone();
    changed.identity.idempotency_key = "f".repeat(32);
    variants.push(changed);
    let mut changed = receipt.clone();
    changed.actor = TransferActor::ServerMember {
        member_id: "f".repeat(32),
        device_id: "device-1".into(),
    };
    variants.push(changed);
    let mut changed = receipt.clone();
    changed.size_bytes += 1;
    variants.push(changed);
    let mut changed = receipt.clone();
    changed.sha256 = "f".repeat(64);
    variants.push(changed);
    let mut changed = receipt;
    changed.object.domain = "pixel.appearance".into();
    variants.push(changed);
    for receipt in variants {
        let locator = CompletedBodyRef::from_native_receipt(
            original.record_id().into(),
            receipt,
            original.entity_fingerprint().into(),
        )
        .unwrap();
        assert_eq!(
            locator.validate_for(&record.key, &record.intent),
            Err(CacheError::Integrity)
        );
        assert_eq!(
            storage.inspect(&locator, record.intent.expected()),
            Err(CacheError::Integrity)
        );
    }
    let mut wrong_object = record.intent.expected().clone();
    wrong_object.source.object_id = "f".repeat(64);
    assert_eq!(
        storage.inspect(&original, &wrong_object),
        Err(CacheError::Integrity)
    );
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 0);
    assert_eq!(storage.state.lock().unwrap().receipts.len(), 1);
}

#[test]
fn contract_revocation_during_transform_does_not_publish_result_or_cancel_original_task() {
    let bytes = b"authorized-before-revoke";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let lease = get(&cache, &read, &authority, &storage, bytes);
    let result = lease.with_current_bytes(authority.as_ref(), |bytes| {
        authority.state.lock().unwrap().permitted = false;
        bytes.to_vec()
    });
    assert_eq!(result, Err(CacheError::Denied));
    drop(lease);
    assert_eq!(storage.body_count(), 1);
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 0);
    assert_eq!(storage.state.lock().unwrap().receipts.len(), 1);
}

#[test]
fn contract_entity_replacement_during_transform_is_not_a_current_cache_result() {
    let bytes = b"held-original-entity";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let lease = get(&cache, &read, &authority, &storage, bytes);
    let result = lease.with_current_bytes(authority.as_ref(), |bytes| {
        storage
            .state
            .lock()
            .unwrap()
            .bodies
            .values_mut()
            .next()
            .unwrap()
            .actual_entity = "f".repeat(64);
        bytes.to_vec()
    });
    assert_eq!(result, Err(CacheError::OwnerChanged));
    drop(lease);
    assert_eq!(cache.clear_unleased(), Err(CacheError::OwnerChanged));
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 0);
    assert_eq!(storage.state.lock().unwrap().receipts.len(), 1);
}

#[test]
fn controlled_reopen_requires_quiet_ram_owner_before_any_manifest_io() {
    let bytes = b"live-cache-owner";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let lease = get(&cache, &read, &authority, &storage, bytes);
    assert_reopen_error(
        cache.controlled_reopen(storage.clone(), CacheLimits::default()),
        CacheError::Busy,
    );
    assert_eq!(storage.manifest_loads.load(Ordering::SeqCst), 1);
    assert_eq!(
        lease
            .with_current_bytes(authority.as_ref(), <[u8]>::to_vec)
            .unwrap(),
        bytes
    );
    drop(lease);
    {
        let _mutation = cache.mutation.lock().unwrap();
        assert_reopen_error(
            cache.controlled_reopen(storage.clone(), CacheLimits::default()),
            CacheError::Busy,
        );
    }
    cache
        .state
        .lock()
        .unwrap()
        .entries
        .get_mut(&read.key)
        .unwrap()
        .retiring = true;
    assert_reopen_error(
        cache.controlled_reopen(storage.clone(), CacheLimits::default()),
        CacheError::Busy,
    );
    {
        let mut state = cache.state.lock().unwrap();
        state.entries.get_mut(&read.key).unwrap().retiring = false;
        state.waiting_views = 1;
    }
    assert_reopen_error(
        cache.controlled_reopen(storage.clone(), CacheLimits::default()),
        CacheError::Busy,
    );
    cache.state.lock().unwrap().waiting_views = 0;
    let mut different_owner = MemoryStorage::new();
    Arc::get_mut(&mut different_owner).unwrap().owner = "b".repeat(64);
    assert_reopen_error(
        cache.controlled_reopen(different_owner.clone(), CacheLimits::default()),
        CacheError::OwnerChanged,
    );
    assert_eq!(different_owner.manifest_loads.load(Ordering::SeqCst), 0);
    assert_eq!(storage.manifest_loads.load(Ordering::SeqCst), 1);
    let current = cache
        .controlled_reopen(storage.clone(), CacheLimits::default())
        .unwrap();
    let replacements = storage.state.lock().unwrap().replacements;
    let authority_checks = authority.checks.load(Ordering::SeqCst);
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |_, _, _| {
            panic!("retired cache cannot receive")
        }),
        CacheError::ContextChanged,
    );
    assert_eq!(
        authority.checks.load(Ordering::SeqCst),
        authority_checks,
        "retired owner rejects before new metadata IO"
    );
    assert_eq!(cache.checkpoint_manifest(), Err(CacheError::ContextChanged));
    assert_eq!(cache.clear_unleased(), Err(CacheError::ContextChanged));
    assert_eq!(storage.state.lock().unwrap().replacements, replacements);
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 0);
    drop(get(&current, &read, &authority, &storage, bytes));
    assert_eq!(storage.body_count(), 1);
}

#[test]
fn owner_retirement_waits_for_display_pins_and_preserves_the_original_completed_body() {
    let bytes = b"original-personal-cache-body";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let lease = get(&cache, &read, &authority, &storage, bytes);
    let original = storage.state.lock().unwrap().manifest.clone();
    assert_eq!(cache.retire_for_owner_change(), Err(CacheError::Busy));
    drop(lease);
    cache.retire_for_owner_change().unwrap();
    assert_error(cache.get_or_receive(&read, authority.as_ref(), |_, _, _| {
        panic!("retired owner cannot dispatch a new receive")
    }), CacheError::ContextChanged);
    assert_eq!(cache.checkpoint_manifest(), Err(CacheError::ContextChanged));
    assert_eq!(storage.state.lock().unwrap().manifest, original);
    assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 0);
    let current = cache.controlled_reopen(storage.clone(), CacheLimits::default()).unwrap();
    drop(get(&current, &read, &authority, &storage, bytes));
    assert_eq!(storage.body_count(), 1);
}

#[test]
fn owner_retirement_never_cancels_a_live_receive_or_replaces_its_durable_unknown_intent() {
    let bytes = b"accepted-personal-cache-receive";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let worker = {
        let (cache, authority, entered, release, read) =
            (cache.clone(), authority.clone(), entered.clone(), release.clone(), read.clone());
        thread::spawn(move || cache.get_or_receive(&read, authority.as_ref(), |_, _, _| {
            entered.wait();
            release.wait();
            Err(CacheError::OutcomeUnknown)
        }))
    };
    entered.wait();
    assert_eq!(cache.retire_for_owner_change(), Err(CacheError::Busy));
    let original = cache.pending_receives().unwrap();
    let manifest = storage.state.lock().unwrap().manifest.clone();
    release.wait();
    assert_error(worker.join().unwrap(), CacheError::OutcomeUnknown);
    cache.retire_for_owner_change().unwrap();
    assert_eq!(cache.pending_receives().unwrap(), original);
    assert_eq!(storage.state.lock().unwrap().manifest, manifest);
    let current = cache.controlled_reopen(storage.clone(), CacheLimits::default()).unwrap();
    drop(current.get_or_receive(&read, authority.as_ref(), |read, intent, origin| {
        assert_eq!(origin, CacheReceiveOrigin::RecoverOriginal);
        assert_eq!(&original, &vec![intent.clone()]);
        storage.receive(read, intent, bytes)
    }).unwrap());
    assert_eq!(storage.state.lock().unwrap().operations, vec![original[0].operation_id().to_owned()]);
}

#[test]
fn controlled_reopen_live_receive_is_busy_but_durable_unknown_is_not_a_live_flight() {
    let bytes = b"host-operation-keeps-running";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let worker = {
        let (cache, storage, authority, read, entered, release) = (
            cache.clone(),
            storage.clone(),
            authority.clone(),
            read.clone(),
            entered.clone(),
            release.clone(),
        );
        thread::spawn(move || {
            cache.get_or_receive(&read, authority.as_ref(), |read, intent, origin| {
                assert_eq!(origin, CacheReceiveOrigin::Fresh);
                entered.wait();
                release.wait();
                storage.receive(read, intent, bytes)?;
                Err(CacheError::OutcomeUnknown)
            })
        })
    };
    entered.wait();
    assert_reopen_error(
        cache.controlled_reopen(storage.clone(), CacheLimits::default()),
        CacheError::Busy,
    );
    assert_eq!(storage.manifest_loads.load(Ordering::SeqCst), 1);
    let original = cache.pending_receives().unwrap().pop().unwrap();
    release.wait();
    assert_error(worker.join().unwrap(), CacheError::OutcomeUnknown);
    let current = cache
        .controlled_reopen(storage.clone(), CacheLimits::default())
        .unwrap();
    assert_eq!(current.pending_receives().unwrap(), vec![original.clone()]);
    drop(
        current
            .get_or_receive(&read, authority.as_ref(), |read, intent, origin| {
                assert_eq!(origin, CacheReceiveOrigin::RecoverOriginal);
                assert_eq!(intent, &original);
                storage.receive(read, intent, bytes)
            })
            .unwrap(),
    );
    assert_eq!(storage.body_count(), 1);
    assert_eq!(storage.state.lock().unwrap().receipts.len(), 1);
}

#[test]
fn controlled_reopen_loads_latest_manifest_without_overwriting_other_original_intents() {
    let bytes = b"exact-original-intents";
    let first = read(bytes, "version-1");
    let second = read(bytes, "version-2");
    let authority = Authority::new(&first);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    assert_error(
        cache.get_or_receive(&first, authority.as_ref(), |_, _, _| {
            Err(CacheError::OutcomeUnknown)
        }),
        CacheError::OutcomeUnknown,
    );
    let original = cache.pending_receives().unwrap().pop().unwrap();
    let added = CacheReceiveIntent::new(&second).unwrap();
    let mut latest = storage.manifest();
    latest.records.push(ManifestRecord {
        key: second.key.clone(),
        intent: added.clone(),
        body: None,
        last_used: 2,
    });
    let actual_latest = serde_json::to_vec(&latest).unwrap();
    storage.state.lock().unwrap().manifest = Some(actual_latest.clone());
    let writes = storage.state.lock().unwrap().replacements;
    let current = cache
        .controlled_reopen(storage.clone(), CacheLimits::default())
        .unwrap();
    let pending = current.pending_receives().unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.contains(&original));
    assert!(pending.contains(&added));
    assert_eq!(storage.state.lock().unwrap().replacements, writes);
    assert_eq!(
        storage.state.lock().unwrap().manifest.as_ref().unwrap(),
        &actual_latest
    );
    drop(
        current
            .get_or_receive(&first, authority.as_ref(), |read, intent, origin| {
                assert_eq!(origin, CacheReceiveOrigin::RecoverOriginal);
                assert_eq!(intent, &original);
                storage.receive(read, intent, bytes)
            })
            .unwrap(),
    );
    assert!(storage.manifest().records.iter().any(|record| {
        record.key == second.key && record.intent == added && record.body.is_none()
    }));
}

#[test]
fn controlled_reopen_missing_or_changed_unknown_requires_original_query_never_fresh() {
    for change_intent in [false, true] {
        let bytes = b"durable-unknown-original";
        let read = read(bytes, "version-1");
        let authority = Authority::new(&read);
        let storage = MemoryStorage::new();
        let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
        assert_error(
            cache.get_or_receive(&read, authority.as_ref(), |read, intent, _origin| {
                storage.receive(read, intent, bytes)?;
                Err(CacheError::OutcomeUnknown)
            }),
            CacheError::OutcomeUnknown,
        );
        let original = cache.pending_receives().unwrap().pop().unwrap();
        let original_bytes = storage.state.lock().unwrap().manifest.clone().unwrap();
        let mut changed = storage.manifest();
        if change_intent {
            changed.records[0].intent = CacheReceiveIntent::new(&read).unwrap();
        } else {
            changed.records.clear();
        }
        let changed_bytes = serde_json::to_vec(&changed).unwrap();
        storage.state.lock().unwrap().manifest = Some(changed_bytes.clone());
        let writes = storage.state.lock().unwrap().replacements;
        assert_reopen_error(
            cache.controlled_reopen(storage.clone(), CacheLimits::default()),
            CacheError::OutcomeUnknown,
        );
        assert_eq!(cache.pending_receives().unwrap(), vec![original.clone()]);
        assert_error(
            cache.get_or_receive(&read, authority.as_ref(), |_, _, _| {
                panic!("missing intent is not Fresh")
            }),
            CacheError::ContextChanged,
        );
        assert_eq!(storage.state.lock().unwrap().replacements, writes);
        assert_eq!(storage.state.lock().unwrap().manifest, Some(changed_bytes));
        assert_eq!(storage.state.lock().unwrap().receipts.len(), 1);
        assert_eq!(storage.deleted_bodies.load(Ordering::SeqCst), 0);
        // Simulate external original-operation reconciliation. The cache
        // neither performs this write nor infers it from a missing body.
        storage.state.lock().unwrap().manifest = Some(original_bytes);
        let current = cache
            .controlled_reopen(storage.clone(), CacheLimits::default())
            .unwrap();
        drop(
            current
                .get_or_receive(&read, authority.as_ref(), |read, intent, origin| {
                    assert_eq!(origin, CacheReceiveOrigin::RecoverOriginal);
                    assert_eq!(intent, &original);
                    storage.receive(read, intent, bytes)
                })
                .unwrap(),
        );
        assert_eq!(storage.body_count(), 1);
    }
}

#[test]
fn controlled_reopen_failed_load_retires_snapshot_until_explicit_fresh_port_load() {
    let bytes = b"failed-port-no-replay";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |read, intent, _origin| {
            storage.receive(read, intent, bytes)?;
            Err(CacheError::OutcomeUnknown)
        }),
        CacheError::OutcomeUnknown,
    );
    let original = cache.pending_receives().unwrap().pop().unwrap();
    storage.state.lock().unwrap().load_error = Some(CacheError::StorageUnavailable);
    let writes = storage.state.lock().unwrap().replacements;
    assert_reopen_error(
        cache.controlled_reopen(storage.clone(), CacheLimits::default()),
        CacheError::StorageUnavailable,
    );
    assert_eq!(cache.checkpoint_manifest(), Err(CacheError::ContextChanged));
    assert_eq!(cache.clear_unleased(), Err(CacheError::ContextChanged));
    assert_eq!(storage.state.lock().unwrap().replacements, writes);
    assert_eq!(cache.pending_receives().unwrap(), vec![original.clone()]);
    let fresh_port = MemoryStorage::new();
    {
        let mut current = storage.state.lock().unwrap().clone();
        current.load_error = None;
        *fresh_port.state.lock().unwrap() = current;
    }
    let current = cache
        .controlled_reopen(fresh_port.clone(), CacheLimits::default())
        .unwrap();
    drop(
        current
            .get_or_receive(&read, authority.as_ref(), |read, intent, origin| {
                assert_eq!(origin, CacheReceiveOrigin::RecoverOriginal);
                assert_eq!(intent, &original);
                fresh_port.receive(read, intent, bytes)
            })
            .unwrap(),
    );
    assert_eq!(storage.body_count() + fresh_port.body_count(), 1);
    assert_eq!(fresh_port.state.lock().unwrap().receipts.len(), 1);
}

#[test]
fn controlled_reopen_is_exclusive_without_holding_cache_locks_during_load() {
    let bytes = b"new-current-owner";
    let read = read(bytes, "version-1");
    let authority = Authority::new(&read);
    let storage = MemoryStorage::new();
    let cache = ReceivedCache::open(storage.clone(), CacheLimits::default()).unwrap();
    let gate = Arc::new(LoadGate {
        entered: Barrier::new(2),
        release: Barrier::new(2),
    });
    storage.state.lock().unwrap().load_gate = Some(gate.clone());
    let worker = {
        let (cache, storage) = (cache.clone(), storage.clone());
        thread::spawn(move || cache.controlled_reopen(storage, CacheLimits::default()))
    };
    gate.entered.wait();
    assert!(cache.state.try_lock().is_ok());
    assert!(cache.mutation.try_lock().is_ok());
    assert_reopen_error(
        cache.controlled_reopen(storage.clone(), CacheLimits::default()),
        CacheError::Busy,
    );
    assert_eq!(storage.manifest_loads.load(Ordering::SeqCst), 2);
    assert_error(
        cache.get_or_receive(&read, authority.as_ref(), |_, _, _| {
            panic!("reopening owner cannot receive")
        }),
        CacheError::ContextChanged,
    );
    storage.state.lock().unwrap().load_gate = None;
    gate.release.wait();
    let current = worker.join().unwrap().unwrap();
    assert_reopen_error(
        cache.controlled_reopen(storage.clone(), CacheLimits::default()),
        CacheError::ContextChanged,
    );
    assert_eq!(storage.manifest_loads.load(Ordering::SeqCst), 2);
    drop(get(&current, &read, &authority, &storage, bytes));
    assert_eq!(storage.body_count(), 1);
}
