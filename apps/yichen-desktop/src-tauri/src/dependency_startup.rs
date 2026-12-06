use std::sync::{Arc, OnceLock};

pub(crate) const UNAVAILABLE: &str =
    r#"{"schema_version":1,"unavailable":"maintenance.dependencies.startup_snapshot_unavailable"}"#;

pub(crate) struct StartupDependencyCapture(Arc<OnceLock<Option<String>>>);

impl StartupDependencyCapture {
    pub(crate) fn start(capture: impl FnOnce() -> Option<String> + Send + 'static) -> Self {
        let result = Arc::new(OnceLock::new());
        let worker = Arc::clone(&result);
        if std::thread::Builder::new().name("startup-dependencies".into())
            .spawn(move || { let _ = worker.set(capture()); }).is_err()
        {
            let _ = result.set(Some(UNAVAILABLE.to_owned()));
        }
        Self(result)
    }

    // A backend receives an owned, immutable copy. A late result cannot reconfigure it.
    pub(crate) fn for_backend(&self) -> Option<String> {
        self.0.get().cloned().unwrap_or_else(|| Some(UNAVAILABLE.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::{AtomicUsize, Ordering}, mpsc};
    use std::time::{Duration, Instant};

    fn finished(capture: &StartupDependencyCapture) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while capture.0.get().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(capture.0.get().is_some(), "startup fixture did not finish");
    }

    #[test]
    fn slow_optional_capture_does_not_wait_or_select_development_fallback() {
        let (release, blocked) = mpsc::channel();
        let capture = StartupDependencyCapture::start(move || {
            blocked.recv().unwrap();
            Some("verified ready environment".to_owned())
        });
        let reader = StartupDependencyCapture(Arc::clone(&capture.0));
        let (send, receive) = mpsc::channel();
        let thread = std::thread::spawn(move || { send.send(reader.for_backend()).unwrap(); });
        let early = receive.recv_timeout(Duration::from_secs(2));
        release.send(()).unwrap();
        thread.join().unwrap();
        let frozen = early.expect("backend configuration waited for optional dependency I/O");
        assert_eq!(frozen.as_deref(), Some(UNAVAILABLE));
        finished(&capture);
        assert_eq!(capture.for_backend().as_deref(), Some("verified ready environment"));
        assert_eq!(frozen.as_deref(), Some(UNAVAILABLE));
    }

    #[test]
    fn only_a_completed_genuine_unsealed_capture_returns_none() {
        let capture = StartupDependencyCapture::start(|| None);
        finished(&capture);
        assert_eq!(capture.for_backend(), None);
    }

    #[test]
    fn late_ready_result_is_used_when_a_backend_is_created_after_capture_completes() {
        let (release, blocked) = mpsc::channel();
        let capture = StartupDependencyCapture::start(move || {
            blocked.recv().unwrap();
            Some("ready before the first sidecar configuration".to_owned())
        });
        // Main may retain this handle through unrelated initialization without freezing a value.
        release.send(()).unwrap();
        finished(&capture);
        let backend = capture.for_backend();
        assert_eq!(backend.as_deref(), Some("ready before the first sidecar configuration"));
    }

    #[test]
    fn one_startup_capture_is_not_retried_by_backend_reads() {
        let calls = Arc::new(AtomicUsize::new(0));
        let worker_calls = Arc::clone(&calls);
        let capture = StartupDependencyCapture::start(move || {
            worker_calls.fetch_add(1, Ordering::SeqCst);
            Some(UNAVAILABLE.to_owned())
        });
        finished(&capture);
        for _ in 0..8 { assert_eq!(capture.for_backend().as_deref(), Some(UNAVAILABLE)); }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
