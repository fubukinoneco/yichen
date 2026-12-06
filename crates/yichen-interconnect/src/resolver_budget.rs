use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_ACTIVE_RESOLVERS: usize = 16;

#[derive(Default)]
pub(super) struct ResolverBudget(AtomicUsize);
pub(super) struct ResolverSlot(Arc<ResolverBudget>);

impl ResolverBudget {
    pub fn acquire(self: &Arc<Self>) -> Option<ResolverSlot> {
        self.0.fetch_update(Ordering::AcqRel, Ordering::Acquire, |active|
            (active < MAX_ACTIVE_RESOLVERS).then_some(active + 1)).ok()?;
        Some(ResolverSlot(self.clone()))
    }
}
impl Drop for ResolverSlot {
    fn drop(&mut self) { self.0.0.fetch_sub(1, Ordering::AcqRel); }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::{Condvar, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use super::*;
    use super::super::{CandidateResolver, begin_candidate_resolution_with_budget};

    #[test]
    fn timeout_retains_live_dns_budget_but_numeric_ip_and_actual_return_remain_usable() {
        let budget = Arc::new(ResolverBudget::default());
        let released = Arc::new((Mutex::new(false), Condvar::new()));
        struct Release(Arc<(Mutex<bool>, Condvar)>);
        impl Drop for Release {
            fn drop(&mut self) {
                *self.0.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
                self.0.1.notify_all();
            }
        }
        let _cleanup = Release(released.clone());
        let (started, observed) = mpsc::channel();
        let (completed, ended) = mpsc::channel();
        let release = released.clone();
        let resolver: CandidateResolver = Arc::new(move |_, port| {
            started.send(()).unwrap();
            let (lock, changed) = &*release;
            let mut state = lock.lock().unwrap();
            while !*state { state = changed.wait(state).unwrap(); }
            completed.send(()).unwrap();
            Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)])
        });
        let candidates = (0..16).map(|id| format!("https://owned-{id}.invalid:443")).collect::<Vec<_>>();
        let (_, errors, pending) = begin_candidate_resolution_with_budget(&candidates, resolver.clone(), &budget);
        assert!(errors.is_empty());
        for _ in 0..16 { observed.recv_timeout(Duration::from_secs(2)).unwrap(); }
        let (_, errors) = pending.finish(Instant::now());
        assert_eq!(errors.len(), 16);
        assert_eq!(budget.0.load(Ordering::Acquire), 16);
        let (numeric, errors, pending) = begin_candidate_resolution_with_budget(
            &["https://another.invalid:443".into(), "https://127.0.0.1:443".into()], resolver.clone(), &budget);
        assert_eq!(numeric.len(), 1);
        assert_eq!(errors.len(), 1);
        assert!(pending.candidate_indexes.is_empty());
        assert_eq!(budget.0.load(Ordering::Acquire), 16);
        *released.0.lock().unwrap() = true;
        released.1.notify_all();
        for _ in 0..16 { ended.recv_timeout(Duration::from_secs(2)).unwrap(); }
        // The callback completion precedes thread-tail slot release; wait for that real boundary.
        let deadline = Instant::now() + Duration::from_secs(2);
        while budget.0.load(Ordering::Acquire) != 0 && Instant::now() < deadline { std::thread::yield_now(); }
        assert_eq!(budget.0.load(Ordering::Acquire), 0);
        let slot = budget.acquire().unwrap();
        drop(slot);
        assert_eq!(budget.0.load(Ordering::Acquire), 0);
    }
}
