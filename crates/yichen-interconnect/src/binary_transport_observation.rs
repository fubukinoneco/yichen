//! Qualified transport facts only. No journal, authorization, retry or spawn.
use super::{BinaryDataError, BinaryRangeActivity};
use std::sync::{Arc, Mutex, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

static NEXT_EVENT: AtomicU64 = AtomicU64::new(1);

/// Process-local occurrence order, never a wire grant or persisted clock.
/// Delayed delivery/attach retains this original event rather than numbering it again.
#[derive(Clone, Copy)]
pub struct BinaryRangeTransportEvent {
    observed_at: SystemTime,
    sequence: u64,
}

impl BinaryRangeTransportEvent {
    pub fn observe_at(observed_at: SystemTime) -> Option<Self> {
        let sequence = NEXT_EVENT.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |next| next.checked_add(1)).ok()?;
        Some(Self { observed_at, sequence })
    }
    pub fn observe_now() -> Option<Self> { Self::observe_at(SystemTime::now()) }
    pub fn observed_at(&self) -> SystemTime { self.observed_at }
    pub fn sequence(&self) -> u64 { self.sequence }
}

/// One already-authorized range's local observer. Implementations must only
/// record short RAM facts; blocking tails retain the original activity Arc.
pub trait BinaryRangeTransportObserver: Send + Sync + 'static {
    fn interrupted(&self, event: BinaryRangeTransportEvent);
}

pub(super) struct ConnectionObservation {
    stopped: Option<Arc<AtomicBool>>,
    state: Mutex<ConnectionState>,
}
#[derive(Default)]
struct ConnectionState {
    lost_at: Option<BinaryRangeTransportEvent>,
    ranges: Vec<Weak<RangeObservationState>>,
}

pub(super) struct RangeTransportObservation(Arc<RangeObservationState>);
struct RangeObservationState {
    connection: Arc<ConnectionObservation>,
    accepted: Mutex<Option<AcceptedRange>>,
    settled: AtomicBool,
    observed: AtomicBool,
    waiting_network: AtomicBool,
}
struct AcceptedRange {
    observer: Arc<dyn BinaryRangeTransportObserver>,
    _activity: Option<Arc<dyn BinaryRangeActivity>>,
    network_completed_at: Option<u64>,
}

impl ConnectionObservation {
    pub(super) fn new(stopped: Option<Arc<AtomicBool>>) -> Arc<Self> {
        Arc::new(Self { stopped, state: Mutex::new(ConnectionState::default()) })
    }

    fn is_stopped(&self) -> bool {
        self.stopped.as_ref().is_some_and(|stop| stop.load(Ordering::Acquire))
    }

    pub(super) fn range(self: &Arc<Self>) -> RangeTransportObservation {
        let range = Arc::new(RangeObservationState {
            connection: Arc::clone(self), accepted: Mutex::new(None),
            settled: AtomicBool::new(false), observed: AtomicBool::new(false),
            waiting_network: AtomicBool::new(false),
        });
        if let Ok(mut state) = self.state.lock() {
            state.ranges.retain(|range| range.strong_count() != 0);
            state.ranges.push(Arc::downgrade(&range));
        }
        RangeTransportObservation(range)
    }

    /// EOF affects only qualified unfinished ranges in this connection, never
    /// another socket/device or a normal idle/owner-stop boundary.
    pub(super) fn lost(&self, observed_at: SystemTime) {
        if self.is_stopped() { return; }
        let Some(event) = BinaryRangeTransportEvent::observe_at(observed_at) else { return; };
        let ranges = {
            let Ok(mut state) = self.state.lock() else { return; };
            let at = *state.lost_at.get_or_insert(event);
            state.ranges.iter().filter_map(Weak::upgrade).map(|range| (range, at)).collect::<Vec<_>>()
        };
        for (range, at) in ranges { range.interrupted(at); }
    }

