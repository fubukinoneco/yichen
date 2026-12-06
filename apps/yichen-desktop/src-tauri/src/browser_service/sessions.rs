use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use yichen_contracts::{
    BrowserServiceCallerAuthorityRef, BrowserServiceGeneration, BrowserServiceLeaseId,
    BrowserServiceLeaseRef, BrowserServiceLeaseSnapshot, BrowserServicePageId,
    BrowserServicePageRef, BrowserServiceOperationCorrelationRef,
};

use super::admission::BrowserServiceAdmittedCaller;
use super::backend::BackendPageMeta;

const MAX_ACTIVE_LEASES: usize = 64;
const MAX_PAGES_PER_LEASE: usize = 16;
const MAX_RELEASED_MARKERS: usize = 256;
const MAX_LEASE_TTL_MS: u64 = 3_600_000;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SessionOwner {
    authority_namespace: String,
    subject_ref: String,
    caller_generation: u64,
}

impl SessionOwner {
    pub(crate) fn from_caller(caller: &BrowserServiceAdmittedCaller) -> Result<Self, SessionError> {
        Ok(Self::from_claim(caller.claim()))
    }

    fn from_claim(caller: &BrowserServiceCallerAuthorityRef) -> Self {
        Self {
            authority_namespace: caller.authority_namespace.clone(),
            subject_ref: caller.subject_ref.clone(),
            caller_generation: caller.generation.get(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionError {
    InvalidInput,
    CapacityReached,
    StateUnavailable,
    LeaseUnavailable,
    LeaseExpired,
    LeaseClosing,
    CleanupRequired,
    PageUnavailable,
    GenerationExhausted,
}

#[derive(Debug, Clone)]
pub(crate) struct ReleasedPage {
    pub page: BrowserServicePageRef,
    pub browser_instance_id: String,
    pub command_lock: Arc<tokio::sync::Mutex<()>>,
}

pub(crate) struct PendingPageClose {
    pub lease: BrowserServiceLeaseRef,
    pub page: ReleasedPage,
}

#[derive(Debug, Clone)]
pub(crate) struct ReleaseState {
    pub lease: BrowserServiceLeaseRef,
    pub already_released: bool,
    pub pages: Vec<ReleasedPage>,
}

#[derive(Debug, Clone)]
pub(crate) struct PageCommand {
    pub page: BrowserServicePageRef,
    pub browser_instance_id: String,
    pub command_lock: Arc<tokio::sync::Mutex<()>>,
    pub document_generation: u64,
    pub last_meta: Option<BackendPageMeta>,
    pub zoom_percent: u16,
}

pub(super) struct LocalControlledPage {
    pub caller: BrowserServiceCallerAuthorityRef,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
}

pub(crate) struct BrowserServiceSessions {
    process_nonce: String,
    inner: Mutex<SessionsState>,
}

/// A page slot belongs to the lease before native creation starts. Once it
/// has a surface ID, dropping the request transfers cleanup to maintenance.
pub(super) struct PageOpenReservation<'a> {
    sessions: &'a BrowserServiceSessions,
    lease: BrowserServiceLeaseRef,
    sequence: u64,
}

pub(super) struct PendingPageReadiness<'a> {
    sessions: &'a BrowserServiceSessions,
    lease: BrowserServiceLeaseRef,
    page: BrowserServicePageRef,
    finished: bool,
}

enum PendingOpen {
    Creating(Option<String>),
    Closing(String),
}

#[derive(Default)]
struct SessionsState {
    next_lease: u64,
    next_page: u64,
    leases: BTreeMap<String, LeaseEntry>,
    owner_leases: BTreeMap<SessionOwner, String>,
    released: BTreeMap<String, ReleasedMarker>,
}

struct LeaseEntry {
    owner: SessionOwner,
    lease: BrowserServiceLeaseRef,
    expires_at_unix_ms: u64,
    closing: bool,
    pages: BTreeMap<String, PageEntry>,
    pending_opens: BTreeMap<u64, PendingOpen>,
}

struct PageEntry {
    page: BrowserServicePageRef,
    browser_instance_id: String,
    command_lock: Arc<tokio::sync::Mutex<()>>,
    document_generation: u64,
    last_meta: Option<BackendPageMeta>,
    zoom_percent: u16,
    closing: bool,
}

struct ReleasedMarker {
    owner: SessionOwner,
    lease: BrowserServiceLeaseRef,
    sequence: u64,
}

impl BrowserServiceSessions {
    pub(super) fn lease_belongs_to(
        &self,
        caller: &BrowserServiceCallerAuthorityRef,
        lease: &BrowserServiceLeaseRef,
    ) -> Result<bool, SessionError> {
        lease.validate().map_err(|_| SessionError::InvalidInput)?;
        let owner = SessionOwner::from_claim(caller);
        let state = self.state()?;
        let id = lease.lease_ref.as_str();
        Ok(state.leases.get(id).is_some_and(|entry| entry.lease == *lease && entry.owner == owner)
            || state.released.get(id).is_some_and(|entry| entry.lease == *lease && entry.owner == owner))
    }

    pub(super) fn local_conversation_page(
        &self,
        caller: &BrowserServiceCallerAuthorityRef,
        browser_instance_id: &str,
    ) -> Result<Option<(BrowserServiceLeaseRef, BrowserServicePageRef)>, SessionError> {
        if !super::conversation_scope::is_conversation_browser_namespace(&caller.authority_namespace)
            || !crate::browser::chat_scoped::is_controlled_chat_browser_instance_id(browser_instance_id)
        {
            return Err(SessionError::InvalidInput);
        }
        let owner = SessionOwner::from_claim(caller);
        let state = self.state()?;
        Ok(state.owner_leases.get(&owner)
            .and_then(|id| state.leases.get(id))
            .and_then(|lease| lease.pages.values()
                .find(|page| page.browser_instance_id == browser_instance_id)
                .map(|page| (lease.lease.clone(), page.page.clone()))))
    }

    /// The local owner's finite management command resolves the original
    /// binding here. No caller, lease or page authority comes from frontend JSON.
    pub(super) fn local_controlled_page(
        &self,
        browser_instance_id: &str,
        correlation_ref: BrowserServiceOperationCorrelationRef,
    ) -> Result<Option<LocalControlledPage>, SessionError> {
        if !crate::browser::is_beichen_browser_instance_id(browser_instance_id) {
            return Err(SessionError::InvalidInput);
        }
        let state = self.state()?;
        let mut found = None;
        for entry in state.leases.values() {
            for page in entry.pages.values() {
                if page.browser_instance_id != browser_instance_id {
                    continue;
                }
                if found.is_some() || !super::admission::is_beichen_browser_namespace(&entry.owner.authority_namespace) {
                    return Err(SessionError::InvalidInput);
                }
                found = Some(LocalControlledPage {
                    caller: BrowserServiceCallerAuthorityRef {
                        authority_namespace: entry.owner.authority_namespace.clone(),
                        subject_ref: entry.owner.subject_ref.clone(),
                        correlation_ref: correlation_ref.clone(),
                        generation: BrowserServiceGeneration::new(entry.owner.caller_generation)
                            .map_err(|_| SessionError::InvalidInput)?,
                    },
                    lease: entry.lease.clone(),
                    page: page.page.clone(),
                });
            }
        }
        Ok(found)
    }

    pub(crate) fn new(process_nonce: impl Into<String>) -> Result<Self, SessionError> {
        let process_nonce = process_nonce.into();
        if process_nonce.is_empty()
            || process_nonce.len() > 64
            || !process_nonce
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(SessionError::InvalidInput);
        }
        Ok(Self {
            process_nonce,
            inner: Mutex::new(SessionsState::default()),
        })
    }

    /// Marks every expired (or previously failed-closing) lease for cleanup.
    /// Callers must close the returned pages and then call `complete_release`.
    pub(crate) fn begin_expired(
        &self,
        now_unix_ms: u64,
    ) -> Result<Vec<ReleaseState>, SessionError> {
        if now_unix_ms == 0 {
            return Err(SessionError::InvalidInput);
        }
        let mut state = self.state()?;
        let lease_ids = state
            .leases
            .iter()
            .filter(|(_, entry)| entry.closing || now_unix_ms > entry.expires_at_unix_ms)
            .map(|(lease_id, _)| lease_id.clone())
            .collect::<Vec<_>>();
        lease_ids
            .into_iter()
            .map(|lease_id| begin_release(&mut state, &lease_id))
            .collect()
    }

    pub(super) fn reserve_page_open(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
        now_unix_ms: u64,
    ) -> Result<PageOpenReservation<'_>, SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        let mut state = self.state()?;
        validate_page_open_slot(&state, &owner, lease, now_unix_ms)?;
        let sequence = next_generation(state.next_page)?;
        state.next_page = sequence;
        state.leases.get_mut(lease.lease_ref.as_str())
            .ok_or(SessionError::LeaseUnavailable)?
            .pending_opens.insert(sequence, PendingOpen::Creating(None));
        Ok(PageOpenReservation { sessions: self, lease: lease.clone(), sequence })
    }

