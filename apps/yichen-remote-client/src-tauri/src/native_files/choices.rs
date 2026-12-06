use std::{collections::BTreeMap, time::{Duration, Instant}};

use yichen_contracts::TransferActor;

const UNUSED_CHOICE_LIMIT: usize = 32;
const UNUSED_CHOICE_TTL: Duration = Duration::from_secs(600);

/// Constructed from the live native source and authenticated server member.
/// This never comes from a renderer DTO or from a persisted recovery record.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ChoiceScope {
    pub identity_epoch: String,
    pub source_id: String,
    pub source_revision: String,
    pub actor: TransferActor,
    pub storage_owner: String,
    pub session_digest: [u8; 32],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose { UploadSource, DownloadDestination }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChoiceError { Missing, ScopeChanged, PurposeMismatch, Limited, EntropyUnavailable }

impl ChoiceError {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Missing => "client.selection_expired",
            Self::ScopeChanged => "remote.request_context_changed",
            Self::PurposeMismatch => "client.selection_invalid",
            Self::Limited => "transfer.limited",
            Self::EntropyUnavailable => "client.selection_unavailable",
        }
    }
}

impl From<ChoiceError> for yichen_interconnect::client::ClientError {
    fn from(error: ChoiceError) -> Self { error.code().into() }
}

struct Choice<T> { scope: ChoiceScope, purpose: Purpose, expires: Instant, value: T }

/// Only unused native-held choices live here. Taking one transfers its handle
/// to the original operation owner; view disposal never owns accepted work.
pub(super) struct Choices<T> { entries: BTreeMap<String, Choice<T>> }
impl<T> Default for Choices<T> {
    fn default() -> Self { Self { entries: BTreeMap::new() } }
}

impl<T> Choices<T> {
    pub(super) fn insert(&mut self, scope: ChoiceScope, purpose: Purpose, value: T, now: Instant)
        -> Result<String, ChoiceError> {
        self.prune(now);
        // A newly authenticated native scope revokes unused refs only. There
        // are no accepted tasks or canonical states in this map to cancel.
        self.entries.retain(|_, item| item.scope.identity_epoch == scope.identity_epoch
            && (item.scope.source_id != scope.source_id || item.scope == scope));
        if self.entries.len() >= UNUSED_CHOICE_LIMIT { return Err(ChoiceError::Limited); }
        let reference = yichen_interconnect::client::random_hex::<32>().map_err(|_| ChoiceError::EntropyUnavailable)?;
        if self.entries.contains_key(&reference) { return Err(ChoiceError::EntropyUnavailable); }
        let expires = now.checked_add(UNUSED_CHOICE_TTL).ok_or(ChoiceError::Limited)?;
        self.entries.insert(reference.clone(), Choice { scope, purpose, expires, value });
        Ok(reference)
    }

    pub(super) fn take(&mut self, reference: &str, scope: &ChoiceScope, purpose: Purpose, now: Instant)
        -> Result<T, ChoiceError> {
        self.prune(now);
        let item = self.entries.get(reference).ok_or(ChoiceError::Missing)?;
        if &item.scope != scope { return Err(ChoiceError::ScopeChanged); }
        if item.purpose != purpose { return Err(ChoiceError::PurposeMismatch); }
        self.entries.remove(reference).map(|item| item.value).ok_or(ChoiceError::Missing)
    }

    /// Native admission transfers ownership without network or file IO. This
    /// preserves the picker-authenticated scope for the worker's fresh check.
    pub(super) fn take_checked(&mut self, reference: &str, purpose: Purpose, now: Instant,
        check: impl FnOnce(&ChoiceScope) -> bool) -> Result<(ChoiceScope, T), ChoiceError> {
        self.prune(now);
        let item = self.entries.get(reference).ok_or(ChoiceError::Missing)?;
        if item.purpose != purpose { return Err(ChoiceError::PurposeMismatch); }
        if !check(&item.scope) { return Err(ChoiceError::ScopeChanged); }
        self.entries.remove(reference).map(|item| (item.scope, item.value)).ok_or(ChoiceError::Missing)
    }