    fn loss(&self) -> Option<BinaryRangeTransportEvent> {
        if self.is_stopped() { return None; }
        self.state.lock().ok().and_then(|state| state.lost_at)
    }
}

impl RangeObservationState {
    fn interrupted(&self, event: BinaryRangeTransportEvent) {
        if self.settled.load(Ordering::Acquire) || self.connection.is_stopped() { return; }
        let Ok(accepted) = self.accepted.lock() else { return; };
        let Some(accepted) = accepted.as_ref() else { return; };
        if accepted.network_completed_at.is_some_and(|at| event.sequence() > at) { return; }
        if !self.observed.swap(true, Ordering::AcqRel) {
            accepted.observer.interrupted(event);
        }
    }
}

impl RangeTransportObservation {
    pub(super) fn attach(&self, observer: Option<Arc<dyn BinaryRangeTransportObserver>>,
        activity: Option<Arc<dyn BinaryRangeActivity>>) {
        if let Some(observer) = observer && let Ok(mut accepted) = self.0.accepted.lock() {
            *accepted = Some(AcceptedRange { observer, _activity: activity, network_completed_at: None });
        }
        if let Some(at) = self.0.connection.loss() { self.0.interrupted(at); }
    }
    pub(super) fn waiting_network(&self, waiting: bool) {
        self.0.waiting_network.store(waiting, Ordering::Release);
    }
    /// H2 accepted the entire send, not a receiver-save or coverage ACK. The
    /// domain/activity tail remains alive; only later connection EOF is ignored.
    pub(super) fn network_complete(&self) {
        let Ok(mut accepted) = self.0.accepted.lock() else { return; };
        if let Some(accepted) = accepted.as_mut()
            && let Some(event) = BinaryRangeTransportEvent::observe_now() {
            accepted.network_completed_at.get_or_insert(event.sequence());
        }
    }
    pub(super) fn network_result<T>(&self, result: Result<T, BinaryDataError>) -> Result<T, BinaryDataError> {
        self.waiting_network(false);
        if matches!(result, Err(BinaryDataError::TransportInterrupted))
            && let Some(event) = BinaryRangeTransportEvent::observe_now() {
            self.0.interrupted(event);
        }
        result
    }
    pub(super) fn deadline(&self) {
        if self.0.waiting_network.load(Ordering::Acquire)
            && let Some(event) = BinaryRangeTransportEvent::observe_now() {
            self.0.interrupted(event);
        }
    }
    pub(super) fn settled(&self) { self.0.settled.store(true, Ordering::Release); }
}

impl Drop for RangeTransportObservation {
    fn drop(&mut self) {
        if let Some(at) = self.0.connection.loss() { self.0.interrupted(at); }
    }
}