    pub(super) fn unbound_surface_cleanups(&self) -> Result<Vec<String>, SessionError> {
        Ok(self.state()?.leases.values()
            .flat_map(|entry| entry.pending_opens.values())
            .filter_map(|pending| match pending {
                PendingOpen::Closing(id) => Some(id.clone()),
                PendingOpen::Creating(_) => None,
            }).collect())
    }

    pub(crate) fn confirm_unbound_surface_cleanup(
        &self,
        browser_instance_id: &str,
    ) -> Result<(), SessionError> {
        if browser_instance_id.is_empty() || browser_instance_id.len() > 128 {
            return Err(SessionError::InvalidInput);
        }
        for entry in self.state()?.leases.values_mut() {
            entry.pending_opens.retain(|_, pending|
                !matches!(pending, PendingOpen::Closing(id) if id == browser_instance_id));
        }
        Ok(())
    }

    /// True only after every lease has reached its released marker and every
    /// surface that failed before lease binding has been confirmed closed.
    pub(crate) fn cleanup_complete(&self) -> Result<bool, SessionError> {
        Ok(self.state()?.leases.is_empty())
    }

    pub(crate) fn acquire(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        now_unix_ms: u64,
        ttl_ms: u64,
    ) -> Result<BrowserServiceLeaseSnapshot, SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        if now_unix_ms == 0 || ttl_ms == 0 || ttl_ms > MAX_LEASE_TTL_MS {
            return Err(SessionError::InvalidInput);
        }
        let mut state = self.state()?;
        if let Some(lease_id) = state.owner_leases.get(&owner).cloned() {
            let active = state
                .leases
                .get(&lease_id)
                .ok_or(SessionError::StateUnavailable)?;
            if active.closing || now_unix_ms > active.expires_at_unix_ms {
                return Err(SessionError::CleanupRequired);
            }
            return Ok(lease_snapshot(active));
        }
        // Closing leases still occupy capacity, but cannot block an unrelated
        // owner while there are unreserved slots.
        if state.leases.len() >= MAX_ACTIVE_LEASES {
            return Err(SessionError::CapacityReached);
        }
        state.next_lease = next_generation(state.next_lease)?;
        let generation = BrowserServiceGeneration::new(state.next_lease)
            .map_err(|_| SessionError::GenerationExhausted)?;
        let lease_id = format!(
            "browser-lease-{}-{:016x}",
            self.process_nonce, state.next_lease
        );
        let lease = BrowserServiceLeaseRef {
            lease_ref: BrowserServiceLeaseId::new(lease_id.clone())
                .map_err(|_| SessionError::GenerationExhausted)?,
            generation,
        };
        let expires_at_unix_ms = now_unix_ms
            .checked_add(ttl_ms)
            .ok_or(SessionError::InvalidInput)?;
        state.owner_leases.insert(owner.clone(), lease_id.clone());
        state.leases.insert(
            lease_id,
            LeaseEntry {
                owner,
                lease: lease.clone(),
                expires_at_unix_ms,
                closing: false,
                pages: BTreeMap::new(),
                pending_opens: BTreeMap::new(),
            },
        );
        Ok(BrowserServiceLeaseSnapshot {
            lease,
            pages: Vec::new(),
            expires_at_unix_ms,
        })
    }

    pub(crate) fn release(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
    ) -> Result<ReleaseState, SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        lease.validate().map_err(|_| SessionError::InvalidInput)?;
        let mut state = self.state()?;
        let lease_id = lease.lease_ref.as_str();
        if let Some(active) = state.leases.get(lease_id) {
            if active.owner != owner || active.lease != *lease {
                return Err(SessionError::LeaseUnavailable);
            }
            return begin_release(&mut state, lease_id);
        }
        match state.released.get(lease_id) {
            Some(marker) if marker.owner == owner && marker.lease == *lease => Ok(ReleaseState {
                lease: lease.clone(),
                already_released: true,
                pages: Vec::new(),
            }),
            _ => Err(SessionError::LeaseUnavailable),
        }
    }

    pub(crate) fn snapshot(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
        now_unix_ms: u64,
    ) -> Result<BrowserServiceLeaseSnapshot, SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        let state = self.state()?;
        validate_active_lease(&state, &owner, lease, now_unix_ms)?;
        state
            .leases
            .get(lease.lease_ref.as_str())
            .map(lease_snapshot)
            .ok_or(SessionError::LeaseUnavailable)
    }

    pub(crate) fn release_owner(
        &self,
        caller: &BrowserServiceAdmittedCaller,
    ) -> Result<Vec<ReleaseState>, SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        let mut state = self.state()?;
        let Some(lease_id) = state.owner_leases.get(&owner).cloned() else {
            return Ok(Vec::new());
        };
        Ok(vec![begin_release(&mut state, &lease_id)?])
    }

    pub(crate) fn release_all(&self) -> Result<Vec<ReleaseState>, SessionError> {
        let mut state = self.state()?;
        let lease_ids = state.leases.keys().cloned().collect::<Vec<_>>();
        lease_ids
            .into_iter()
            .map(|lease_id| begin_release(&mut state, &lease_id))
            .collect()
    }

    pub(crate) fn complete_release(
        &self,
        lease: &BrowserServiceLeaseRef,
    ) -> Result<(), SessionError> {
        lease.validate().map_err(|_| SessionError::InvalidInput)?;
        let mut state = self.state()?;
        let lease_id = lease.lease_ref.as_str();
        if state
            .released
            .get(lease_id)
            .is_some_and(|marker| marker.lease == *lease)
        {
            return Ok(());
        }
        let entry = state
            .leases
            .get(lease_id)
            .ok_or(SessionError::LeaseUnavailable)?;
        if entry.lease != *lease || !entry.closing {
            return Err(SessionError::LeaseUnavailable);
        }
        if !entry.pending_opens.is_empty() {
            return Err(SessionError::CleanupRequired);
        }
        finish_release(&mut state, lease_id)
    }

    #[cfg(test)]
    pub(super) fn add_page(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
        browser_instance_id: String,
        now_unix_ms: u64,
    ) -> Result<BrowserServicePageRef, SessionError> {
        let reserved = self.reserve_page_open(caller, lease, now_unix_ms)?;
        reserved.attach_surface(&browser_instance_id)?;
        let pending = reserved.bind_page(caller, &browser_instance_id, now_unix_ms)?;
        Ok(pending.finish())
    }

    pub(crate) fn require_page_open_slot(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
        now_unix_ms: u64,
    ) -> Result<(), SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        let state = self.state()?;
        validate_page_open_slot(&state, &owner, lease, now_unix_ms)
    }

    pub(crate) fn remove_page(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
        page: &BrowserServicePageRef,
        now_unix_ms: u64,
    ) -> Result<ReleasedPage, SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        let mut state = self.state()?;
        validate_active_lease(&state, &owner, lease, now_unix_ms)?;
        let lease_entry = state
            .leases
            .get_mut(lease.lease_ref.as_str())
            .ok_or(SessionError::LeaseUnavailable)?;
        if lease_entry
            .pages
            .get(page.page_ref.as_str())
            .is_none_or(|entry| entry.page != *page)
        {
            return Err(SessionError::PageUnavailable);
        }
        let entry = lease_entry
            .pages
            .remove(page.page_ref.as_str())
            .ok_or(SessionError::PageUnavailable)?;
        Ok(released_page(entry))
    }

    pub(crate) fn page_command(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
        page: &BrowserServicePageRef,
        now_unix_ms: u64,
    ) -> Result<PageCommand, SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        let state = self.state()?;
        validate_active_lease(&state, &owner, lease, now_unix_ms)?;
        let entry = state
            .leases
            .get(lease.lease_ref.as_str())
            .and_then(|entry| entry.pages.get(page.page_ref.as_str()))
            .filter(|entry| entry.page == *page)
            .ok_or(SessionError::PageUnavailable)?;
        if entry.closing {
            return Err(SessionError::LeaseClosing);
        }
        Ok(PageCommand {
            page: entry.page.clone(),
            browser_instance_id: entry.browser_instance_id.clone(),
            command_lock: Arc::clone(&entry.command_lock),
            document_generation: entry.document_generation,
            last_meta: entry.last_meta.clone(),
            zoom_percent: entry.zoom_percent,
        })
    }

    pub(super) fn recheck_page_command(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
        expected: &PageCommand,
        now_unix_ms: u64,
    ) -> Result<PageCommand, SessionError> {
        let current = self.page_command(caller, lease, &expected.page, now_unix_ms)?;
        if current.browser_instance_id != expected.browser_instance_id
            || !Arc::ptr_eq(&current.command_lock, &expected.command_lock)
        {
            return Err(SessionError::PageUnavailable);
        }
        Ok(current)
    }

    pub(crate) fn begin_page_close(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
        page: &BrowserServicePageRef,
        browser_instance_id: &str,
        now_unix_ms: u64,
    ) -> Result<(), SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        let mut state = self.state()?;
        validate_active_lease(&state, &owner, lease, now_unix_ms)?;
        let entry = state.leases.get_mut(lease.lease_ref.as_str())
            .and_then(|entry| entry.pages.get_mut(page.page_ref.as_str()))
            .filter(|entry| entry.page == *page && entry.browser_instance_id == browser_instance_id)
            .ok_or(SessionError::PageUnavailable)?;
        entry.closing = true;
        Ok(())
    }

    pub(crate) fn pending_page_closes(&self) -> Result<Vec<PendingPageClose>, SessionError> {
        let state = self.state()?;
        Ok(state.leases.values().flat_map(|lease| lease.pages.values()
            .filter(|page| page.closing)
            .map(|page| PendingPageClose { lease: lease.lease.clone(), page: ReleasedPage {
                page: page.page.clone(), browser_instance_id: page.browser_instance_id.clone(),
                command_lock: Arc::clone(&page.command_lock),
            } })).collect())
    }

    /// Called only after native teardown, under the original per-page lock.
    /// Release/expiry may already have removed it; a replaced generation is
    /// never touched by an old completion.
    pub(crate) fn confirm_page_close(&self, pending: &PendingPageClose) -> Result<(), SessionError> {
        let mut state = self.state()?;
        let Some(lease) = state.leases.get_mut(pending.lease.lease_ref.as_str()) else { return Ok(()); };
        if lease.lease != pending.lease { return Err(SessionError::LeaseUnavailable); }
        let Some(page) = lease.pages.get(pending.page.page.page_ref.as_str()) else { return Ok(()); };
        if !page.closing || page.page != pending.page.page
            || page.browser_instance_id != pending.page.browser_instance_id
            || !Arc::ptr_eq(&page.command_lock, &pending.page.command_lock)
        { return Err(SessionError::PageUnavailable); }
        lease.pages.remove(pending.page.page.page_ref.as_str());
        Ok(())
    }

    pub(crate) fn commit_ready_meta(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
        page: &BrowserServicePageRef,
        meta: BackendPageMeta,
        advance_document_generation: bool,
        now_unix_ms: u64,
    ) -> Result<u64, SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        let mut state = self.state()?;
        validate_active_lease(&state, &owner, lease, now_unix_ms)?;
        let entry = state
            .leases
            .get_mut(lease.lease_ref.as_str())
            .and_then(|entry| entry.pages.get_mut(page.page_ref.as_str()))
            .filter(|entry| entry.page == *page)
            .ok_or(SessionError::PageUnavailable)?;
        if entry.closing {
            return Err(SessionError::LeaseClosing);
        }
        if !meta.ready {
            return Err(SessionError::InvalidInput);
        }
        if entry.document_generation == 0 || advance_document_generation {
            entry.document_generation = next_generation(entry.document_generation)?;
        }
        entry.last_meta = Some(meta);
        Ok(entry.document_generation)
    }

    pub(crate) fn commit_zoom_percent(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
        page: &BrowserServicePageRef,
        zoom_percent: u16,
        now_unix_ms: u64,
    ) -> Result<(), SessionError> {
        if !(25..=500).contains(&zoom_percent) {
            return Err(SessionError::InvalidInput);
        }
        let owner = SessionOwner::from_caller(caller)?;
        let mut state = self.state()?;
        validate_active_lease(&state, &owner, lease, now_unix_ms)?;
        let entry = state
            .leases
            .get_mut(lease.lease_ref.as_str())
            .and_then(|entry| entry.pages.get_mut(page.page_ref.as_str()))
            .filter(|entry| entry.page == *page)
            .ok_or(SessionError::PageUnavailable)?;
        if entry.closing {
            return Err(SessionError::LeaseClosing);
        }
        entry.zoom_percent = zoom_percent;
        Ok(())
    }

    fn state(&self) -> Result<std::sync::MutexGuard<'_, SessionsState>, SessionError> {
        self.inner
            .lock()
            .map_err(|_| SessionError::StateUnavailable)
    }
}

