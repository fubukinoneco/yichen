//! A task's real range tails, not connection/view count or byte authority.
//! Register and an idle retirement decision share the same short boundary.
use super::{CoreError, lifecycle::MaintenanceState};
use yichen_interconnect::binary_data::{AuthorizedBinaryTransfer, BinaryRangeTransportEvent, BinaryRangeTransportObserver};
use yichen_contracts::{AuthenticatedTransferContext, UnifiedTransferDescriptor};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

#[derive(Default)]
pub(in crate::interconnect_runtime) struct TaskRangeCounter {
    state: Mutex<State>,
    wake: Option<Arc<MaintenanceState>>,
}

#[derive(Default)]
struct State {
    ranges: usize,
    retired: bool,
    context: Option<AuthenticatedTransferContext>,
    context_generation: u64,
    last_success_sequence: u64,
    pending_loss: Option<ObservedRangeLoss>,
}

#[derive(Clone)]
pub(super) struct ObservedRangeLoss {
    pub(super) context: AuthenticatedTransferContext,
    pub(super) descriptor: UnifiedTransferDescriptor,
    pub(super) observed_at_unix_ms: u64,
    pub(super) event_sequence: u64,
}

#[derive(Clone, Copy)]
pub(in crate::interconnect_runtime) struct RangeContextEpoch(u64);

pub(in crate::interconnect_runtime) struct TaskRangeRegistration { counter: Arc<TaskRangeCounter> }
pub(in crate::interconnect_runtime) struct IdleTaskRanges<'a> { state: MutexGuard<'a, State> }

pub(super) struct QualifiedRangeObserver {
    counter: Arc<TaskRangeCounter>,
    epoch: RangeContextEpoch,
    context: AuthenticatedTransferContext,
    descriptor: UnifiedTransferDescriptor,
    stopped: Arc<AtomicBool>,
}

impl QualifiedRangeObserver {
    pub(super) fn new(counter: Arc<TaskRangeCounter>, grant: &AuthorizedBinaryTransfer,
        stopped: Arc<AtomicBool>) -> Result<Self, CoreError> {
        let epoch = counter.observer_epoch(&grant.context)?;
        Ok(Self { counter, epoch, context: grant.context.clone(), descriptor: grant.descriptor.clone(), stopped })
    }
}

impl BinaryRangeTransportObserver for QualifiedRangeObserver {
    fn interrupted(&self, event: BinaryRangeTransportEvent) {
        if self.stopped.load(Ordering::Acquire) { return; }
        self.counter.note_interruption(self.epoch, &self.context, &self.descriptor, event);
    }
}

impl TaskRangeCounter {
    pub(in crate::interconnect_runtime) fn for_receiver_context(context:&AuthenticatedTransferContext)->Self{
        Self {state:Mutex::new(State {context:Some(context.clone()),context_generation:1,..State::default()}),wake:None}
    }
    pub(super) fn for_context(context: &AuthenticatedTransferContext, wake: &Arc<MaintenanceState>) -> Self {
        Self { state: Mutex::new(State { context: Some(context.clone()), context_generation: 1,
            ..State::default() }), wake: Some(Arc::clone(wake)) }
    }

    pub(in crate::interconnect_runtime) fn register(self: &Arc<Self>) -> Result<TaskRangeRegistration, CoreError> {
        let mut state = self.state.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if state.retired { return Err(CoreError::InvalidState); }
        state.ranges = state.ranges.checked_add(1).ok_or(CoreError::LimitExceeded)?;
        Ok(TaskRangeRegistration { counter: Arc::clone(self) })
    }

