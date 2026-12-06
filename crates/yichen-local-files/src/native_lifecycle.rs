use crate::PostgresLocalFileStore;
use std::{sync::Weak, time::Instant};
use yichen_file_worker::{NativeWorkerLifecycle, NativeWorkerSnapshot};

/// Trusted host lifecycle only. This is not a view, authorization, or a client
/// of the executor and does not keep the persistent store's lease alive.
#[derive(Clone)]
pub struct LocalFileNativeLifecycle {
    pub(crate) worker: Option<NativeWorkerLifecycle>,
    pub(crate) store: Weak<PostgresLocalFileStore>,
}
impl LocalFileNativeLifecycle {
    pub fn request_stop(&self) {
        if let Some(worker) = &self.worker {
            worker.request_stop();
        }
    }
    pub fn actual_exit(&self) -> bool {
        self.worker.as_ref().is_none_or(NativeWorkerLifecycle::actual_exit)
    }
    pub fn snapshot(&self) -> Option<NativeWorkerSnapshot> {
        self.worker.as_ref().map(NativeWorkerLifecycle::snapshot)
    }
    /// Native exit settles native waits; the original FIFO turn additionally
    /// covers its A1/receipt transaction tail. Transfer drain remains external.
    pub fn wait_until_terminal(&self, deadline: Instant) -> bool {
        if self.worker.as_ref().is_some_and(|worker| !worker.wait_stopped_until(deadline)) {
            return false;
        }
        self.store.upgrade().is_none_or(|store| store.ordered_effect_idle())
    }
}
