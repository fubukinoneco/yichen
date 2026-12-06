//! Received projection bytes only. Native trust/object authority and the
//! original transfer receiver remain outside this bounded reuse owner.
mod authority;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod pixel_owner;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use pixel_owner::{PixelCacheOwner, PixelViewOpen};
pub(crate) mod manifest_slots;
mod metadata;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod native_adapter;
mod storage;
pub(crate) use authority::{NativeAppearanceAuthority, NativeMetadataUsage};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use authority::pixel_consumer::{
    PixelAppearanceAssetRequest, PixelAppearanceView, PixelCacheActivity, PixelImageOpen,
    PixelManifestPart, PixelMediaSources, pixel_cache_activity,
};
pub(crate) use manifest_slots::{MAX_SLOT_BYTES, encode_manifest_slot, plan_manifest_slots};
pub(crate) use metadata::AppearanceCatalogue;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use native_adapter::{
    NativeCacheBodyPort, NativeCacheReceiveOutcome, NativeReceivedBodyStorage,
};
pub(crate) use storage::{
    BodyExpectation, CacheReceiveIntent, CacheReceiveOrigin, CompletedBodyRef, ReceivedBodyStorage,
};

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Condvar, Mutex, TryLockError, Weak},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind, ServerLicense,
    ServerPixelRoomAssetKind, ServerPixelRoomAssetMetadata, ServerPixelRoomAssetState,
    TransferObjectRef,
};

use storage::{MAX_MANIFEST_BYTES, MAX_READ_BYTES};

// Original AppearanceDownload's domain limit, not a new product quota.
pub(crate) const APPEARANCE_ASSET_MAX_BYTES: u64 = 1_400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CacheError {
    InvalidRead,
    InvalidManifest,
    ContextChanged,
    Denied,
    Offline,
    Busy,
    Limited,
    Integrity,
    MissingBody,
    StorageUnavailable,
    OwnerChanged,
    OutcomeUnknown,
}

impl CacheError {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::InvalidRead => "client.cache_read_invalid",
            Self::InvalidManifest => "client.cache_manifest_invalid",
            Self::ContextChanged => "remote.request_context_changed",
            Self::Denied => "remote.capability_forbidden",
            Self::Offline => "client.source_offline",
            Self::Busy => "remote.control_busy",
            Self::Limited => "client.cache_limited",
            Self::Integrity => "client.cache_integrity",
            Self::MissingBody => "client.cache_body_missing",
            Self::StorageUnavailable => "client.cache_storage_unavailable",
            Self::OwnerChanged => "client.cache_owner_changed",
            Self::OutcomeUnknown => "transfer.effect_uncertain",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CacheLimits {
    pub disk_bytes: u64,
    pub encoded_bytes: u64,
    pub object_bytes: u64,
    pub entries: usize,
    pub concurrent_receives: usize,
    pub waiting_views: usize,
    pub wait_duration: Duration,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            disk_bytes: 128 * 1024 * 1024,
            encoded_bytes: 16 * 1024 * 1024,
            object_bytes: APPEARANCE_ASSET_MAX_BYTES,
            entries: 512,
            concurrent_receives: 4,
            waiting_views: 128,
            wait_duration: Duration::from_secs(30),
        }
    }
}

