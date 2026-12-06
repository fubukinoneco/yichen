use crate::native_backend::MemberNameSnapshot;
use std::sync::{Arc, Mutex};
use yichen_file_native::NativeError;

#[derive(Default)]
pub(super) struct MemberNameChain(Mutex<State>);

#[derive(Default)]
enum State {
    #[default]
    Pending,
    Capturing,
    Ready(Arc<MemberNameSnapshot>),
    Disabled,
}

impl MemberNameChain {
    pub(super) fn capture_once(&self, capture: impl FnOnce() -> Result<MemberNameSnapshot, NativeError>)
        -> Result<Option<Arc<MemberNameSnapshot>>, NativeError> {
        {
            let Ok(mut state) = self.0.lock() else { return Ok(None); };
            match &*state {
                State::Ready(snapshot) => return Ok(Some(snapshot.clone())),
                // Concurrent same-cursor retries can use the original checked
                // offset immediately, without making a second capture.
                State::Capturing | State::Disabled => return Ok(None),
                State::Pending => *state = State::Capturing,
            }
        }
        let captured = match capture() {
            Ok(snapshot) => Ok(Some(Arc::new(snapshot))),
            Err(NativeError::LimitExceeded | NativeError::Unavailable | NativeError::UnsupportedIdentityProfile) => Ok(None),
            Err(error) => Err(error),
        };
        if let Ok(mut state) = self.0.lock() {
            *state = match &captured {
                Ok(Some(snapshot)) => State::Ready(snapshot.clone()),
                _ => State::Disabled,
            };
        }
        captured
    }

    pub(super) fn disable(&self) {
        let retired = self.0.lock().ok().map(|mut state| std::mem::replace(&mut *state, State::Disabled));
        drop(retired);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_names_over_budget_and_concurrent_same_cursor_only_attempt_once() {
        let chain = MemberNameChain::default();
        let (started, wait) = std::sync::mpsc::sync_channel(0);
        let (release, paused) = std::sync::mpsc::sync_channel(0);
        std::thread::scope(|scope| {
            let chain_ref = &chain;
            let capture = scope.spawn(move || chain_ref.capture_once(|| {
                started.send(()).unwrap();
                paused.recv().unwrap();
                Err(NativeError::LimitExceeded)
            }).unwrap().is_none());
            wait.recv().unwrap();
            assert!(chain.capture_once(|| panic!("concurrent retry cannot capture twice")).unwrap().is_none());
            release.send(()).unwrap();
            assert!(capture.join().unwrap());
        });
        assert!(chain.capture_once(|| panic!("over-budget capture must not retry")).unwrap().is_none());
    }

    #[test]
    fn member_names_preserve_current_qualification_errors() {
        for error in [NativeError::AccessDenied, NativeError::VersionConflict, NativeError::Conflict] {
            let chain = MemberNameChain::default();
            assert_eq!(chain.capture_once(|| Err(error)).err(), Some(error));
            assert!(chain.capture_once(|| panic!("no repeat after a failed capture")).unwrap().is_none());
        }
    }
}
