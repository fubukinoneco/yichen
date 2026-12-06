use super::*;
use std::sync::mpsc::{self, Receiver, Sender};

/// A single exact synthetic step, before any native/scheduler wait. Release is
/// bounded even when the fixture panics; real range/activity owners are untouched.
pub(crate) struct FileConsumerTestGate {
    operation: String,
    offset: Option<u64>,
    entered: Mutex<Option<Sender<()>>>,
    release: Mutex<Receiver<()>>,
    counts: Mutex<BTreeMap<Option<u64>, u32>>,
    read_results: Mutex<BTreeMap<u64, Result<usize, yichen_interconnect::binary_data::BinaryDataError>>>,
}
pub(crate) struct FileConsumerTestRelease(Option<Sender<()>>);
impl FileConsumerTestRelease {
    pub(crate) fn release(&mut self) {
        if let Some(sender) = self.0.take() { let _ = sender.send(()); }
    }
}
impl Drop for FileConsumerTestRelease {
    fn drop(&mut self) { self.release(); }
}
impl FileConsumerTestGate {
    pub(crate) fn new(operation: &str, offset: Option<u64>) -> (Arc<Self>, Receiver<()>, FileConsumerTestRelease) {
        let (entered, observe) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        (Arc::new(Self { operation: operation.into(), offset, entered: Mutex::new(Some(entered)),
            release: Mutex::new(wait), counts: Mutex::default(), read_results: Mutex::default() }), observe, FileConsumerTestRelease(Some(release)))
    }
    pub(crate) fn pause_once(&self, operation: &str, offset: Option<u64>) -> bool {
        if operation != self.operation { return false; }
        *self.counts.lock().unwrap().entry(offset).or_default() += 1;
        if offset != self.offset { return false; }
        let Some(entered) = self.entered.lock().unwrap().take() else { return false; };
        if entered.send(()).is_err() { return true; }
        let _ = self.release.lock().unwrap().recv_timeout(Duration::from_secs(20));
        true
    }
    pub(crate) fn count(&self, offset: Option<u64>) -> u32 {
        self.counts.lock().unwrap().get(&offset).copied().unwrap_or(0)
    }
    pub(crate) fn record_read(&self, operation: &str, offset: u64,
        result: Result<usize, yichen_interconnect::binary_data::BinaryDataError>) {
        if operation == self.operation { self.read_results.lock().unwrap().entry(offset).or_insert(result); }
    }
    pub(crate) fn read_result(&self, offset: u64) -> Option<Result<usize, yichen_interconnect::binary_data::BinaryDataError>> {
        self.read_results.lock().unwrap().get(&offset).copied()
    }
}