impl PageOpenReservation<'_> {
    pub(super) fn attach_surface(&self, browser_instance_id: &str) -> Result<(), SessionError> {
        if browser_instance_id.is_empty() || browser_instance_id.len() > 128 {
            return Err(SessionError::InvalidInput);
        }
        let mut state = self.sessions.state()?;
        let pending = self.entry(&mut state)?.pending_opens.get_mut(&self.sequence);
        match pending {
            Some(PendingOpen::Creating(id @ None)) => {
                *id = Some(browser_instance_id.to_owned());
                Ok(())
            }
            _ => Err(SessionError::StateUnavailable),
        }
    }

    pub(super) fn require_active(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        now_unix_ms: u64,
    ) -> Result<(), SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        let state = self.sessions.state()?;
        validate_active_lease(&state, &owner, &self.lease, now_unix_ms)?;
        match state.leases.get(self.lease.lease_ref.as_str())
            .and_then(|entry| entry.pending_opens.get(&self.sequence))
        {
            Some(PendingOpen::Creating(Some(_))) => Ok(()),
            _ => Err(SessionError::StateUnavailable),
        }
    }

    pub(super) fn bind_page(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        browser_instance_id: &str,
        now_unix_ms: u64,
    ) -> Result<PendingPageReadiness<'_>, SessionError> {
        let owner = SessionOwner::from_caller(caller)?;
        let mut state = self.sessions.state()?;
        validate_active_lease(&state, &owner, &self.lease, now_unix_ms)?;
        let entry = self.entry(&mut state)?;
        if !matches!(entry.pending_opens.get(&self.sequence),
            Some(PendingOpen::Creating(Some(id))) if id == browser_instance_id)
        {
            return Err(SessionError::StateUnavailable);
        }
        let page_id = format!("browser-page-{}-{:016x}", self.sessions.process_nonce, self.sequence);
        let page = BrowserServicePageRef {
            page_ref: BrowserServicePageId::new(page_id.clone())
                .map_err(|_| SessionError::GenerationExhausted)?,
            generation: BrowserServiceGeneration::new(self.sequence)
                .map_err(|_| SessionError::GenerationExhausted)?,
        };
        entry.pending_opens.remove(&self.sequence);
        entry.pages.insert(page_id, PageEntry {
            page: page.clone(),
            browser_instance_id: browser_instance_id.to_owned(),
            command_lock: Arc::new(tokio::sync::Mutex::new(())),
            document_generation: 0,
            last_meta: None,
            zoom_percent: 100,
            closing: false,
        });
        Ok(PendingPageReadiness { sessions: self.sessions, lease: self.lease.clone(), page, finished: false })
    }

    pub(super) fn clear_after_close(&self) -> Result<(), SessionError> {
        let mut state = self.sessions.state()?;
        self.entry(&mut state)?.pending_opens.remove(&self.sequence);
        Ok(())
    }

    fn entry<'a>(&self, state: &'a mut SessionsState) -> Result<&'a mut LeaseEntry, SessionError> {
        state.leases.get_mut(self.lease.lease_ref.as_str())
            .filter(|entry| entry.lease == self.lease)
            .ok_or(SessionError::LeaseUnavailable)
    }
}

