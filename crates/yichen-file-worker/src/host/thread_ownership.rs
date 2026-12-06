use super::*;
use std::{sync::atomic::AtomicUsize, thread::JoinHandle};

// A stuck host pipe is not a native effect. Its thread still consumes this
// budget until it really exits, even after the owned child has been reaped.
const HOST_THREAD_LIMIT: usize = 48;
static HOST_THREADS: AtomicUsize = AtomicUsize::new(0);

#[derive(Default)]
pub(super) struct Counts {
    pub io: AtomicUsize,
    pub supervisor: AtomicUsize,
}

pub(super) struct Ownership {
    counts: Arc<Counts>,
    supervisor: bool,
}

impl Ownership {
    pub fn acquire(core: &Core, supervisor: bool) -> Result<Self, NativeError> {
        HOST_THREADS
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < HOST_THREAD_LIMIT).then_some(n + 1)
            })
            .map_err(|_| NativeError::LimitExceeded)?;
        let counts = core.threads.clone();
        if supervisor {
            counts.supervisor.fetch_add(1, Ordering::AcqRel);
        } else {
            counts.io.fetch_add(1, Ordering::AcqRel);
        }
        Ok(Self { counts, supervisor })
    }
}

impl Drop for Ownership {
    fn drop(&mut self) {
        if self.supervisor {
            self.counts.supervisor.fetch_sub(1, Ordering::AcqRel);
        } else {
            self.counts.io.fetch_sub(1, Ordering::AcqRel);
        }
        HOST_THREADS.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn reap_finished(threads: &mut Vec<JoinHandle<()>>) {
    let mut index = 0;
    while index < threads.len() {
        if threads[index].is_finished() {
            let _ = threads.swap_remove(index).join();
        } else {
            index += 1;
        }
    }
}