    /// While held, registration cannot race a current-revision retirement CAS.
    /// No registry/App/global activity lock may be held across that CAS.
    pub(in crate::interconnect_runtime) fn try_idle(&self) -> Result<Option<IdleTaskRanges<'_>>, CoreError> {
        let state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(_) => return Err(CoreError::StorageUnavailable),
        };
        Ok((state.ranges == 0).then_some(IdleTaskRanges { state }))
    }

    pub(super) fn is_retired(&self) -> Result<bool, CoreError> {
        match self.state.try_lock() {
            Ok(state) => Ok(state.retired),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(_) => Err(CoreError::StorageUnavailable),
        }
    }

    pub(in crate::interconnect_runtime) fn observer_epoch(&self, context: &AuthenticatedTransferContext)
        -> Result<RangeContextEpoch, CoreError> {
        let state = self.state.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if state.retired || state.ranges == 0 || state.context.as_ref() != Some(context) {
            return Err(CoreError::Conflict);
        }
        Ok(RangeContextEpoch(state.context_generation))
    }

    /// Qualified network observations never wait for PG, native IO or a task
    /// lock. Active range ownership excludes the longer idle decision fence.
    pub(super) fn note_interruption(&self, epoch: RangeContextEpoch,
        context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        event: BinaryRangeTransportEvent) -> bool {
        let Ok(elapsed) = event.observed_at().duration_since(UNIX_EPOCH) else { return false; };
        let Ok(observed_at_unix_ms) = u64::try_from(elapsed.as_millis()) else { return false; };
        let event_sequence = event.sequence();
        // The observer retains an active registration: an idle PG/CAS fence
        // cannot hold this lock. All competing active operations are short RAM.
        let Ok(mut state) = self.state.lock() else { return false; };
        if state.retired || state.ranges == 0 || state.context_generation != epoch.0
            || state.context.as_ref() != Some(context) || observed_at_unix_ms == 0
            || event_sequence <= state.last_success_sequence {
            return false;
        }
        if state.pending_loss.as_ref().is_none_or(|pending| event_sequence < pending.event_sequence) {
            state.pending_loss = Some(ObservedRangeLoss { context: context.clone(), descriptor: descriptor.clone(),
                observed_at_unix_ms, event_sequence });
        }
        drop(state);
        if let Some(wake) = &self.wake { wake.note_observed_loss(); }
        true
    }

    pub(super) fn note_success(&self, context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
        let event = BinaryRangeTransportEvent::observe_now().ok_or(CoreError::LimitExceeded)?;
        self.note_success_event(context, event)
    }

    fn note_success_event(&self, context: &AuthenticatedTransferContext, event: BinaryRangeTransportEvent)
        -> Result<(), CoreError> {
        let mut state = self.state.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if state.retired || state.ranges == 0 || state.context.as_ref() != Some(context) {
            return Err(CoreError::Conflict);
        }
        state.last_success_sequence = state.last_success_sequence.max(event.sequence());
        if state.pending_loss.as_ref().is_some_and(|loss| loss.event_sequence <= state.last_success_sequence) {
            state.pending_loss = None;
        }
        Ok(())
    }

    pub(super) fn has_pending_loss(&self) -> bool {
        self.state.try_lock().is_ok_and(|state| state.pending_loss.is_some())
    }
}

impl IdleTaskRanges<'_> {
    pub(in crate::interconnect_runtime) fn retire(&mut self) { self.state.retired = true; }
    pub(super) fn pending_loss(&self) -> Option<&ObservedRangeLoss> { self.state.pending_loss.as_ref() }
    pub(super) fn discard_loss(&mut self, expected_sequence: u64) {
        if self.state.pending_loss.as_ref().is_some_and(|loss| loss.event_sequence == expected_sequence) {
            self.state.pending_loss = None;
        }
    }
    pub(super) fn consume_loss_after<T>(&mut self, loss: &ObservedRangeLoss,
        compare_and_swap: impl FnOnce() -> Result<T, CoreError>) -> Result<T, CoreError> {
        if self.state.pending_loss.as_ref().map(|pending| pending.event_sequence) != Some(loss.event_sequence) {
            return Err(CoreError::Conflict);
        }
        let result = compare_and_swap()?;
        self.discard_loss(loss.event_sequence);
        Ok(result)
    }
    pub(super) fn require_no_pending_loss(&self) -> Result<(), CoreError> {
        if self.state.pending_loss.is_some() { Err(CoreError::Conflict) } else { Ok(()) }
    }
    pub(in crate::interconnect_runtime) fn bind_context(&mut self, context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
        self.require_no_pending_loss()?;
        if self.state.context.as_ref() != Some(context) {
            self.state.context_generation = self.state.context_generation.checked_add(1).ok_or(CoreError::LimitExceeded)?;
            self.state.context = Some(context.clone());
        }
        Ok(())
    }
}

