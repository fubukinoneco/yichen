use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

use tauri::async_runtime::{Receiver, Sender, channel};

const PENDING: u8 = 0;
const READY: u8 = 1;
const FAILED: u8 = 2;

#[derive(Clone)]
pub(super) struct PreparationSignal {
    state: Arc<AtomicU8>,
    sender: Sender<Result<(), String>>,
    author_load_started: Arc<AtomicBool>,
}

pub(super) struct PreparationWait {
    signal: PreparationSignal,
    receiver: Receiver<Result<(), String>>,
    settled: bool,
}

pub(super) fn channel_for_view() -> (PreparationSignal, PreparationWait) {
    let (sender, receiver) = channel(1);
    let signal = PreparationSignal {
        state: Arc::new(AtomicU8::new(PENDING)),
        sender,
        author_load_started: Arc::new(AtomicBool::new(false)),
    };
    let wait = PreparationWait {
        signal: signal.clone(),
        receiver,
        settled: false,
    };
    (signal, wait)
}

impl PreparationSignal {
    pub fn allows_current(&self) -> bool {
        self.state.load(Ordering::Acquire) != FAILED
    }

    pub fn ready(&self) {
        if self
            .state
            .compare_exchange(PENDING, READY, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let _ = self.sender.try_send(Ok(()));
        }
    }

    pub fn author_load_started(&self) {
        self.author_load_started.store(true, Ordering::Release);
    }

    pub fn failed(&self) {
        let original = self.state.swap(FAILED, Ordering::AcqRel);
        if original == PENDING {
            let _ = self
                .sender
                .try_send(Err("component.view_create_failed".into()));
        }
    }
}

impl PreparationWait {
    pub async fn wait(&mut self) -> Result<(), String> {
        // Reuse the client's existing control-request budget for this local
        // display preparation; it does not change a Task or Workbench deadline.
        let budget = yichen_interconnect::ControlPoolLimits::default().request_timeout;
        let result = tokio::time::timeout(budget, self.receiver.recv()).await;
        let result = match result {
            Ok(Some(Ok(()))) if self.signal.allows_current() => Ok(()),
            Ok(Some(Err(error))) => Err(error),
            _ => Err("component.view_create_failed".into()),
        };
        self.settled = result.is_ok();
        if !self.settled {
            self.signal.failed();
        }
        result
    }

    pub fn retire(&self) {
        self.signal.failed();
    }

    /// Query only after the local UI drop has completed. A true result is tied
    /// to the mandatory callback immediately before the sole native Navigate.
    pub fn author_load_never_started(&self) -> bool {
        !self.signal.author_load_started.load(Ordering::Acquire)
    }

    pub fn allows_original_construction_close(&self, local_drop_confirmed: bool) -> bool {
        local_drop_confirmed && self.author_load_never_started()
    }
}

impl Drop for PreparationWait {
    fn drop(&mut self) {
        if !self.settled {
            self.signal.failed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_and_failed_preparations_never_publish_a_success_descriptor() {
        let (signal, mut wait) = channel_for_view();
        assert!(wait.receiver.try_recv().is_err());
        signal.failed();
        signal.ready();
        assert_eq!(
            wait.receiver.try_recv(),
            Ok(Err("component.view_create_failed".into()))
        );
        assert!(!signal.allows_current());
        assert!(wait.receiver.try_recv().is_err());
    }

    #[test]
    fn dropped_waiter_revokes_late_ready_without_replaying_construction() {
        let (signal, wait) = channel_for_view();
        drop(wait);
        signal.ready();
        assert!(!signal.allows_current());
    }

    #[test]
    fn failure_after_ready_does_not_leave_current_authority_live() {
        let (signal, mut wait) = channel_for_view();
        signal.ready();
        signal.failed();
        assert_eq!(wait.receiver.try_recv(), Ok(Ok(())));
        assert!(!signal.allows_current());
        signal.ready();
        assert!(!signal.allows_current());
    }

    #[test]
    fn one_failed_display_does_not_revoke_another_views_preparation() {
        let (first, _first_wait) = channel_for_view();
        let (second, mut second_wait) = channel_for_view();
        first.failed();
        second.ready();
        assert!(!first.allows_current());
        assert!(second.allows_current());
        assert_eq!(second_wait.receiver.try_recv(), Ok(Ok(())));
    }

    #[test]
    fn failed_preparation_does_not_erase_an_already_started_author_load() {
        let (signal, wait) = channel_for_view();
        assert!(wait.author_load_never_started());
        signal.author_load_started();
        signal.failed();
        assert!(!wait.author_load_never_started());
        assert!(!signal.allows_current());
    }

    #[test]
    fn host_close_requires_local_drop_and_positive_never_loaded_evidence() {
        let (signal, wait) = channel_for_view();
        assert!(!wait.allows_original_construction_close(false));
        assert!(wait.allows_original_construction_close(true));
        signal.author_load_started();
        assert!(!wait.allows_original_construction_close(true));
        signal.failed();
        assert!(!wait.allows_original_construction_close(true));
    }
}
