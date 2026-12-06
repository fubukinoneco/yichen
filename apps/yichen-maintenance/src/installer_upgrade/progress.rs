use std::path::Path;

#[cfg(windows)]
use std::{cell::RefCell, ffi::OsStr, time::{Duration, Instant}};
#[cfg(windows)]
use yichen_file_native::{NativeDirectory, NativeFile};

#[cfg(all(test, windows))]
pub(crate) mod profile;

#[cfg(windows)]
struct State {
    file: NativeFile,
    started: Instant,
    emitted: Instant,
    stage: String,
    activity: &'static str,
    sequence: u64,
    range: (u32, u32),
    meter: Option<Meter>,
    scan: Option<(u64, u64)>,
}

#[cfg(windows)]
struct Meter {
    started: Instant,
    files: u64,
    bytes: u64,
    files_total: u64,
    bytes_total: u64,
    sampled: Duration,
    sample_units: u64,
    rate: Option<f64>,
}

#[cfg(windows)]
impl Meter {
    fn new(files_total: u64, bytes_total: u64) -> Self {
        Self { started: Instant::now(), files: 0, bytes: 0, files_total, bytes_total,
            sampled: Duration::ZERO, sample_units: 0, rate: None }
    }

    fn units(&self) -> (u64, u64) {
        if self.bytes_total > 0 { (self.bytes, self.bytes_total) }
        else { (self.files, self.files_total) }
    }

    fn sample(&mut self, elapsed: Duration) {
        let (done, _) = self.units();
        let delta = elapsed.saturating_sub(self.sampled);
        if delta < Duration::from_secs(1) { return; }
        let speed = (done - self.sample_units) as f64 / delta.as_secs_f64();
        self.rate = Some(self.rate.map_or(speed, |rate| 0.35 * speed + 0.65 * rate));
        self.sampled = elapsed;
        self.sample_units = done;
    }

    fn eta(&self) -> Option<u64> {
        let (done, total) = self.units();
        let rate = self.rate.filter(|rate| *rate > 0.0)?;
        // A file can reach its expected length before its final integrity check.
        if self.files == self.files_total && done == total { return Some(0); }
        Some((((total - done) as f64 / rate).ceil() as u64).max(1))
    }
}
#[cfg(windows)]
thread_local! { static ACTIVE: RefCell<Option<State>> = const { RefCell::new(None) }; }
#[cfg(windows)]
type StageSink = Box<dyn FnMut(&str)>;
#[cfg(windows)]
thread_local! { static STAGES: RefCell<Option<StageSink>> = const { RefCell::new(None) }; }

#[cfg(windows)]
pub(crate) struct StageObserver;
#[cfg(windows)]
impl Drop for StageObserver {
    fn drop(&mut self) { STAGES.with(|sinks| { sinks.borrow_mut().take(); }); }
}

#[cfg(windows)]
pub(crate) fn observe_stages(sink: impl FnMut(&str) + 'static) -> StageObserver {
    STAGES.with(|sinks| { *sinks.borrow_mut() = Some(Box::new(sink)); });
    StageObserver
}

pub(crate) struct Scope;
impl Drop for Scope {
    fn drop(&mut self) { #[cfg(windows)] ACTIVE.with(|active| { active.borrow_mut().take(); }); }
}

pub(crate) fn begin(path: Option<&Path>) -> Scope {
    #[cfg(windows)]
    if let Some(path) = path {
        let file = path.parent().and_then(|parent| NativeDirectory::open_trusted(parent).ok())
            .and_then(|parent| path.file_name().and_then(OsStr::to_str).and_then(|name| parent.create_file(name).ok()));
        if let Some(file) = file { ACTIVE.with(|active| { *active.borrow_mut() = Some(State {
            file, started: Instant::now(), emitted: Instant::now(), stage: "checking".into(), activity: "",
            sequence: 0, range: (0, 0), meter: None, scan: None }); }); }
        stage("checking");
    }
    #[cfg(not(windows))] let _ = path;
    Scope
}

pub(crate) fn stage(value: &str) {
    #[cfg(all(test, windows))]
    profile::stage(value);
    #[cfg(windows)]
    STAGES.with(|sinks| { if let Some(sink) = sinks.borrow_mut().as_mut() { sink(value); } });
    #[cfg(windows)]
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        if let Some(state) = active.as_mut() {
            state.stage = value.into();
            state.activity = "";
            state.meter = None;
            state.scan = None;
        }
    });
    #[cfg(not(windows))] let _ = value;
    emit(true);
}

pub(crate) fn activity(value: &'static str) {
    #[cfg(all(test, windows))]
    profile::activity(value);
    #[cfg(windows)] ACTIVE.with(|active| { if let Some(state) = active.borrow_mut().as_mut() {
        state.activity = value;
        state.meter = None;
        state.scan = None;
    } });
    #[cfg(not(windows))] let _ = value;
    emit(true);
}

pub(crate) fn range(start: u32, end: u32) {
    #[cfg(all(test, windows))]
    profile::range(start, end);
    #[cfg(windows)] ACTIVE.with(|active| { if let Some(state) = active.borrow_mut().as_mut() {
        state.range = (start.min(99), end.min(99).max(start.min(99)));
    } });
    #[cfg(not(windows))] let _ = (start, end);
}

pub(crate) fn work(files: u64, bytes: u64) {
    #[cfg(all(test, windows))]
    profile::work(files, bytes);
    #[cfg(windows)] ACTIVE.with(|active| { if let Some(state) = active.borrow_mut().as_mut() {
        state.activity = "";
        state.meter = Some(Meter::new(files, bytes));
        state.scan = None;
    } });
    #[cfg(not(windows))] let _ = (files, bytes);
    emit(true);
}