impl Drop for TaskRangeRegistration {
    fn drop(&mut self) {
        let mut state = self.counter.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.ranges = state.ranges.saturating_sub(1);
        let pending = state.ranges == 0 && state.pending_loss.is_some();
        drop(state);
        if pending && let Some(wake) = &self.counter.wake { wake.note_observed_loss(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{TransferActor, TransferChecksumAlgorithm, TransferDirection,
        TransferObjectRef, UnifiedTransferIdentity};

    fn binding() -> (AuthenticatedTransferContext, UnifiedTransferDescriptor) {
        let context = AuthenticatedTransferContext { source_id: "source".into(),
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            session_binding: "session".into(), connection_epoch: 1 };
        let descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity { protocol_version: 1, source_id: context.source_id.clone(),
                transfer_id: "task".into(), idempotency_key: "operation".into() },
            direction: TransferDirection::Download,
            source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "source".into(),
                version: "1".into(), binding_generation: 1 },
            sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "sink".into(),
                version: "1".into(), binding_generation: 1 },
            total_bytes: 4, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None,
        };
        context.validate().unwrap();
        descriptor.validate().unwrap();
        (context, descriptor)
    }

    fn event(at: u64) -> BinaryRangeTransportEvent {
        BinaryRangeTransportEvent::observe_at(UNIX_EPOCH + std::time::Duration::from_millis(at)).unwrap()
    }

    #[test]
    fn personal_receiver_active_tail_blocks_retirement_and_normal_close_is_not_offline() {
        let (mut context,_)=binding();
        context.actor=yichen_contracts::TransferActor::TrustedDevice {owner_id:"owner".into(),device_id:"device".into()};
        let counter=Arc::new(TaskRangeCounter::for_receiver_context(&context));
        let range=Arc::new(counter.register().unwrap());let commit_tail=range.clone();
        drop(range);assert!(counter.try_idle().unwrap().is_none(),"network to commit tail remains active");
        drop(commit_tail);let mut idle=counter.try_idle().unwrap().unwrap();
        assert!(idle.pending_loss().is_none(),"normal TLS/view close records no workspace disconnect");
        let mut next=context;next.session_binding="new-original-session".into();next.connection_epoch+=1;
        idle.bind_context(&next).unwrap();idle.retire();drop(idle);
        assert!(matches!(counter.register(),Err(CoreError::InvalidState)));
    }

    #[test]
    fn event_order_not_wall_time_preserves_later_loss_and_failed_cas_keeps_the_hint() {
        let (context, descriptor) = binding();
        for later_loss in [100, 90] {
            let wake = Arc::new(MaintenanceState::default());
            let counter = Arc::new(TaskRangeCounter::for_context(&context, &wake));
            let registration = counter.register().unwrap();
            let epoch = counter.observer_epoch(&context).unwrap();
            assert!(counter.note_interruption(epoch, &context, &descriptor, event(100)));
            counter.note_success(&context).unwrap();
            assert!(!counter.has_pending_loss(), "later success defeats an older loss hint");
            assert!(counter.note_interruption(epoch, &context, &descriptor, event(later_loss)));
            assert!(counter.note_interruption(epoch, &context, &descriptor, event(150)));
            drop(registration);
            let mut idle = counter.try_idle().unwrap().unwrap();
            let loss = idle.pending_loss().unwrap().clone();
            assert_eq!(loss.observed_at_unix_ms, later_loss, "retry cannot move first loss");
            for error in [CoreError::Conflict, CoreError::StorageUnavailable] {
                assert_eq!(idle.consume_loss_after::<()>(&loss, || Err(error)), Err(error));
                assert_eq!(idle.pending_loss().unwrap().event_sequence, loss.event_sequence);
            }
            let mut rotated = context.clone(); rotated.session_binding = "new-session".into();
            rotated.connection_epoch = 2;
            assert_eq!(idle.bind_context(&rotated), Err(CoreError::Conflict));
            idle.consume_loss_after(&loss, || Ok(())).unwrap();
            idle.bind_context(&rotated).unwrap();
            drop(idle);
            let next = counter.register().unwrap();
            assert!(!counter.note_interruption(epoch, &context, &descriptor, event(200)), "old context cannot disconnect the replacement");
            assert!(!counter.has_pending_loss());
            drop(next);
        }
    }