pub(super) fn h2_error(error: h2::Error) -> BinaryDataError {
    if error.is_io() { BinaryDataError::TransportInterrupted } else { BinaryDataError::Protocol }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Observer(AtomicUsize);
    impl BinaryRangeTransportObserver for Observer {
        fn interrupted(&self, _: BinaryRangeTransportEvent) { self.0.fetch_add(1, Ordering::AcqRel); }
    }

    #[test]
    fn only_qualified_unfinished_ranges_on_the_lost_connection_are_observed() {
        let connection = ConnectionObservation::new(None);
        let other_connection = ConnectionObservation::new(None);
        let observer = Arc::new(Observer::default());
        let other = Arc::new(Observer::default());
        let unfinished = connection.range();
        unfinished.attach(Some(observer.clone()), None);
        let completed = connection.range();
        completed.attach(Some(observer.clone()), None);
        completed.settled();
        let unqualified = connection.range();
        let unrelated = other_connection.range();
        unrelated.attach(Some(other.clone()), None);
        connection.lost(SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(10));
        drop((unfinished, completed, unqualified));
        assert_eq!(observer.0.load(Ordering::Acquire), 1);
        assert_eq!(other.0.load(Ordering::Acquire), 0);
    }

    #[test]
    fn deadlines_local_errors_cancellation_and_owner_stop_do_not_invent_loss() {
        let stopped = Arc::new(AtomicBool::new(false));
        let connection = ConnectionObservation::new(Some(stopped.clone()));
        let observer = Arc::new(Observer::default());
        let local = connection.range();
        local.attach(Some(observer.clone()), None);
        local.deadline();
        assert_eq!(local.network_result::<()>(Err(BinaryDataError::Integrity)), Err(BinaryDataError::Integrity));
        drop(local);
        assert_eq!(observer.0.load(Ordering::Acquire), 0);
        let waiting = connection.range();
        waiting.attach(Some(observer.clone()), None);
        waiting.waiting_network(true);
        waiting.deadline();
        waiting.deadline();
        assert_eq!(observer.0.load(Ordering::Acquire), 1);
        let stopped_range = connection.range();
        stopped_range.attach(Some(observer.clone()), None);
        stopped.store(true, Ordering::Release);
        connection.lost(SystemTime::now());
        stopped_range.waiting_network(true);
        stopped_range.deadline();
        drop((waiting, stopped_range));
        assert_eq!(observer.0.load(Ordering::Acquire), 1);
    }

    #[test]
    fn deadline_decision_retains_activity_until_the_observer_is_dropped() {
        let connection = ConnectionObservation::new(None);
        let observer = Arc::new(Observer::default());
        let activity = Arc::new(());
        let activity_weak = Arc::downgrade(&activity);
        let range = connection.range();
        range.attach(Some(observer.clone()), Some(activity.clone()));
        drop(activity);
        range.waiting_network(true);
        range.deadline();
        assert!(activity_weak.upgrade().is_some());
        drop(range);
        assert!(activity_weak.upgrade().is_none());
        assert_eq!(observer.0.load(Ordering::Acquire), 1);
    }

    #[test]
    fn delayed_attach_keeps_the_original_occurrence_before_a_new_success() {
        struct OrderObserver(Mutex<Vec<u64>>);
        impl BinaryRangeTransportObserver for OrderObserver {
            fn interrupted(&self, event: BinaryRangeTransportEvent) {
                self.0.lock().unwrap().push(event.sequence());
            }
        }
        let connection = ConnectionObservation::new(None);
        let range = connection.range();
        connection.lost(SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(100));
        let original_loss = connection.loss().unwrap();
        let success_on_another_connection = BinaryRangeTransportEvent::observe_now().unwrap();
        let observer = Arc::new(OrderObserver(Mutex::new(Vec::new())));
        range.attach(Some(observer.clone()), None);
        drop(range);
        assert_eq!(*observer.0.lock().unwrap(), vec![original_loss.sequence()]);
        assert!(original_loss.sequence() < success_on_another_connection.sequence(), "attach/Drop must not replace occurrence order");
    }

    #[test]
    fn completed_h2_send_ignores_later_eof_but_retains_the_domain_tail_and_earlier_loss() {
        let connection = ConnectionObservation::new(None);
        let observer = Arc::new(Observer::default());
        let activity = Arc::new(());
        let activity_weak = Arc::downgrade(&activity);
        let range = connection.range();
        range.attach(Some(observer.clone()), Some(activity.clone()));
        drop(activity);
        range.network_complete();
        connection.lost(SystemTime::now());
        assert_eq!(observer.0.load(Ordering::Acquire), 0);
        assert!(activity_weak.upgrade().is_some(), "the unfinished domain tail still owns activity");
        drop(range);
        assert!(activity_weak.upgrade().is_none());
        assert_eq!(observer.0.load(Ordering::Acquire), 0);

        let old_event = BinaryRangeTransportEvent::observe_now().unwrap();
        let late = ConnectionObservation::new(None).range();
        late.attach(Some(observer.clone()), None);
        late.network_complete();
        late.0.interrupted(old_event);
        assert_eq!(observer.0.load(Ordering::Acquire), 1, "an earlier EOF retains its original occurrence when delivered late");
    }
}
