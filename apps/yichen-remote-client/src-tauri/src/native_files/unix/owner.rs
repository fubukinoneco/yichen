use std::{
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use yichen_file_native::NativeError;

use super::super::byte_channel::ByteChannel;
use super::{NativeFileConfig, NativeFiles};
use crate::state::NativeWork;

enum Phase {
    Empty,
    Starting,
    Ready(Arc<NativeFiles>),
    Retiring(Arc<NativeFiles>),
}
struct State {
    closed: bool,
    phase: Phase,
}

/// In-process fd ownership only. Canonical tasks/accepted work remain with the
/// original drivers; display retirement never calls this owner's shutdown.
pub(crate) struct NativeOwner {
    state: Mutex<State>,
    changed: Condvar,
    bulk: Arc<AtomicUsize>,
    binary_tails: Mutex<Vec<BinaryTail>>,
    binary_drain: Mutex<()>,
    scheduler: Mutex<Option<yichen_transfer::SharedTransferScheduler>>,
    receiver_reconnects: super::super::receiver_retirement::ReconnectFacts,
}

pub(crate) struct BulkPermit {
    count: Arc<AtomicUsize>,
}
impl Drop for BulkPermit {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::AcqRel);
    }
}
struct BinaryTail {
    channel: ByteChannel,
    _work: NativeWork,
    _bulk: BulkPermit,
    _original_upload: Option<super::super::workspace_port::source_checkpoint::UploadExecutionLease>,
}

impl Default for NativeOwner {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                closed: false,
                phase: Phase::Empty,
            }),
            changed: Condvar::new(),
            bulk: Arc::default(),
            binary_tails: Mutex::new(Vec::new()),
            binary_drain: Mutex::new(()),
            scheduler: Mutex::new(None),
            receiver_reconnects: Default::default(),
        }
    }
}

impl NativeOwner {
    pub(crate) fn receiver_reconnects(&self) -> super::super::receiver_retirement::ReconnectFacts {
        self.receiver_reconnects.clone()
    }

    pub(crate) fn ready_receiver_files(&self) -> Option<Arc<NativeFiles>> {
        let state = self.state.try_lock().ok()?;
        if state.closed { return None; }
        match &state.phase {
            Phase::Ready(files) if files.available() => Some(files.clone()),
            _ => None,
        }
    }