// Scan counts are cumulative for this stage and have no known total.
pub(crate) fn scan(files: u64, directories: u64) {
    #[cfg(windows)] ACTIVE.with(|active| { if let Some(state) = active.borrow_mut().as_mut() {
        state.scan = Some((files, directories));
        state.meter = None;
    } });
    #[cfg(not(windows))] let _ = (files, directories);
    emit(false);
}

pub(crate) fn advance(files: u64, bytes: u64) {
    #[cfg(all(test, windows))]
    profile::advance(files, bytes);
    #[cfg(windows)] let complete = ACTIVE.with(|active| { if let Some(state) = active.borrow_mut().as_mut() {
        if let Some(meter) = &mut state.meter {
            meter.files = meter.files.saturating_add(files);
            meter.bytes = meter.bytes.saturating_add(bytes);
            if meter.files > meter.files_total || meter.bytes > meter.bytes_total { state.meter = None; return true; }
            return meter.files == meter.files_total && meter.bytes == meter.bytes_total;
        }
        false
    } else { false } });
    #[cfg(not(windows))] let complete = false;
    #[cfg(not(windows))] let _ = (files, bytes);
    emit(complete);
}

// Keep the v1 stage-only reader compatible. New fields are observations only.
fn emit(force: bool) {
    #[cfg(not(windows))] let _ = force;
    #[cfg(windows)]
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let Some(state) = active.as_mut() else { return; };
        let now = Instant::now();
        if !force && now.duration_since(state.emitted) < Duration::from_secs(1) { return; }
        state.emitted = now;
        state.sequence += 1;
        let mut text = format!("[progress]\r\nschema_version=1\r\nstage={}\r\nactivity={}\r\nsequence={}\r\nelapsed_ms={}\r\n",
            state.stage, state.activity, state.sequence, now.duration_since(state.started).as_millis());
        let (start, end) = state.range;
        let mut percent = start;
        if let Some(meter) = &mut state.meter {
            meter.sample(now.duration_since(meter.started));
            let (done, total) = meter.units();
            if total != 0 {
                percent += ((u128::from(done) * u128::from(end - start)) / u128::from(total)) as u32;
            }
            text.push_str(&format!("files_done={}\r\nfiles_total={}\r\nfiles_left={}\r\nbytes_done={}\r\nbytes_total={}\r\nmib_done={:.1}\r\nmib_total={:.1}\r\n",
                meter.files, meter.files_total, meter.files_total - meter.files, meter.bytes, meter.bytes_total,
                meter.bytes as f64 / 1_048_576.0, meter.bytes_total as f64 / 1_048_576.0));
            if let Some(eta) = meter.eta() { text.push_str(&format!("eta_seconds={eta}\r\n")); }
        }
        if let Some((files, directories)) = state.scan {
            text.push_str(&format!("files_checked={files}\r\ndirectories_checked={directories}\r\n"));
        }
        text.push_str(&format!("estimate={percent}\r\n"));
        // Fixed-size same-handle writes avoid reopening an externally replaceable progress path.
        let mut units = std::iter::once(0xfeff).chain(text.encode_utf16()).collect::<Vec<_>>();
        units.resize(2048, u16::from(b' '));
        let bytes = units.into_iter().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        if state.file.write_range(0, &bytes).and_then(|()| state.file.sync()).is_err() { active.take(); }
    });
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn cold_scan_projection_reports_counts_without_a_total_and_clears_them_on_wait() {
        use super::super::tests::Fixture;
        let fixture = Fixture::flat();
        let path = fixture.selection.candidate_root.parent().unwrap().join("cold-progress.ini");
        let read = || {
            let bytes = std::fs::read(&path).unwrap();
            let units = bytes[2..].chunks_exact(2)
                .map(|part| u16::from_le_bytes([part[0], part[1]])).collect::<Vec<_>>();
            String::from_utf16(&units).unwrap()
        };
        let _scope = begin(Some(&path));
        range(49, 51);
        stage("scanning_data_release");
        ACTIVE.with(|active| active.borrow_mut().as_mut().unwrap().emitted = Instant::now() - Duration::from_secs(1));
        scan(42, 9);
        let snapshot = read();
        for line in ["stage=scanning_data_release", "sequence=3", "files_checked=42", "directories_checked=9", "estimate=49"] {
            assert!(snapshot.lines().any(|value| value == line), "{line}");
        }
        assert!(!snapshot.contains("files_total="));
        assert!(!snapshot.contains("eta_seconds="));
        stage("waiting_for_cold_stop");
        let snapshot = read();
        assert!(snapshot.contains("stage=waiting_for_cold_stop\r\n"));
        assert!(!snapshot.contains("files_checked="));
        assert!(!snapshot.contains("directories_checked="));
    }

    #[test]
    fn eta_waits_for_real_samples_and_responds_to_slowdown() {
        let mut meter = Meter::new(2, 1000);
        assert_eq!(meter.eta(), None);
        meter.bytes = 200;
        meter.sample(Duration::from_secs(1));
        assert_eq!(meter.eta(), Some(4));
        meter.bytes = 250;
        meter.sample(Duration::from_secs(3));
        assert!(meter.eta().unwrap() > 4);
        meter.bytes = 1000;
        assert_eq!(meter.eta(), Some(1));
        meter.files = 2;
        assert_eq!(meter.eta(), Some(0));
    }
}