    #[test]
    fn delayed_old_connection_loss_cannot_override_new_success_or_the_first_effective_loss() {
        let (context, descriptor) = binding();
        let wake = Arc::new(MaintenanceState::default());
        let counter = Arc::new(TaskRangeCounter::for_context(&context, &wake));
        let old_range = counter.register().unwrap();
        let new_range = counter.register().unwrap();
        let epoch = counter.observer_epoch(&context).unwrap();
        let old_occurrence = event(100);
        counter.note_success(&context).unwrap();
        assert!(!counter.note_interruption(epoch, &context, &descriptor, old_occurrence), "delivery time cannot renumber old EOF");
        let first_effective_loss = event(120);
        let later_occurrence_with_backwards_utc = event(90);
        assert!(counter.note_interruption(epoch, &context, &descriptor, later_occurrence_with_backwards_utc));
        assert!(counter.note_interruption(epoch, &context, &descriptor, first_effective_loss));
        assert!(!counter.note_interruption(epoch, &context, &descriptor, old_occurrence));
        drop((old_range, new_range));
        let idle = counter.try_idle().unwrap().unwrap();
        let pending = idle.pending_loss().unwrap();
        assert_eq!(pending.event_sequence, first_effective_loss.sequence());
        assert_eq!(pending.observed_at_unix_ms, 120, "earliest effective occurrence, not smallest/delivery UTC");
    }

    #[test]
    fn delayed_success_recording_cannot_erase_a_later_actual_loss() {
        let (context, descriptor) = binding();
        let wake = Arc::new(MaintenanceState::default());
        let counter = Arc::new(TaskRangeCounter::for_context(&context, &wake));
        let range = counter.register().unwrap();
        let epoch = counter.observer_epoch(&context).unwrap();
        let original_success = event(100);
        let later_loss = event(90);
        assert!(counter.note_interruption(epoch, &context, &descriptor, later_loss));
        counter.note_success_event(&context, original_success).unwrap();
        drop(range);
        assert_eq!(counter.try_idle().unwrap().unwrap().pending_loss().unwrap().event_sequence, later_loss.sequence());
    }

    #[test]
    fn normal_owner_stop_is_not_a_network_loss_and_context_matches_the_live_registration() {
        let (context, descriptor) = binding();
        let wake = Arc::new(MaintenanceState::default());
        let counter = Arc::new(TaskRangeCounter::for_context(&context, &wake));
        let registration = counter.register().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let grant = AuthorizedBinaryTransfer { context: context.clone(), descriptor,
            ticket_binding: "ticket".into(), expires_at: UNIX_EPOCH + std::time::Duration::from_secs(10) };
        let observer = QualifiedRangeObserver::new(counter.clone(), &grant, stopped.clone()).unwrap();
        stopped.store(true, Ordering::Release);
        observer.interrupted(event(100));
        assert!(!counter.has_pending_loss());
        let mut other = grant; other.context.session_binding = "another-session".into();
        assert!(matches!(QualifiedRangeObserver::new(counter.clone(), &other, stopped), Err(CoreError::Conflict)));
        drop(registration);
    }

    #[test]
    fn real_callback_tail_outlives_cancellation_and_idle_retirement_blocks_late_registration() {
        let counter = Arc::new(TaskRangeCounter::default());
        let range = Arc::new(counter.register().unwrap());
        let blocking_tail = Arc::clone(&range);
        drop(range);
        assert!(counter.try_idle().unwrap().is_none());
        drop(blocking_tail);
        let mut idle = counter.try_idle().unwrap().unwrap();
        assert!(matches!(counter.state.try_lock(), Err(TryLockError::WouldBlock)));
        idle.retire();
        drop(idle);
        assert!(matches!(counter.register(), Err(CoreError::InvalidState)));
    }

    #[test]
    fn started_range_wins_the_same_boundary_and_no_snapshot_of_zero_authorizes_cleanup() {
        let counter = Arc::new(TaskRangeCounter::default());
        assert!(counter.try_idle().unwrap().is_some());
        let actual = counter.register().unwrap();
        // The previous idle observation is not a cleanup permit.
        assert!(counter.try_idle().unwrap().is_none());
        drop(actual);
        assert!(counter.try_idle().unwrap().is_some());
    }
}