    pub(crate) fn begin_bulk(&self) -> Result<BulkPermit, &'static str> {
        let state = self.state.lock().map_err(|_| "client.state_unavailable")?;
        if state.closed {
            return Err("client.stopped");
        }
        let limit =
            yichen_transfer::scheduler::SchedulerLimits::default().max_bulk_parallel as usize;
        self.bulk
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < limit).then_some(count + 1)
            })
            .map_err(|_| "remote.control_busy")?;
        Ok(BulkPermit {
            count: self.bulk.clone(),
        })
    }

    pub(crate) fn stop_bulk_admission(&self) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .closed = true;
    }

    pub(crate) fn scheduler(
        &self,
    ) -> Result<yichen_transfer::SharedTransferScheduler, yichen_transfer::core::CoreError> {
        let mut scheduler = self
            .scheduler
            .lock()
            .map_err(|_| yichen_transfer::core::CoreError::StorageUnavailable)?;
        if scheduler.is_none() {
            *scheduler = Some(yichen_transfer::SharedTransferScheduler::new(
                Default::default(),
            )?);
        }
        Ok(scheduler.as_ref().expect("initialized scheduler").clone())
    }

    pub(crate) fn retain_binary_tail(
        &self,
        channel: ByteChannel,
        work: NativeWork,
        bulk: BulkPermit,
    ) {
        self.retain_upload_binary_tail(channel, work, bulk, None);
    }

    pub(crate) fn retain_upload_binary_tail(&self, channel: ByteChannel, work: NativeWork, bulk: BulkPermit,
        original: Option<super::super::workspace_port::source_checkpoint::UploadExecutionLease>) {
        self.binary_tails
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(BinaryTail {
                channel,
                _work: work,
                _bulk: bulk,
                _original_upload: original,
            });
    }

    pub(crate) fn drain_binary_until(&self, deadline: Instant) -> bool {
        let Ok(_drain) = self.binary_drain.try_lock() else {
            return false;
        };
        let tails = std::mem::take(
            &mut *self
                .binary_tails
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        let mut pending = Vec::new();
        for mut tail in tails {
            if !tail.channel.close_until(deadline) {
                pending.push(tail);
            }
        }
        let mut tails = self
            .binary_tails
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        tails.extend(pending);
        tails.is_empty()
    }

    pub(crate) fn acquire(
        &self,
        root: &Path,
        config: NativeFileConfig,
    ) -> Result<Arc<NativeFiles>, NativeError> {
        {
            let mut state = self.state.lock().map_err(|_| NativeError::Unavailable)?;
            if state.closed {
                return Err(NativeError::Unavailable);
            }
            match &state.phase {
                Phase::Ready(files) if files.available() => return Ok(files.clone()),
                Phase::Ready(files) => {
                    state.phase = Phase::Retiring(files.clone());
                    return Err(NativeError::Unavailable);
                }
                Phase::Retiring(files) if files.io_idle() => state.phase = Phase::Empty,
                Phase::Empty => {}
                _ => return Err(NativeError::Unavailable),
            }
            state.phase = Phase::Starting;
        }
        // The state mutex is never held over filesystem startup. A failed old
        // domain remains locked by its real caps; it cannot be silently reused.
        let launched = NativeFiles::launch(root, config);
        let mut state = self.state.lock().map_err(|_| NativeError::Unavailable)?;
        let result = match launched {
            Ok(files) if !state.closed => {
                let files = Arc::new(files);
                state.phase = Phase::Ready(files.clone());
                Ok(files)
            }
            Ok(files) => {
                files.retire();
                state.phase = Phase::Retiring(Arc::new(files));
                Err(NativeError::Unavailable)
            }
            Err(error) => {
                state.phase = Phase::Empty;
                Err(error)
            }
        };
        self.changed.notify_all();
        result
    }

    pub(crate) fn retire_failed(&self, files: &Arc<NativeFiles>) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Phase::Ready(current) = &state.phase
            && Arc::ptr_eq(current, files)
        {
            current.retire();
            state.phase = Phase::Retiring(current.clone());
            self.changed.notify_all();
        }
    }

    pub(crate) fn shutdown_until(&self, deadline: Instant) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.closed = true;
        loop {
            match &state.phase {
                Phase::Empty => return true,
                Phase::Ready(files) | Phase::Retiring(files) => {
                    files.retire();
                    if files.io_idle() {
                        state.phase = Phase::Empty;
                        return true;
                    }
                }
                Phase::Starting => {}
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            // Active synchronous IO has no invented worker lifecycle. Polling
            // is bounded only during the caller's original shutdown deadline.
            state = self
                .changed
                .wait_timeout(state, remaining.min(Duration::from_millis(10)))
                .unwrap_or_else(|error| error.into_inner())
                .0;
        }
    }
}

impl Drop for NativeOwner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        if let Phase::Ready(files) | Phase::Retiring(files) = &state.phase {
            files.retire();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_bulk_limit_and_shutdown_hold_real_permits() {
        let owner = NativeOwner::default();
        let first = owner.begin_bulk().unwrap();
        let second = owner.begin_bulk().unwrap();
        assert!(matches!(owner.begin_bulk(), Err("remote.control_busy")));
        owner.stop_bulk_admission();
        assert!(owner.drain_binary_until(Instant::now()));
        assert_eq!(owner.bulk.load(Ordering::Acquire), 2);
        assert!(matches!(owner.begin_bulk(), Err("client.stopped")));
        drop(first);
        drop(second);
        assert_eq!(owner.bulk.load(Ordering::Acquire), 0);
        assert!(owner.shutdown_until(Instant::now()));
        assert!(matches!(
            owner.acquire(Path::new("never-opened"), NativeFileConfig),
            Err(NativeError::Unavailable)
        ));
    }
}