    /// The caller holds the picker lock across a short, non-IO reservation.
    /// A rejected reservation must leave the unused cap available.
    pub(super) fn take_reserved<R, E: From<ChoiceError>>(&mut self, reference: &str, purpose: Purpose, now: Instant,
        reserve: impl FnOnce(&ChoiceScope) -> Result<R, E>) -> Result<(ChoiceScope, T, R), E> {
        self.prune(now);
        let item = self.entries.get(reference).ok_or(ChoiceError::Missing)?;
        if item.purpose != purpose { return Err(ChoiceError::PurposeMismatch.into()); }
        let reserved = reserve(&item.scope)?;
        let item = self.entries.remove(reference).ok_or(ChoiceError::Missing)?;
        Ok((item.scope, item.value, reserved))
    }

    pub(super) fn release(&mut self, reference: &str, scope: &ChoiceScope) -> Result<(), ChoiceError> {
        if let Some(item) = self.entries.get(reference) {
            if &item.scope != scope { return Err(ChoiceError::ScopeChanged); }
            self.entries.remove(reference);
        }
        Ok(())
    }

    pub(super) fn prune(&mut self, now: Instant) { self.entries.retain(|_, item| item.expires > now); }
    pub(super) fn revoke_source(&mut self, source_id: &str) {
        self.entries.retain(|_, item| item.scope.source_id != source_id);
    }
    pub(super) fn clear(&mut self) { self.entries.clear(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    struct HeldCap(Arc<AtomicUsize>);
    impl Drop for HeldCap {
        fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
    }
    fn scope() -> ChoiceScope {
        ChoiceScope { identity_epoch: "epoch".into(), source_id: "source".into(), source_revision: "revision".into(),
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            storage_owner: "native-owner".into(), session_digest: [1; 32] }
    }

    #[test]
    fn unused_picker_reference_never_crosses_session_source_owner_or_purpose() {
        let now = Instant::now(); let original = scope(); let mut choices = Choices::default();
        let reference = choices.insert(original.clone(), Purpose::UploadSource, 7, now).unwrap();
        let mut changed = original.clone(); changed.session_digest = [2; 32];
        assert_eq!(choices.take(&reference, &changed, Purpose::UploadSource, now), Err(ChoiceError::ScopeChanged));
        changed = original.clone(); changed.source_id = "another-source".into();
        assert_eq!(choices.take(&reference, &changed, Purpose::UploadSource, now), Err(ChoiceError::ScopeChanged));
        changed = original.clone(); changed.identity_epoch = "another-epoch".into();
        assert_eq!(choices.take(&reference, &changed, Purpose::UploadSource, now), Err(ChoiceError::ScopeChanged));
        changed = original.clone(); changed.source_revision = "another-revision".into();
        assert_eq!(choices.take(&reference, &changed, Purpose::UploadSource, now), Err(ChoiceError::ScopeChanged));
        changed = original.clone(); changed.actor = TransferActor::ServerMember {
            member_id: "another-member".into(), device_id: "device".into() };
        assert_eq!(choices.take(&reference, &changed, Purpose::UploadSource, now), Err(ChoiceError::ScopeChanged));
        changed = original.clone(); changed.actor = TransferActor::ServerMember {
            member_id: "member".into(), device_id: "another-device".into() };
        assert_eq!(choices.take(&reference, &changed, Purpose::UploadSource, now), Err(ChoiceError::ScopeChanged));
        changed = original.clone(); changed.storage_owner = "another-owner".into();
        assert_eq!(choices.release(&reference, &changed), Err(ChoiceError::ScopeChanged));
        assert_eq!(choices.take(&reference, &original, Purpose::DownloadDestination, now), Err(ChoiceError::PurposeMismatch));
        let accepted = choices.take(&reference, &original, Purpose::UploadSource, now).unwrap();
        choices.clear(); assert_eq!(accepted, 7);
    }

    #[test]
    fn unused_picker_budget_and_expiry_never_evict_another_live_reference() {
        let now = Instant::now(); let scope = scope(); let mut choices = Choices::default();
        let mut first = String::new();
        for index in 0..UNUSED_CHOICE_LIMIT {
            let reference = choices.insert(scope.clone(), Purpose::DownloadDestination, index, now).unwrap();
            if index == 0 { first = reference; }
        }
        assert_eq!(choices.insert(scope.clone(), Purpose::UploadSource, 99, now), Err(ChoiceError::Limited));
        assert_eq!(choices.take(&first, &scope, Purpose::DownloadDestination, now), Ok(0));
        let expired = choices.insert(scope.clone(), Purpose::UploadSource, 100, now).unwrap();
        assert_eq!(choices.take(&expired, &scope, Purpose::UploadSource, now + UNUSED_CHOICE_TTL), Err(ChoiceError::Missing));
    }

    #[test]
    fn disconnect_revokes_only_that_sources_unused_choices_not_accepted_ownership() {
        let now = Instant::now(); let first = scope(); let mut second = first.clone();
        second.source_id = "another-source".into();
        let mut choices = Choices::default();
        let accepted_ref = choices.insert(first.clone(), Purpose::UploadSource, 11, now).unwrap();
        let accepted = choices.take(&accepted_ref, &first, Purpose::UploadSource, now).unwrap();
        let discarded_ref = choices.insert(first.clone(), Purpose::UploadSource, 12, now).unwrap();
        let retained_ref = choices.insert(second.clone(), Purpose::UploadSource, 13, now).unwrap();
        choices.revoke_source(&first.source_id);
        assert_eq!(choices.take(&discarded_ref, &first, Purpose::UploadSource, now), Err(ChoiceError::Missing));
        assert_eq!(choices.take(&retained_ref, &second, Purpose::UploadSource, now), Ok(13));
        assert_eq!(accepted, 11);
    }

    #[test]
    fn native_admission_moves_both_cap_purposes_before_unused_choice_disposal() {
        let now = Instant::now(); let original = scope();
        for purpose in [Purpose::UploadSource, Purpose::DownloadDestination] {
            let accepted_drops = Arc::new(AtomicUsize::new(0));
            let unused_drops = Arc::new(AtomicUsize::new(0));
            let mut choices = Choices::default();
            let reference = choices.insert(original.clone(), purpose, HeldCap(accepted_drops.clone()), now).unwrap();
            let _unused = choices.insert(original.clone(), purpose, HeldCap(unused_drops.clone()), now).unwrap();
            let (captured_scope, accepted) = choices.take_checked(&reference, purpose, now, |chosen| chosen == &original).unwrap();
            assert!(captured_scope == original);
            choices.revoke_source(&original.source_id);
            choices.clear();
            assert_eq!(unused_drops.load(Ordering::SeqCst), 1);
            assert_eq!(accepted_drops.load(Ordering::SeqCst), 0);
            assert!(matches!(choices.take_checked(&reference, purpose, now, |_| true), Err(ChoiceError::Missing)));
            drop(accepted);
            assert_eq!(accepted_drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn rejected_native_scope_purpose_or_owner_reservation_preserves_unused_cap() {
        let now = Instant::now(); let original = scope();
        let mut choices = Choices::default();
        let reference = choices.insert(original.clone(), Purpose::UploadSource, 23, now).unwrap();
        assert!(matches!(choices.take_checked(&reference, Purpose::UploadSource, now, |_| false), Err(ChoiceError::ScopeChanged)));
        let wrong: Result<(_, _, ()), ChoiceError> = choices.take_reserved(&reference, Purpose::DownloadDestination, now,
            |_| panic!("purpose must be checked before reserving the original owner"));
        assert!(matches!(wrong, Err(ChoiceError::PurposeMismatch)));
        let denied: Result<(_, _, ()), ChoiceError> = choices.take_reserved(&reference, Purpose::UploadSource, now,
            |_| Err(ChoiceError::ScopeChanged));
        assert!(matches!(denied, Err(ChoiceError::ScopeChanged)));
        let limited: Result<(_, _, ()), ChoiceError> = choices.take_reserved(&reference, Purpose::UploadSource, now,
            |_| Err(ChoiceError::Limited));
        assert!(matches!(limited, Err(ChoiceError::Limited)));
        let (captured_scope, cap, reserved): (_, _, u8) = choices.take_reserved::<_, ChoiceError>(
            &reference, Purpose::UploadSource, now, |chosen| {
                assert!(chosen == &original); Ok(7)
            }).unwrap();
        assert!(captured_scope == original);
        choices.clear(); assert_eq!(cap, 23); assert_eq!(reserved, 7);
    }
}