impl Drop for PageOpenReservation<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.sessions.state()
            && let Ok(entry) = self.entry(&mut state)
            && let Some(pending) = entry.pending_opens.remove(&self.sequence)
        {
            match pending {
                PendingOpen::Creating(None) => {}
                PendingOpen::Creating(Some(id)) | PendingOpen::Closing(id) => {
                    entry.closing = true;
                    entry.pending_opens.insert(self.sequence, PendingOpen::Closing(id));
                }
            }
        }
    }
}

impl PendingPageReadiness<'_> {
    pub(super) fn page(&self) -> &BrowserServicePageRef { &self.page }

    pub(super) fn finish(mut self) -> BrowserServicePageRef {
        self.finished = true;
        self.page.clone()
    }
}

impl Drop for PendingPageReadiness<'_> {
    fn drop(&mut self) {
        if !self.finished && let Ok(mut state) = self.sessions.state()
            && let Some(lease) = state.leases.get_mut(self.lease.lease_ref.as_str())
                .filter(|lease| lease.lease == self.lease)
            && let Some(page) = lease.pages.get_mut(self.page.page_ref.as_str())
                .filter(|page| page.page == self.page)
        {
            page.closing = true;
        }
    }
}

fn validate_page_open_slot(
    state: &SessionsState,
    owner: &SessionOwner,
    lease: &BrowserServiceLeaseRef,
    now_unix_ms: u64,
) -> Result<(), SessionError> {
    validate_active_lease(state, owner, lease, now_unix_ms)?;
    if state
        .leases
        .get(lease.lease_ref.as_str())
        .is_some_and(|entry| entry.pages.len() + entry.pending_opens.len() >= MAX_PAGES_PER_LEASE)
    {
        return Err(SessionError::CapacityReached);
    }
    Ok(())
}