impl CacheLimits {
    fn validate(self) -> Result<(), CacheError> {
        if self.disk_bytes == 0
            || self.encoded_bytes == 0
            || self.object_bytes == 0
            || self.object_bytes > APPEARANCE_ASSET_MAX_BYTES
            || self.object_bytes > self.disk_bytes
            || self.object_bytes > self.encoded_bytes
            || self.entries == 0
            || self.entries > 512
            || self.concurrent_receives == 0
            || self.concurrent_receives > 4
            || self.waiting_views == 0
            || self.waiting_views > 128
            || self.wait_duration.is_zero()
            || self.wait_duration > Duration::from_secs(30)
        {
            return Err(CacheError::Limited);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CacheSourceIdentity {
    server_id: String,
    workspace_id: String,
    server_public_key: String,
}

impl CacheSourceIdentity {
    pub(crate) fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub(crate) fn from_native_license(license: &ServerLicense) -> Result<Self, CacheError> {
        yichen_interconnect::verify_known_server_license(license)
            .map_err(|_| CacheError::InvalidRead)?;
        Ok(Self {
            server_id: license.claims.server_id.clone(),
            workspace_id: license.claims.workspace_id.clone(),
            server_public_key: license.claims.server_public_key.clone(),
        })
    }

    fn validate(&self) -> Result<(), CacheError> {
        identifier(&self.server_id)?;
        identifier(&self.workspace_id)?;
        if !is_lower_hex(&self.server_public_key, 64) {
            return Err(CacheError::InvalidRead);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CacheKey {
    source: CacheSourceIdentity,
    member_id: String,
    domain: String,
    object_id: String,
    representation: String,
    revision: String,
    digest: String,
    protocol_abi: Option<u32>,
}

impl CacheKey {
    fn validate(&self) -> Result<(), CacheError> {
        self.source.validate()?;
        identifier(&self.member_id)?;
        identifier(&self.revision)?;
        if self.domain != "pixel.appearance"
            || self.representation != "original-image"
            || !is_lower_hex(&self.object_id, 64)
            || !is_lower_hex(&self.digest, 64)
            || self.protocol_abi.is_some()
        {
            return Err(CacheError::InvalidRead);
        }
        Ok(())
    }

    fn namespace(&self) -> Namespace {
        Namespace {
            source: self.source.clone(),
            member_id: self.member_id.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Namespace {
    source: CacheSourceIdentity,
    member_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CacheFence {
    pub scope_epoch: String,
    pub source_revision: String,
    pub session_id: String,
    pub policy_generation: u64,
    pub view_generation: u64,
}

impl CacheFence {
    fn validate(&self) -> Result<(), CacheError> {
        identifier(&self.scope_epoch)?;
        identifier(&self.source_revision)?;
        identifier(&self.session_id)?;
        if self.policy_generation == 0 || self.view_generation == 0 {
            return Err(CacheError::InvalidRead);
        }
        Ok(())
    }

    fn same_activity(&self, other: &Self) -> bool {
        self.scope_epoch == other.scope_epoch
            && self.source_revision == other.source_revision
            && self.session_id == other.session_id
            && self.policy_generation == other.policy_generation
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeAppearanceRead {
    key: CacheKey,
    expected: BodyExpectation,
    fence: CacheFence,
    target_member_id: String,
    publication_version: String,
    asset_id: String,
}

impl NativeAppearanceRead {
    /// Call only after the actual pinned, session-bound metadata response and
    /// native Connected/object-read checks. This constructor is not admission.
    pub(crate) fn from_native_read(
        license: &ServerLicense,
        session: &RemoteAuthenticatedSession,
        fence: CacheFence,
        target_member_id: &str,
        publication_version: &str,
        asset: &ServerPixelRoomAssetMetadata,
        now_unix_ms: u64,
    ) -> Result<Self, CacheError> {
        asset.validate().map_err(|_| CacheError::InvalidRead)?;
        if asset.owner_member_id != target_member_id
            || asset.asset_kind != ServerPixelRoomAssetKind::Image
            || asset.state != ServerPixelRoomAssetState::Ready
            || asset.mime_type != "image/png"
        {
            return Err(CacheError::InvalidRead);
        }
        Self::from_verified_asset_fields(
            license,
            session,
            fence,
            target_member_id,
            publication_version,
            &asset.asset_id,
            asset.byte_length,
            &asset.sha256,
            now_unix_ms,
        )
    }

    fn from_verified_asset_fields(
        license: &ServerLicense,
        session: &RemoteAuthenticatedSession,
        fence: CacheFence,
        target_member_id: &str,
        publication_version: &str,
        asset_id: &str,
        byte_length: u64,
        sha256: &str,
        now_unix_ms: u64,
    ) -> Result<Self, CacheError> {
        let source = CacheSourceIdentity::from_native_license(license)?;
        session.validate().map_err(|_| CacheError::InvalidRead)?;
        identifier(target_member_id)?;
        identifier(publication_version)?;
        fence.validate()?;
        if session.kind != RemoteAuthenticatedSessionKind::ServerMember
            || session.server_id.as_deref() != Some(source.server_id.as_str())
            || session.workspace_id != source.workspace_id
            || session.session_id != fence.session_id
            || session.policy_generation != fence.policy_generation
            || now_unix_ms < session.created_at_unix_ms
            || now_unix_ms >= session.idle_expires_at_unix_ms
            || now_unix_ms >= session.expires_at_unix_ms
            || !session
                .granted_capabilities
                .iter()
                .any(|capability| capability == "pixel_room.read")
            || !is_lower_hex(asset_id, 32)
            || !is_lower_hex(sha256, 64)
            || byte_length == 0
            || byte_length > APPEARANCE_ASSET_MAX_BYTES
        {
            return Err(CacheError::InvalidRead);
        }
        let key = CacheKey {
            source,
            member_id: session.member_id.clone().ok_or(CacheError::InvalidRead)?,
            domain: "pixel.appearance".into(),
            object_id: digest(&(target_member_id, asset_id))?,
            representation: "original-image".into(),
            revision: publication_version.into(),
            digest: sha256.into(),
            protocol_abi: None,
        };
        // This is the existing Host AppearanceDownload source fingerprint.
        let expected = BodyExpectation {
            source: TransferObjectRef {
                domain: key.domain.clone(),
                object_id: digest(&(
                    &key.source.workspace_id,
                    target_member_id,
                    publication_version,
                    asset_id,
                ))?,
                version: sha256.into(),
                binding_generation: 1,
            },
            total_bytes: byte_length,
            sha256: sha256.into(),
        };
        let read = Self {
            key,
            expected,
            fence,
            target_member_id: target_member_id.into(),
            publication_version: publication_version.into(),
            asset_id: asset_id.into(),
        };
        read.validate()?;
        Ok(read)
    }

    pub(crate) fn source(&self) -> &CacheSourceIdentity {
        &self.key.source
    }
    pub(crate) fn member_id(&self) -> &str {
        &self.key.member_id
    }
    pub(crate) fn target_member_id(&self) -> &str {
        &self.target_member_id
    }
    pub(crate) fn publication_version(&self) -> &str {
        &self.publication_version
    }
    pub(crate) fn asset_id(&self) -> &str {
        &self.asset_id
    }
    pub(crate) fn expected(&self) -> &BodyExpectation {
        &self.expected
    }
    pub(crate) fn fence(&self) -> &CacheFence {
        &self.fence
    }

    fn validate(&self) -> Result<(), CacheError> {
        self.key.validate()?;
        self.expected.validate()?;
        self.fence.validate()?;
        identifier(&self.target_member_id)?;
        identifier(&self.publication_version)?;
        if !is_lower_hex(&self.asset_id, 32)
            || self.key.revision != self.publication_version
            || self.key.object_id != digest(&(&self.target_member_id, &self.asset_id))?
            || self.key.digest != self.expected.sha256
            || self.expected.source.object_id
                != digest(&(
                    &self.key.source.workspace_id,
                    &self.target_member_id,
                    &self.publication_version,
                    &self.asset_id,
                ))?
        {
            return Err(CacheError::InvalidRead);
        }
        Ok(())
    }
}

/// This port must resolve actual current native source/member/session, module
/// publication, exact object/version and view generation. It returns the bound
/// metadata, not `Ok(())`; a selected scope or persisted page is insufficient.
/// No production empty/fake authority implementation is supplied here.
pub(crate) trait CacheReadAuthority: Send + Sync {
    fn current_read(
        &self,
        expected: &NativeAppearanceRead,
    ) -> Result<NativeAppearanceRead, CacheError>;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestRecord {
    key: CacheKey,
    intent: CacheReceiveIntent,
    body: Option<CompletedBodyRef>,
    last_used: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u16,
    owner_id: String,
    records: Vec<ManifestRecord>,
}

struct Entry {
    record: ManifestRecord,
    pins: usize,
    resident: Weak<ResidentBody>,
    retiring: bool,
}
struct Flight {
    fence: CacheFence,
    generation: u64,
    result: Mutex<Option<Result<Arc<ResidentBody>, CacheError>>>,
    done: Condvar,
}
struct State {
    lifecycle: CacheLifecycle,
    entries: BTreeMap<CacheKey, Entry>,
    flights: BTreeMap<CacheKey, Arc<Flight>>,
    generations: BTreeMap<Namespace, u64>,
    clock: u64,
    waiting_views: usize,
    encoded_bytes: u64,
    peak_encoded_bytes: u64,
    peak_disk_bytes: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CacheLifecycle {
    Active,
    Reopening,
    Retired,
    Replaced,
}

pub(crate) struct ReceivedCache {
    storage: Arc<dyn ReceivedBodyStorage>,
    limits: CacheLimits,
    state: Mutex<State>,
    mutation: Mutex<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CacheUsage {
    pub accounted_disk_bytes: u64,
    pub encoded_bytes: u64,
    pub peak_disk_bytes: u64,
    pub peak_encoded_bytes: u64,
    pub entries: usize,
    pub live_flights: usize,
}

impl ReceivedCache {
    pub(crate) fn open(
        storage: Arc<dyn ReceivedBodyStorage>,
        limits: CacheLimits,
    ) -> Result<Arc<Self>, CacheError> {
        limits.validate()?;
        if !is_lower_hex(storage.owner_id(), 64) {
            return Err(CacheError::OwnerChanged);
        }
        let mut entries = BTreeMap::new();
        let mut clock = 0;
        if let Some(bytes) = storage.load_manifest()? {
            if bytes.len() > MAX_MANIFEST_BYTES {
                return Err(CacheError::InvalidManifest);
            }
            let manifest: Manifest =
                serde_json::from_slice(&bytes).map_err(|_| CacheError::InvalidManifest)?;
            if manifest.schema_version != 1
                || manifest.owner_id != storage.owner_id()
                || manifest.records.len() > limits.entries
            {
                return Err(CacheError::InvalidManifest);
            }
            for record in manifest.records {
                record
                    .key
                    .validate()
                    .map_err(|_| CacheError::InvalidManifest)?;
                record.intent.validate(&record.key)?;
                if record.intent.expected().total_bytes > limits.object_bytes {
                    return Err(CacheError::InvalidManifest);
                }
                if let Some(body) = &record.body {
                    body.validate_for(&record.key, &record.intent)?;
                }
                clock = clock.max(record.last_used);
                if entries
                    .insert(
                        record.key.clone(),
                        Entry {
                            record,
                            pins: 0,
                            resident: Weak::new(),
                            retiring: false,
                        },
                    )
                    .is_some()
                {
                    return Err(CacheError::InvalidManifest);
                }
            }
        }
        let disk = disk_bytes(&entries)?;
        if disk > limits.disk_bytes {
            return Err(CacheError::Limited);
        }
        Ok(Arc::new(Self {
            storage,
            limits,
            state: Mutex::new(State {
                lifecycle: CacheLifecycle::Active,
                entries,
                flights: BTreeMap::new(),
                generations: BTreeMap::new(),
                clock,
                waiting_views: 0,
                encoded_bytes: 0,
                peak_encoded_bytes: 0,
                peak_disk_bytes: disk,
            }),
            mutation: Mutex::new(()),
        }))
    }

    /// Explicitly retire this RAM owner before loading a fresh native port's
    /// actual manifest. Never replay this instance's snapshot after failed IO.
    pub(crate) fn controlled_reopen(
        self: &Arc<Self>,
        storage: Arc<dyn ReceivedBodyStorage>,
        limits: CacheLimits,
    ) -> Result<Arc<Self>, CacheError> {
        limits.validate()?;
        if storage.owner_id() != self.storage.owner_id() {
            return Err(CacheError::OwnerChanged);
        }
        let pending = {
            let _mutation = self.mutation.try_lock().map_err(nonblocking_lock_error)?;
            let mut state = self.state.try_lock().map_err(nonblocking_lock_error)?;
            match state.lifecycle {
                CacheLifecycle::Reopening => return Err(CacheError::Busy),
                CacheLifecycle::Replaced => return Err(CacheError::ContextChanged),
                CacheLifecycle::Active | CacheLifecycle::Retired => {}
            }
            if !state.flights.is_empty()
                || state.waiting_views != 0
                || state.encoded_bytes != 0
                || state
                    .entries
                    .values()
                    .any(|entry| entry.pins != 0 || entry.retiring)
            {
                return Err(CacheError::Busy);
            }
            let pending = state
                .entries
                .values()
                .filter(|entry| entry.record.body.is_none())
                .map(|entry| (entry.record.key.clone(), entry.record.intent.clone()))
                .collect::<Vec<_>>();
            state.lifecycle = CacheLifecycle::Reopening;
            pending
        };
        // State/mutation locks and native permits do not span reopen IO.
        let mut reopening = CacheReopening {
            cache: self,
            completed: false,
        };
        let current = Self::open(storage, limits)?;
        {
            let state = current
                .state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?;
            for (key, intent) in pending {
                if !state
                    .entries
                    .get(&key)
                    .is_some_and(|entry| entry.record.intent == intent)
                {
                    // The caller must query this same original operation;
                    // absence in a new manifest is not proof of no effect.
                    return Err(CacheError::OutcomeUnknown);
                }
            }
        }
        self.state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?
            .lifecycle = CacheLifecycle::Replaced;
        reopening.completed = true;
        Ok(current)
    }

    /// Identity replacement may discard this RAM owner only after its original
    /// receives and display pins settle. Durable intents remain in its manifest.
    pub(crate) fn retire_for_owner_change(&self) -> Result<(), CacheError> {
        let _mutation = self.mutation.try_lock().map_err(nonblocking_lock_error)?;
        let mut state = self.state.try_lock().map_err(nonblocking_lock_error)?;
        if matches!(state.lifecycle, CacheLifecycle::Reopening | CacheLifecycle::Replaced)
            || !state.flights.is_empty()
            || state.waiting_views != 0
            || state.encoded_bytes != 0
            || state.entries.values().any(|entry| entry.pins != 0 || entry.retiring)
        {
            return Err(CacheError::Busy);
        }
        state.lifecycle = CacheLifecycle::Retired;
        Ok(())
    }

    /// Advisory original tuples for the caller's existing operation-query
    /// path, including after retirement. These are not permission or status.
    pub(crate) fn pending_receives(&self) -> Result<Vec<CacheReceiveIntent>, CacheError> {
        Ok(self
            .state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?
            .entries
            .values()
            .filter(|entry| entry.record.body.is_none())
            .map(|entry| entry.record.intent.clone())
            .collect())
    }

    /// Followers share one actual receive. The callback must use the original
    /// receiver/neutral transfer driver, including recovery of this same intent.
    /// Dropping a view/lease never cancels an already accepted Host operation.
    pub(crate) fn get_or_receive(
        self: &Arc<Self>,
        read: &NativeAppearanceRead,
        authority: &dyn CacheReadAuthority,
        receive: impl FnOnce(
            &NativeAppearanceRead,
            &CacheReceiveIntent,
            CacheReceiveOrigin,
        ) -> Result<CompletedBodyRef, CacheError>,
    ) -> Result<CacheLease, CacheError> {
        read.validate()?;
        self.check_authority(read, authority)?;
        let (flight, leader) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?;
            active(&state)?;
            let generation = generation(&state, &read.key);
            if let Some(flight) = state.flights.get(&read.key).cloned() {
                if flight.generation != generation || !flight.fence.same_activity(&read.fence) {
                    return Err(CacheError::ContextChanged);
                }
                if state.waiting_views >= self.limits.waiting_views {
                    return Err(CacheError::Limited);
                }
                state.waiting_views += 1;
                (flight, false)
            } else {
                if state.flights.len() >= self.limits.concurrent_receives {
                    return Err(CacheError::Limited);
                }
                let flight = Arc::new(Flight {
                    fence: read.fence.clone(),
                    generation,
                    result: Mutex::new(None),
                    done: Condvar::new(),
                });
                state.flights.insert(read.key.clone(), flight.clone());
                (flight, true)
            }
        };
        if !leader {
            let result = self.wait_flight(&flight);
            let mut state = self
                .state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?;
            state.waiting_views = state.waiting_views.saturating_sub(1);
            drop(state);
            let resident = result?;
            self.check_authority(read, authority)?;
            return self.publish_lease(read, flight.generation, resident);
        }
        let mut completion = FlightCompletion {
            cache: Arc::downgrade(self),
            key: read.key.clone(),
            flight: flight.clone(),
            completed: false,
        };
        let result = self.run_leader(read, authority, &flight, receive);
        completion.finish(
            result
                .as_ref()
                .map(|lease| lease.resident.clone())
                .map_err(|error| *error),
        )?;
        result
    }

    fn run_leader(
        self: &Arc<Self>,
        read: &NativeAppearanceRead,
        authority: &dyn CacheReadAuthority,
        flight: &Flight,
        receive: impl FnOnce(
            &NativeAppearanceRead,
            &CacheReceiveIntent,
            CacheReceiveOrigin,
        ) -> Result<CompletedBodyRef, CacheError>,
    ) -> Result<CacheLease, CacheError> {
        let existing = {
            let state = self
                .state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?;
            active(&state)?;
            state.entries.get(&read.key).map(|entry| {
                (
                    entry.record.clone(),
                    entry.resident.upgrade(),
                    entry.retiring,
                )
            })
        };
        if let Some((record, resident, retiring)) = existing {
            if retiring {
                return Err(CacheError::StorageUnavailable);
            }
            if record.intent.expected() != &read.expected {
                return Err(CacheError::Integrity);
            }
            if let Some(resident) = resident {
                self.storage.inspect(
                    record.body.as_ref().ok_or(CacheError::Integrity)?,
                    &read.expected,
                )?;
                self.check_authority(read, authority)?;
                return self.publish_lease(read, flight.generation, resident);
            }
            if let Some(body) = &record.body {
                match self.load_body(read, &record.intent, body) {
                    Ok(resident) => {
                        self.check_authority(read, authority)?;
                        return self.publish_lease(read, flight.generation, resident);
                    }
                    Err(CacheError::Integrity | CacheError::MissingBody) => {
                        self.remove_record(&read.key, Some(body))?
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        self.check_authority(read, authority)?;
        self.check_generation(read, flight.generation)?;
        let (intent, origin) = self.prepare_intent(read)?;
        // All callback failures conservatively retain the same persisted
        // original operation. Only its receiver can prove accepted/no-effect.
        let body = receive(read, &intent, origin)?;
        body.validate_for(&read.key, &intent)?;
        let resident = self.load_body(read, &intent, &body)?;
        self.check_authority(read, authority)?;
        self.check_generation(read, flight.generation)?;
        self.complete_record(read, &intent, body)?;
        self.publish_lease(read, flight.generation, resident)
    }

    fn prepare_intent(
        &self,
        read: &NativeAppearanceRead,
    ) -> Result<(CacheReceiveIntent, CacheReceiveOrigin), CacheError> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        {
            let state = self
                .state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?;
            active(&state)?;
            if let Some(entry) = state.entries.get(&read.key) {
                if entry.retiring
                    || entry.record.body.is_some()
                    || entry.record.intent.expected() != &read.expected
                {
                    return Err(CacheError::Integrity);
                }
                return Ok((
                    entry.record.intent.clone(),
                    CacheReceiveOrigin::RecoverOriginal,
                ));
            }
        }
        if read.expected.total_bytes > self.limits.object_bytes {
            return Err(CacheError::Limited);
        }
        self.make_room(read.expected.total_bytes)?;
        let intent = CacheReceiveIntent::new(read)?;
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?;
            state.clock = state.clock.checked_add(1).ok_or(CacheError::Limited)?;
            let last_used = state.clock;
            state.entries.insert(
                read.key.clone(),
                Entry {
                    record: ManifestRecord {
                        key: read.key.clone(),
                        intent: intent.clone(),
                        body: None,
                        last_used,
                    },
                    pins: 0,
                    resident: Weak::new(),
                    retiring: false,
                },
            );
            state.peak_disk_bytes = state.peak_disk_bytes.max(disk_bytes(&state.entries)?);
        }
        if let Err(error) = self.persist() {
            // No receive has started, so this local reservation has no effect.
            self.state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?
                .entries
                .remove(&read.key);
            return Err(error);
        }
        Ok((intent, CacheReceiveOrigin::Fresh))
    }

    // Called under the mutation owner, but never under the cache state lock.
    fn make_room(&self, incoming: u64) -> Result<(), CacheError> {
        loop {
            let victim = {
                let state = self
                    .state
                    .lock()
                    .map_err(|_| CacheError::StorageUnavailable)?;
                active(&state)?;
                if state.entries.len() < self.limits.entries
                    && disk_bytes(&state.entries)?
                        .checked_add(incoming)
                        .is_some_and(|total| total <= self.limits.disk_bytes)
                {
                    return Ok(());
                }
                state
                    .entries
                    .iter()
                    .filter(|(key, entry)| {
                        entry.pins == 0
                            && !entry.retiring
                            && entry.record.body.is_some()
                            && !state.flights.contains_key(*key)
                    })
                    .min_by_key(|(_, entry)| entry.record.last_used)
                    .map(|(key, entry)| (key.clone(), entry.record.clone()))
                    .ok_or(CacheError::Limited)?
            };
            self.remove_record_owned(&victim.0, victim.1.body.as_ref(), false)?;
        }
    }

    fn remove_record(
        &self,
        key: &CacheKey,
        expected_body: Option<&CompletedBodyRef>,
    ) -> Result<(), CacheError> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        self.remove_record_owned(key, expected_body, true)
    }

    fn remove_record_owned(
        &self,
        key: &CacheKey,
        expected_body: Option<&CompletedBodyRef>,
        allow_current_flight: bool,
    ) -> Result<(), CacheError> {
        let record = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?;
            active(&state)?;
            if !allow_current_flight && state.flights.contains_key(key) {
                return Err(CacheError::Limited);
            }
            let entry = state.entries.get_mut(key).ok_or(CacheError::MissingBody)?;
            if entry.pins != 0
                || entry.record.body.as_ref() != expected_body
                || expected_body.is_none()
            {
                return Err(CacheError::Limited);
            }
            entry.retiring = true;
            entry.record.clone()
        };
        let body = record.body.as_ref().ok_or(CacheError::OutcomeUnknown)?;
        if let Err(error) = self.storage.remove_owned(body, record.intent.expected()) {
            if let Ok(mut state) = self.state.lock()
                && let Some(entry) = state.entries.get_mut(key)
            {
                entry.retiring = false;
            }
            return Err(error);
        }
        self.state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?
            .entries
            .remove(key);
        self.persist()
    }

    fn complete_record(
        &self,
        read: &NativeAppearanceRead,
        intent: &CacheReceiveIntent,
        body: CompletedBodyRef,
    ) -> Result<(), CacheError> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?;
            active(&state)?;
            let entry = state
                .entries
                .get_mut(&read.key)
                .ok_or(CacheError::ContextChanged)?;
            if &entry.record.intent != intent || entry.record.body.is_some() || entry.retiring {
                return Err(CacheError::Integrity);
            }
            entry.record.body = Some(body);
        }
        if let Err(error) = self.persist() {
            if let Ok(mut state) = self.state.lock()
                && let Some(entry) = state.entries.get_mut(&read.key)
            {
                entry.record.body = None;
            }
            return Err(error);
        }
        Ok(())
    }

    fn persist(&self) -> Result<(), CacheError> {
        let records = {
            let state = self
                .state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?;
            active(&state)?;
            state
                .entries
                .values()
                .map(|entry| entry.record.clone())
                .collect()
        };
        let bytes = serde_json::to_vec(&Manifest {
            schema_version: 1,
            owner_id: self.storage.owner_id().into(),
            records,
        })
        .map_err(|_| CacheError::InvalidManifest)?;
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(CacheError::Limited);
        }
        self.storage.replace_manifest(&bytes)
    }

    fn load_body(
        self: &Arc<Self>,
        read: &NativeAppearanceRead,
        intent: &CacheReceiveIntent,
        body: &CompletedBodyRef,
    ) -> Result<Arc<ResidentBody>, CacheError> {
        body.validate_for(&read.key, intent)?;
        self.storage.inspect(body, &read.expected)?;
        let memory = self.reserve_memory(read.expected.total_bytes)?;
        let capacity =
            usize::try_from(read.expected.total_bytes).map_err(|_| CacheError::Limited)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(capacity)
            .map_err(|_| CacheError::Limited)?;
        let mut hash = Sha256::new();
        let mut offset = 0;
        while offset < read.expected.total_bytes {
            let length = (read.expected.total_bytes - offset).min(u64::from(MAX_READ_BYTES)) as u32;
            let chunk = self
                .storage
                .read_range(body, &read.expected, offset, length)?;
            if chunk.len() != length as usize {
                return Err(CacheError::Integrity);
            }
            hash.update(&chunk);
            bytes.extend_from_slice(&chunk);
            offset += u64::from(length);
        }
        if hex(&hash.finalize()) != read.expected.sha256 {
            return Err(CacheError::Integrity);
        }
        self.storage.inspect(body, &read.expected)?;
        Ok(Arc::new(ResidentBody {
            bytes: bytes.into_boxed_slice(),
            _memory: memory,
        }))
    }

    fn reserve_memory(self: &Arc<Self>, bytes: u64) -> Result<MemoryLease, CacheError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        active(&state)?;
        let total = state
            .encoded_bytes
            .checked_add(bytes)
            .ok_or(CacheError::Limited)?;
        if total > self.limits.encoded_bytes {
            return Err(CacheError::Limited);
        }
        state.encoded_bytes = total;
        state.peak_encoded_bytes = state.peak_encoded_bytes.max(total);
        Ok(MemoryLease {
            cache: Arc::downgrade(self),
            bytes,
        })
    }

    fn publish_lease(
        self: &Arc<Self>,
        read: &NativeAppearanceRead,
        expected_generation: u64,
        resident: Arc<ResidentBody>,
    ) -> Result<CacheLease, CacheError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        active(&state)?;
        if generation(&state, &read.key) != expected_generation {
            return Err(CacheError::ContextChanged);
        }
        state.clock = state.clock.checked_add(1).ok_or(CacheError::Limited)?;
        let last_used = state.clock;
        let entry = state
            .entries
            .get_mut(&read.key)
            .ok_or(CacheError::MissingBody)?;
        if entry.retiring || entry.record.body.is_none() {
            return Err(CacheError::StorageUnavailable);
        }
        entry.pins = entry.pins.checked_add(1).ok_or(CacheError::Limited)?;
        entry.record.last_used = last_used;
        entry.resident = Arc::downgrade(&resident);
        let body = entry.record.body.clone().ok_or(CacheError::Integrity)?;
        Ok(CacheLease {
            cache: self.clone(),
            read: read.clone(),
            generation: expected_generation,
            resident,
            body,
        })
    }

    fn wait_flight(&self, flight: &Flight) -> Result<Arc<ResidentBody>, CacheError> {
        let completed = flight
            .result
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        let (completed, timeout) = flight
            .done
            .wait_timeout_while(completed, self.limits.wait_duration, |result| {
                result.is_none()
            })
            .map_err(|_| CacheError::StorageUnavailable)?;
        if timeout.timed_out() && completed.is_none() {
            return Err(CacheError::Limited);
        }
        completed
            .as_ref()
            .cloned()
            .ok_or(CacheError::StorageUnavailable)?
    }

    fn check_authority(
        &self,
        read: &NativeAppearanceRead,
        authority: &dyn CacheReadAuthority,
    ) -> Result<(), CacheError> {
        self.check_active()?;
        let current = authority.current_read(read);
        self.check_active()?;
        match current {
            Ok(current) if current == *read => Ok(()),
            Ok(_) => Err(CacheError::ContextChanged),
            Err(error @ (CacheError::Denied | CacheError::Offline)) => {
                self.invalidate(read.source(), read.member_id())?;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    fn check_active(&self) -> Result<(), CacheError> {
        let state = self
            .state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        active(&state)
    }

    fn check_generation(
        &self,
        read: &NativeAppearanceRead,
        expected: u64,
    ) -> Result<(), CacheError> {
        let state = self
            .state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        active(&state)?;
        if generation(&state, &read.key) != expected {
            return Err(CacheError::ContextChanged);
        }
        Ok(())
    }

    /// Retires visible leases/late publication, not bytes or Host task work.
    /// Current authority is still required after reconnect/regrant.
    pub(crate) fn invalidate(
        &self,
        source: &CacheSourceIdentity,
        member_id: &str,
    ) -> Result<(), CacheError> {
        source.validate()?;
        identifier(member_id)?;
        let namespace = Namespace {
            source: source.clone(),
            member_id: member_id.into(),
        };
        let mut state = self
            .state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        active(&state)?;
        let active = state
            .entries
            .keys()
            .chain(state.flights.keys())
            .map(CacheKey::namespace)
            .collect::<BTreeSet<_>>();
        state
            .generations
            .retain(|namespace, _| active.contains(namespace));
        if !active.contains(&namespace) {
            return Ok(());
        }
        if !state.generations.contains_key(&namespace)
            && state.generations.len() >= self.limits.entries + self.limits.concurrent_receives
        {
            return Err(CacheError::Limited);
        }
        let generation = state.generations.entry(namespace).or_insert(0);
        *generation = generation.checked_add(1).ok_or(CacheError::Limited)?;
        Ok(())
    }

    pub(crate) fn clear_unleased(&self) -> Result<(), CacheError> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        loop {
            let victim = {
                let state = self
                    .state
                    .lock()
                    .map_err(|_| CacheError::StorageUnavailable)?;
                active(&state)?;
                state
                    .entries
                    .iter()
                    .find(|(key, entry)| {
                        entry.pins == 0
                            && !entry.retiring
                            && entry.record.body.is_some()
                            && !state.flights.contains_key(*key)
                    })
                    .map(|(key, entry)| (key.clone(), entry.record.body.clone()))
            };
            let Some((key, body)) = victim else {
                return Ok(());
            };
            self.remove_record_owned(&key, body.as_ref(), false)?;
        }
    }

    /// One owner-driven checkpoint at shutdown/batch boundaries, not per hit.
    pub(crate) fn checkpoint_manifest(&self) -> Result<(), CacheError> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        self.persist()
    }

    pub(crate) fn usage(&self) -> Result<CacheUsage, CacheError> {
        let state = self
            .state
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)?;
        Ok(CacheUsage {
            accounted_disk_bytes: disk_bytes(&state.entries)?,
            encoded_bytes: state.encoded_bytes,
            peak_disk_bytes: state.peak_disk_bytes,
            peak_encoded_bytes: state.peak_encoded_bytes,
            entries: state.entries.len(),
            live_flights: state.flights.len(),
        })
    }
}

struct CacheReopening<'a> {
    cache: &'a ReceivedCache,
    completed: bool,
}

impl Drop for CacheReopening<'_> {
    fn drop(&mut self) {
        if !self.completed
            && let Ok(mut state) = self.cache.state.lock()
            && state.lifecycle == CacheLifecycle::Reopening
        {
            state.lifecycle = CacheLifecycle::Retired;
        }
    }
}

struct FlightCompletion {
    cache: Weak<ReceivedCache>,
    key: CacheKey,
    flight: Arc<Flight>,
    completed: bool,
}
impl FlightCompletion {
    fn finish(&mut self, result: Result<Arc<ResidentBody>, CacheError>) -> Result<(), CacheError> {
        if let Some(cache) = self.cache.upgrade() {
            let mut state = cache
                .state
                .lock()
                .map_err(|_| CacheError::StorageUnavailable)?;
            if state
                .flights
                .get(&self.key)
                .is_some_and(|current| Arc::ptr_eq(current, &self.flight))
            {
                state.flights.remove(&self.key);
            }
        }
        *self
            .flight
            .result
            .lock()
            .map_err(|_| CacheError::StorageUnavailable)? = Some(result);
        self.flight.done.notify_all();
        self.completed = true;
        Ok(())
    }
}
impl Drop for FlightCompletion {
    fn drop(&mut self) {
        if !self.completed {
            let _ = self.finish(Err(CacheError::OutcomeUnknown));
        }
    }
}

struct ResidentBody {
    bytes: Box<[u8]>,
    _memory: MemoryLease,
}
struct MemoryLease {
    cache: Weak<ReceivedCache>,
    bytes: u64,
}
impl Drop for MemoryLease {
    fn drop(&mut self) {
        if let Some(cache) = self.cache.upgrade()
            && let Ok(mut state) = cache.state.lock()
        {
            state.encoded_bytes = state.encoded_bytes.saturating_sub(self.bytes);
        }
    }
}

pub(crate) struct CacheLease {
    cache: Arc<ReceivedCache>,
    read: NativeAppearanceRead,
    generation: u64,
    resident: Arc<ResidentBody>,
    body: CompletedBodyRef,
}
impl CacheLease {
    /// Transform only; publish the returned value after the caller's normal
    /// native/UI generation check. This cannot retract separately saved bytes.
    pub(crate) fn with_current_bytes<T>(
        &self,
        authority: &dyn CacheReadAuthority,
        transform: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, CacheError> {
        self.cache.check_authority(&self.read, authority)?;
        self.cache.check_generation(&self.read, self.generation)?;
        self.cache
            .storage
            .inspect(&self.body, &self.read.expected)?;
        let output = transform(&self.resident.bytes);
        self.cache
            .storage
            .inspect(&self.body, &self.read.expected)?;
        self.cache.check_authority(&self.read, authority)?;
        self.cache.check_generation(&self.read, self.generation)?;
        Ok(output)
    }
}
impl Drop for CacheLease {
    fn drop(&mut self) {
        if let Ok(mut state) = self.cache.state.lock()
            && let Some(entry) = state.entries.get_mut(&self.read.key)
        {
            entry.pins = entry.pins.saturating_sub(1);
        }
    }
}

fn generation(state: &State, key: &CacheKey) -> u64 {
    state
        .generations
        .get(&key.namespace())
        .copied()
        .unwrap_or(0)
}
fn active(state: &State) -> Result<(), CacheError> {
    if state.lifecycle != CacheLifecycle::Active {
        return Err(CacheError::ContextChanged);
    }
    Ok(())
}
fn nonblocking_lock_error<T>(error: TryLockError<T>) -> CacheError {
    match error {
        TryLockError::WouldBlock => CacheError::Busy,
        TryLockError::Poisoned(_) => CacheError::StorageUnavailable,
    }
}
fn disk_bytes(entries: &BTreeMap<CacheKey, Entry>) -> Result<u64, CacheError> {
    entries.values().try_fold(0u64, |bytes, entry| {
        bytes
            .checked_add(entry.record.intent.expected().total_bytes)
            .ok_or(CacheError::Limited)
    })
}
fn identifier(value: &str) -> Result<(), CacheError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(|character| {
            character.is_whitespace() || character.is_control() || matches!(character, '/' | '\\')
        })
    {
        return Err(CacheError::InvalidRead);
    }
    Ok(())
}
fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn digest(value: &impl Serialize) -> Result<String, CacheError> {
    Ok(hex(&Sha256::digest(
        serde_json::to_vec(value).map_err(|_| CacheError::InvalidRead)?,
    )))
}

#[cfg(test)]
mod tests;