fn validate_active_lease(
    state: &SessionsState,
    owner: &SessionOwner,
    lease: &BrowserServiceLeaseRef,
    now_unix_ms: u64,
) -> Result<(), SessionError> {
    if now_unix_ms == 0 {
        return Err(SessionError::InvalidInput);
    }
    lease.validate().map_err(|_| SessionError::InvalidInput)?;
    let entry = state
        .leases
        .get(lease.lease_ref.as_str())
        .ok_or(SessionError::LeaseUnavailable)?;
    if &entry.owner != owner || entry.lease != *lease {
        return Err(SessionError::LeaseUnavailable);
    }
    if entry.closing {
        return Err(SessionError::LeaseClosing);
    }
    if now_unix_ms > entry.expires_at_unix_ms {
        return Err(SessionError::LeaseExpired);
    }
    Ok(())
}

fn lease_snapshot(entry: &LeaseEntry) -> BrowserServiceLeaseSnapshot {
    BrowserServiceLeaseSnapshot {
        lease: entry.lease.clone(),
        pages: entry.pages.values().map(|page| page.page.clone()).collect(),
        expires_at_unix_ms: entry.expires_at_unix_ms,
    }
}

fn begin_release(state: &mut SessionsState, lease_id: &str) -> Result<ReleaseState, SessionError> {
    let entry = state
        .leases
        .get_mut(lease_id)
        .ok_or(SessionError::LeaseUnavailable)?;
    entry.closing = true;
    Ok(ReleaseState {
        lease: entry.lease.clone(),
        already_released: false,
        pages: entry
            .pages
            .values()
            .map(|page| ReleasedPage {
                page: page.page.clone(),
                browser_instance_id: page.browser_instance_id.clone(),
                command_lock: Arc::clone(&page.command_lock),
            })
            .collect(),
    })
}

fn finish_release(state: &mut SessionsState, lease_id: &str) -> Result<(), SessionError> {
    let entry = state
        .leases
        .remove(lease_id)
        .ok_or(SessionError::LeaseUnavailable)?;
    state.owner_leases.remove(&entry.owner);
    let sequence = state.next_lease;
    state.released.insert(
        lease_id.to_owned(),
        ReleasedMarker {
            owner: entry.owner,
            lease: entry.lease,
            sequence,
        },
    );
    trim_released(state);
    Ok(())
}

fn released_page(entry: PageEntry) -> ReleasedPage {
    ReleasedPage {
        page: entry.page,
        browser_instance_id: entry.browser_instance_id,
        command_lock: entry.command_lock,
    }
}

fn trim_released(state: &mut SessionsState) {
    while state.released.len() > MAX_RELEASED_MARKERS {
        let Some(oldest) = state
            .released
            .iter()
            .min_by_key(|(_, marker)| marker.sequence)
            .map(|(lease_id, _)| lease_id.clone())
        else {
            break;
        };
        state.released.remove(&oldest);
    }
}

fn next_generation(current: u64) -> Result<u64, SessionError> {
    current
        .checked_add(1)
        .ok_or(SessionError::GenerationExhausted)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::browser_service::admission::{
        BrowserServiceAdmissionIssuer, BrowserServiceAuthenticatedCaller,
        BrowserServiceCommandSlice,
    };
    use yichen_contracts::{
        BrowserServiceCallerAuthorityRef, BrowserServiceOperationCorrelationRef,
    };

    pub(in crate::browser_service) fn caller(
        namespace: &str,
        subject: &str,
        correlation: &str,
        generation: u64,
    ) -> BrowserServiceAdmittedCaller {
        let issuer = BrowserServiceAdmissionIssuer::default();
        let authorization = issuer.issue(
            BrowserServiceAuthenticatedCaller::from_test_parts(
                namespace,
                subject,
                correlation,
                generation,
            )
            .expect("authenticated caller"),
            BrowserServiceCommandSlice::Acquire,
        );
        let claim = BrowserServiceCallerAuthorityRef {
            authority_namespace: namespace.to_owned(),
            subject_ref: subject.to_owned(),
            correlation_ref: BrowserServiceOperationCorrelationRef::new(correlation)
                .expect("correlation"),
            generation: BrowserServiceGeneration::new(generation).expect("generation"),
        };
        issuer
            .admit(&authorization, &claim, BrowserServiceCommandSlice::Acquire)
            .expect("admitted caller")
    }

    pub(in crate::browser_service) fn ready_meta(token: &str) -> BackendPageMeta {
        BackendPageMeta {
            document_token: token.to_owned(),
            url: "https://example.com".to_owned(),
            title: "Example".to_owned(),
            ready_state: "complete".to_owned(),
            ready: true,
            viewport_width_px: 800,
            viewport_height_px: 600,
            device_scale_milli: 1_000,
            scroll_x_px: 0,
            scroll_y_px: 0,
        }
    }

    fn sessions(nonce: &str) -> BrowserServiceSessions {
        BrowserServiceSessions::new(nonce).expect("sessions")
    }

    #[test]
    fn native_beichen_sidebar_lease_cannot_cross_pool_session_or_generation() {
        let sessions = sessions("native-conversation");
        let current = super::super::conversation_scope::test_native_beichen_scope("261113134256", 7);
        let later = super::super::conversation_scope::test_native_beichen_scope("261113134256", 8);
        let other = super::super::conversation_scope::test_native_beichen_scope("261113134257", 7);
        let correlation = BrowserServiceOperationCorrelationRef::new("acquire-op").unwrap();
        let issuer = BrowserServiceAdmissionIssuer::default();
        let identity = BrowserServiceAuthenticatedCaller::from_conversation_adapter(current.clone(), correlation.clone()).unwrap();
        let grant = issuer.issue(identity, BrowserServiceCommandSlice::Acquire);
        let claim = current.claim(correlation.clone()).unwrap();
        let admitted = issuer.admit(&grant, &claim, BrowserServiceCommandSlice::Acquire).unwrap();
        let lease = sessions.acquire(&admitted, 1_000, 10_000).unwrap().lease;
        let page_id = "chat-browser-workbench-native";
        let page = sessions.add_page(&admitted, &lease, page_id.into(), 1_001).unwrap();
        let desktop = caller(super::super::admission::BEICHEN_BROWSER_NAMESPACE, "workspace", "acquire-op", 1).claim().clone();
        let workbench = super::super::conversation_scope::test_scope().claim(correlation.clone()).unwrap();
        for foreign in [later.claim(correlation.clone()).unwrap(), other.claim(correlation.clone()).unwrap(), desktop, workbench] {
            assert!(!sessions.lease_belongs_to(&foreign, &lease).unwrap());
        }
        assert_eq!(sessions.local_conversation_page(&claim, page_id).unwrap(), Some((lease.clone(), page)));
        assert!(sessions.lease_belongs_to(&claim, &lease).unwrap());
        sessions.release(&admitted, &lease).unwrap();
        sessions.complete_release(&lease).unwrap();
        assert!(sessions.lease_belongs_to(&claim, &lease).unwrap()); // Reconcile/release uses the original owner.
    }

    #[test]
    fn local_controlled_lookup_derives_original_owner_generation_lease_and_page() {
        let sessions = sessions("b7-process");
        let owner = caller(super::super::admission::BEICHEN_WORKBENCH_BROWSER_NAMESPACE, "original-task", "original-op", 7);
        let lease = sessions.acquire(&owner, 1_000, 10_000).unwrap().lease;
        let id = "beichen-browser-0000000000000001";
        let page = sessions.add_page(&owner, &lease, id.into(), 1_001).unwrap();
        let target = sessions.local_controlled_page(id, BrowserServiceOperationCorrelationRef::new("local-end-op").unwrap()).unwrap().unwrap();
        assert_eq!(target.caller.subject_ref, "original-task");
        assert_eq!(target.caller.generation.get(), 7);
        assert_eq!(target.caller.authority_namespace, super::super::admission::BEICHEN_WORKBENCH_BROWSER_NAMESPACE);
        assert_eq!(target.lease, lease);
        assert_eq!(target.page, page);
        assert_eq!(target.caller.correlation_ref.as_str(), "local-end-op");
        sessions.remove_page(&owner, &lease, &page, 1_002).unwrap();
        assert!(sessions.local_controlled_page(id, BrowserServiceOperationCorrelationRef::new("local-end-again").unwrap()).unwrap().is_none());
    }

    #[test]
    fn local_controlled_lookup_rejects_ordinary_or_wrongly_bound_instances() {
        let sessions = sessions("b7-process");
        let owner = caller("llm.workbench.browser_service", "ordinary-task", "operation", 1);
        let lease = sessions.acquire(&owner, 1_000, 10_000).unwrap().lease;
        let id = "beichen-browser-0000000000000001";
        sessions.add_page(&owner, &lease, id.into(), 1_001).unwrap();
        assert!(matches!(sessions.local_controlled_page(id, BrowserServiceOperationCorrelationRef::new("local-end").unwrap()), Err(SessionError::InvalidInput)));
        assert!(matches!(sessions.local_controlled_page("browser-ordinary", BrowserServiceOperationCorrelationRef::new("local-end").unwrap()), Err(SessionError::InvalidInput)));
    }

    #[test]
    fn failed_single_page_close_keeps_its_binding_and_rejects_new_commands_not_siblings() {
        let sessions = sessions("b7-close-process");
        let owner = caller(super::super::admission::BEICHEN_BROWSER_NAMESPACE, "one-task", "open-op", 1);
        let lease = sessions.acquire(&owner, 1_000, 10_000).unwrap().lease;
        let first = sessions.add_page(&owner, &lease, "beichen-browser-first".into(), 1_001).unwrap();
        let second = sessions.add_page(&owner, &lease, "beichen-browser-second".into(), 1_002).unwrap();
        sessions.begin_page_close(&owner, &lease, &first, "beichen-browser-first", 1_003).unwrap();
        assert!(matches!(sessions.page_command(&owner, &lease, &first, 1_004), Err(SessionError::LeaseClosing)));
        assert!(sessions.page_command(&owner, &lease, &second, 1_004).is_ok());
        assert_eq!(sessions.acquire(&owner, 1_004, 10_000).unwrap().pages.len(), 2);
        let mut pending = sessions.pending_page_closes().unwrap();
        assert_eq!(pending.len(), 1);
        let original = pending.pop().unwrap();
        // A stale completion with a different generation/instance cannot
        // remove a live binding. This models state confirmation, not native IO.
        let stale = PendingPageClose { lease: original.lease.clone(), page: ReleasedPage {
            page: BrowserServicePageRef { page_ref: first.page_ref.clone(), generation: BrowserServiceGeneration::new(first.generation.get() + 1).unwrap() },
            browser_instance_id: "beichen-browser-first".into(), command_lock: Arc::clone(&original.page.command_lock),
        } };
        assert_eq!(sessions.confirm_page_close(&stale), Err(SessionError::PageUnavailable));
        assert!(sessions.page_command(&owner, &lease, &second, 1_005).is_ok());
        sessions.confirm_page_close(&original).unwrap();
        assert!(sessions.pending_page_closes().unwrap().is_empty());
        assert_eq!(sessions.acquire(&owner, 1_006, 10_000).unwrap().pages, vec![second]);
        sessions.confirm_page_close(&original).unwrap();
    }

    #[test]
    fn single_page_cleanup_and_lease_expiry_are_idempotent_without_touching_new_lease() {
        let sessions = sessions("b7-expiry-process");
        let owner = caller(super::super::admission::BEICHEN_BROWSER_NAMESPACE, "one-task", "open-op", 1);
        let lease = sessions.acquire(&owner, 1_000, 10).unwrap().lease;
        let page = sessions.add_page(&owner, &lease, "beichen-browser-old".into(), 1_001).unwrap();
        sessions.begin_page_close(&owner, &lease, &page, "beichen-browser-old", 1_002).unwrap();
        let pending = sessions.pending_page_closes().unwrap().pop().unwrap();
        let expired = sessions.begin_expired(1_011).unwrap();
        assert_eq!(expired.len(), 1);
        sessions.confirm_page_close(&pending).unwrap();
        sessions.complete_release(&lease).unwrap();
        let new_lease = sessions.acquire(&owner, 1_012, 10_000).unwrap().lease;
        let new_page = sessions.add_page(&owner, &new_lease, "beichen-browser-new".into(), 1_013).unwrap();
        sessions.confirm_page_close(&pending).unwrap();
        assert!(sessions.page_command(&owner, &new_lease, &new_page, 1_014).is_ok());
    }

    #[test]
    fn callers_are_isolated_and_correlation_is_not_owner_identity() {
        let sessions = sessions("process-a");
        let first = caller("caller.service", "subject-a", "operation-a", 1);
        let same_owner = caller("caller.service", "subject-a", "operation-b", 1);
        let other = caller("caller.service", "subject-b", "operation-a", 1);
        let acquired = sessions.acquire(&first, 1_000, 10_000).expect("acquire");
        assert_eq!(
            sessions
                .acquire(&same_owner, 1_001, 10_000)
                .expect("idempotent")
                .lease,
            acquired.lease
        );
        assert!(matches!(
            sessions.release(&other, &acquired.lease),
            Err(SessionError::LeaseUnavailable)
        ));
    }

    #[test]
    fn release_is_idempotent_and_removes_pages() {
        let sessions = sessions("process-a");
        let owner = caller("caller.service", "subject-a", "operation-a", 1);
        let lease = sessions
            .acquire(&owner, 1_000, 10_000)
            .expect("acquire")
            .lease;
        sessions
            .add_page(&owner, &lease, "browser-01".to_owned(), 1_001)
            .expect("page");
        let released = sessions.release(&owner, &lease).expect("release");
        assert!(!released.already_released);
        assert_eq!(released.pages.len(), 1);
        assert!(matches!(
            sessions.page_command(&owner, &lease, &released.pages[0].page, 1_002),
            Err(SessionError::LeaseClosing)
        ));
        let retried = sessions.release(&owner, &lease).expect("retry closing");
        assert_eq!(retried.pages.len(), 1);
        sessions.complete_release(&lease).expect("complete");
        assert!(
            sessions
                .release(&owner, &lease)
                .expect("repeat")
                .already_released
        );
        assert_eq!(sessions.cleanup_complete(), Ok(true));
    }

    #[test]
    fn cleanup_is_incomplete_for_active_or_unbound_surfaces() {
        let sessions = sessions("process-cleanup");
        let owner = caller("caller.service", "subject-a", "operation-a", 1);
        let lease = sessions
            .acquire(&owner, 1_000, 10_000)
            .expect("acquire")
            .lease;
        assert_eq!(sessions.cleanup_complete(), Ok(false));
        let reservation = sessions.reserve_page_open(&owner, &lease, 1_001).unwrap();
        reservation.attach_surface("browser-unbound").unwrap();
        let release = sessions.release(&owner, &lease).expect("release");
        assert_eq!(sessions.complete_release(&release.lease), Err(SessionError::CleanupRequired));
        drop(reservation);
        assert_eq!(sessions.cleanup_complete(), Ok(false));
        assert_eq!(sessions.complete_release(&release.lease), Err(SessionError::CleanupRequired));
        sessions
            .confirm_unbound_surface_cleanup("browser-unbound")
            .expect("confirm unbound");
        sessions.complete_release(&release.lease).expect("complete");
        assert_eq!(sessions.cleanup_complete(), Ok(true));
    }

    #[test]
    fn expired_lease_is_not_visible_to_another_caller() {
        let sessions = sessions("process-a");
        let owner = caller("caller.service", "subject-a", "operation-a", 1);
        let other = caller("caller.service", "subject-b", "operation-a", 1);
        let lease = sessions.acquire(&owner, 1_000, 10).expect("acquire").lease;
        assert!(matches!(
            sessions.page_command(
                &other,
                &lease,
                &BrowserServicePageRef {
                    page_ref: BrowserServicePageId::new("browser-page-missing").expect("page"),
                    generation: BrowserServiceGeneration::new(1).expect("generation"),
                },
                2_000
            ),
            Err(SessionError::LeaseUnavailable)
        ));
    }

    #[test]
    fn navigation_advances_document_generation() {
        let sessions = sessions("process-a");
        let owner = caller("caller.service", "subject-a", "operation-a", 1);
        let lease = sessions
            .acquire(&owner, 1_000, 10_000)
            .expect("acquire")
            .lease;
        let page = sessions
            .add_page(&owner, &lease, "browser-01".to_owned(), 1_001)
            .expect("page");
        assert_eq!(
            sessions
                .commit_ready_meta(
                    &owner,
                    &lease,
                    &page,
                    ready_meta("doc-first0000"),
                    false,
                    1_002
                )
                .expect("open"),
            1
        );
        assert_eq!(
            sessions
                .commit_ready_meta(
                    &owner,
                    &lease,
                    &page,
                    ready_meta("doc-second000"),
                    true,
                    1_003
                )
                .expect("navigate"),
            2
        );
        assert_eq!(
            sessions
                .page_command(&owner, &lease, &page, 1_004)
                .expect("page")
                .document_generation,
            2
        );
    }

    #[test]
    fn page_remains_owned_until_close_commit_removes_it() {
        let sessions = sessions("process-close");
        let owner = caller("caller.service", "subject-a", "operation-a", 1);
        let lease = sessions
            .acquire(&owner, 1_000, 10_000)
            .expect("acquire")
            .lease;
        let page = sessions
            .add_page(&owner, &lease, "browser-close-01".to_owned(), 1_001)
            .expect("page");

        // A failed physical close does not call remove_page, so ownership and
        // its command lock remain available for a retry.
        assert!(sessions.page_command(&owner, &lease, &page, 1_002).is_ok());
        sessions
            .remove_page(&owner, &lease, &page, 1_003)
            .expect("close commit");
        assert!(matches!(
            sessions.page_command(&owner, &lease, &page, 1_004),
            Err(SessionError::PageUnavailable)
        ));
    }

    #[test]
    fn stale_process_lease_cannot_admit_a_new_page_after_rebuild() {
        let old_runtime = sessions("before-rebuild");
        let current = sessions("after-rebuild");
        let owner = caller("caller.service", "subject-a", "operation-a", 1);
        let old_lease = old_runtime.acquire(&owner, 1_000, 10_000).unwrap().lease;
        let new_lease = current.acquire(&owner, 1_000, 10_000).unwrap().lease;
        assert_eq!(old_lease.generation, new_lease.generation);
        assert_eq!(
            current.require_page_open_slot(&owner, &old_lease, 1_001),
            Err(SessionError::LeaseUnavailable)
        );
        assert_eq!(
            current.require_page_open_slot(&owner, &new_lease, 1_001),
            Ok(())
        );
        for index in 0..MAX_PAGES_PER_LEASE {
            current
                .add_page(&owner, &new_lease, format!("surface-{index}"), 1_001)
                .unwrap();
        }
        assert_eq!(
            current.require_page_open_slot(&owner, &new_lease, 1_001),
            Err(SessionError::CapacityReached)
        );
    }

    #[test]
    fn caller_lease_and_page_generations_are_exact_fences() {
        let sessions = sessions("process-a");
        let owner = caller("caller.service", "subject-a", "operation-a", 1);
        let stale_owner = caller("caller.service", "subject-a", "operation-b", 2);
        let lease = sessions
            .acquire(&owner, 1_000, 10_000)
            .expect("acquire")
            .lease;
        let page = sessions
            .add_page(&owner, &lease, "browser-01".to_owned(), 1_001)
            .expect("page");

        let stale_lease = BrowserServiceLeaseRef {
            lease_ref: lease.lease_ref.clone(),
            generation: BrowserServiceGeneration::new(lease.generation.get() + 1)
                .expect("generation"),
        };
        assert!(matches!(
            sessions.page_command(&owner, &stale_lease, &page, 1_002),
            Err(SessionError::LeaseUnavailable)
        ));
        assert!(matches!(
            sessions.page_command(&stale_owner, &lease, &page, 1_002),
            Err(SessionError::LeaseUnavailable)
        ));

        let stale_page = BrowserServicePageRef {
            page_ref: page.page_ref.clone(),
            generation: BrowserServiceGeneration::new(page.generation.get() + 1)
                .expect("generation"),
        };
        assert!(matches!(
            sessions.page_command(&owner, &lease, &stale_page, 1_002),
            Err(SessionError::PageUnavailable)
        ));

        sessions.release(&owner, &lease).expect("begin release");
        sessions.complete_release(&lease).expect("complete release");
        assert!(matches!(
            sessions.page_command(&owner, &lease, &page, 1_003),
            Err(SessionError::LeaseUnavailable)
        ));
    }

    #[test]
    fn global_expiry_cleanup_frees_capacity() {
        let sessions = sessions("process-a");
        for index in 0..MAX_ACTIVE_LEASES {
            sessions
                .acquire(
                    &caller(
                        "caller.service",
                        &format!("subject-{index}"),
                        "operation",
                        1,
                    ),
                    1_000,
                    1,
                )
                .expect("fill capacity");
        }
        let expired = sessions.begin_expired(2_000).expect("begin cleanup");
        assert_eq!(expired.len(), MAX_ACTIVE_LEASES);
        assert!(matches!(
            sessions.acquire(
                &caller("caller.service", "new", "operation", 1),
                2_000,
                1_000,
            ),
            Err(SessionError::CapacityReached)
        ));
        for release in expired {
            sessions
                .complete_release(&release.lease)
                .expect("complete cleanup");
        }
        sessions
            .acquire(
                &caller("caller.service", "new", "operation", 1),
                2_000,
                1_000,
            )
            .expect("capacity released");
    }

    #[test]
    fn unbound_surface_cleanup_is_retained_until_confirmed() {
        let sessions = BrowserServiceSessions::new("process-a").expect("sessions");
        let owner = caller("caller.service", "subject-a", "operation-a", 1);
        let lease = sessions.acquire(&owner, 1_000, 100).unwrap().lease;
        let reservation = sessions.reserve_page_open(&owner, &lease, 1_001).unwrap();
        reservation.attach_surface("browser-orphan-01").unwrap();
        drop(reservation);
        assert_eq!(
            sessions
                .unbound_surface_cleanups()
                .expect("list pending cleanup"),
            vec!["browser-orphan-01".to_owned()]
        );

        // Merely observing the obligation cannot discard it.
        assert_eq!(
            sessions
                .unbound_surface_cleanups()
                .expect("list pending cleanup again"),
            vec!["browser-orphan-01".to_owned()]
        );
        sessions
            .confirm_unbound_surface_cleanup("browser-orphan-01")
            .expect("confirm cleanup");
        assert!(
            sessions
                .unbound_surface_cleanups()
                .expect("list confirmed cleanup")
                .is_empty()
        );
        sessions.confirm_unbound_surface_cleanup("browser-orphan-01").unwrap();
        sessions.complete_release(&lease).unwrap();
        let next = sessions.acquire(&owner, 1_002, 100).unwrap().lease;
        sessions.confirm_unbound_surface_cleanup("browser-orphan-01").unwrap();
        sessions.complete_release(&lease).unwrap();
        assert_eq!(sessions.snapshot(&owner, &next, 1_003).unwrap().lease, next);
    }

    #[test]
    fn pending_opens_use_real_page_capacity_and_abandonment_keeps_original_binding() {
        let sessions = sessions("process-open-capacity");
        let owner = caller("caller.service", "subject-a", "operation-a", 1);
        let lease = sessions.acquire(&owner, 1_000, 100).unwrap().lease;
        let mut pending = (0..MAX_PAGES_PER_LEASE)
            .map(|_| sessions.reserve_page_open(&owner, &lease, 1_001).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(sessions.require_page_open_slot(&owner, &lease, 1_001), Err(SessionError::CapacityReached));
        drop(pending.pop().unwrap()); // No surface was queued.
        let last = sessions.reserve_page_open(&owner, &lease, 1_001).unwrap();
        last.attach_surface("browser-open-01").unwrap();
        let bound = last.bind_page(&owner, "browser-open-01", 1_001).unwrap();
        let page = bound.page().clone();
        assert_eq!(sessions.require_page_open_slot(&owner, &lease, 1_001), Err(SessionError::CapacityReached));
        drop(bound); // Caller dropped after native create, before publication.
        assert!(matches!(sessions.page_command(&owner, &lease, &page, 1_002), Err(SessionError::LeaseClosing)));
        let cleanup = sessions.pending_page_closes().unwrap().pop().unwrap();
        assert_eq!(cleanup.page.page, page);
        assert_eq!(cleanup.page.browser_instance_id, "browser-open-01");
        sessions.confirm_page_close(&cleanup).unwrap();
        assert!(sessions.require_page_open_slot(&owner, &lease, 1_002).is_ok());
    }

    #[test]
    fn process_nonce_prevents_restart_id_aliasing() {
        let owner = caller("caller.service", "subject-a", "operation", 1);
        let first = sessions("restart-a")
            .acquire(&owner, 1_000, 1_000)
            .expect("first")
            .lease;
        let second = sessions("restart-b")
            .acquire(&owner, 1_000, 1_000)
            .expect("second")
            .lease;
        assert_ne!(first.lease_ref, second.lease_ref);
    }
}
