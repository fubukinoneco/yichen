//! Opt-in, test-only observations from the actual installer progress call sites.
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::File,
    io::Write,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

thread_local! { static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) }; }

#[derive(Default, Serialize)]
struct Bucket {
    files: u64,
    bytes: u64,
    member_us: u128,
}

#[derive(Default, Serialize)]
struct Span {
    calls: u64,
    elapsed_us: u128,
}

struct Segment {
    kind: &'static str,
    start: Instant,
    last_member: Instant,
    expected: Option<(u64, u64)>,
    files: u64,
    bytes: u64,
    byte_events: u64,
    pending_member_bytes: u64,
    size_buckets: [Bucket; 4],
    spans: BTreeMap<&'static str, Span>,
}

impl Segment {
    fn new(kind: &'static str, start: Instant, expected: Option<(u64, u64)>) -> Self {
        Self {
            kind,
            start,
            last_member: start,
            expected,
            files: 0,
            bytes: 0,
            byte_events: 0,
            pending_member_bytes: 0,
            size_buckets: Default::default(),
            spans: BTreeMap::new(),
        }
    }

    fn advance(&mut self, now: Instant, files: u64, bytes: u64) {
        self.files += files;
        self.bytes += bytes;
        self.byte_events += u64::from(bytes != 0);
        self.pending_member_bytes += bytes;
        if files == 1 {
            let size = self.pending_member_bytes;
            let bucket = &mut self.size_buckets[match size {
                0 => 0,
                1..=65_535 => 1,
                65_536..=1_048_575 => 2,
                _ => 3,
            }];
            bucket.files += 1;
            bucket.bytes += size;
            bucket.member_us += (now - self.last_member).as_micros();
        }
        if files != 0 {
            self.last_member = now;
            self.pending_member_bytes = 0;
        }
    }
}

struct Trace {
    output: File,
    started: Instant,
    budget: Duration,
    step: &'static str,
    stage: String,
    activity: &'static str,
    next_range: (u32, u32),
    range: (u32, u32),
    segment: Option<Segment>,
}

impl Trace {
    fn now(&self) -> Instant {
        let now = Instant::now();
        assert!(
            now - self.started < self.budget,
            "profile exceeded its observation budget; retained isolated fixture is incomplete"
        );
        now
    }

    fn write(&mut self, value: &Value) -> std::io::Result<()> {
        serde_json::to_writer(&mut self.output, value)?;
        self.output.write_all(b"\n")
    }

    fn end_segment(&mut self, end: Instant) -> std::io::Result<()> {
        let Some(segment) = self.segment.take() else {
            return Ok(());
        };
        self.write(&json!({
            "event": "segment", "step": self.step, "stage": self.stage, "activity": self.activity,
            "range": self.range, "kind": segment.kind,
            "start_us": (segment.start - self.started).as_micros(), "elapsed_us": (end - segment.start).as_micros(),
            "expected": segment.expected.map(|(files, bytes)| json!({"files": files, "bytes": bytes})),
            "files": segment.files, "bytes": segment.bytes, "byte_events": segment.byte_events,
            "spans": segment.spans,
            "by_size": {
                "empty": segment.size_buckets[0], "under_64k": segment.size_buckets[1],
                "64k_to_1m": segment.size_buckets[2], "at_least_1m": segment.size_buckets[3],
            },
        }))
    }

    fn finish_segment(&mut self) -> Instant {
        let now = self.now();
        self.end_segment(now)
            .expect("write isolated profile segment");
        now
    }
}

pub(crate) struct Scope;

impl Drop for Scope {
    fn drop(&mut self) {
        TRACE.with(|trace| {
            if let Some(mut trace) = trace.borrow_mut().take() {
                let _ = trace.end_segment(Instant::now());
            }
        });
    }
}

pub(crate) fn begin(path: &Path, budget: Duration, detail: Value) -> Scope {
    TRACE.with(|active| {
        let mut active = active.borrow_mut();
        assert!(active.is_none(), "profile is exclusive to this thread");
        let mut trace = Trace {
            output: File::create_new(path).expect("exclusive profile log"),
            started: Instant::now(),
            budget,
            step: "",
            stage: String::new(),
            activity: "",
            range: (0, 0),
            next_range: (0, 0),
            segment: None,
        };
        trace.write(&json!({
            "event": "started", "utc_epoch_ms": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis(),
            "budget_ms": budget.as_millis(), "debug_assertions": cfg!(debug_assertions), "detail": detail,
        })).expect("write isolated profile header");
        *active = Some(trace);
    });
    Scope
}

fn observe(apply: impl FnOnce(&mut Trace)) {
    TRACE.with(|trace| {
        if let Some(trace) = trace.borrow_mut().as_mut() {
            apply(trace);
        }
    });
}

pub(crate) fn step(name: &'static str) {
    observe(|trace| {
        let now = trace.finish_segment();
        trace.step = name;
        trace.stage.clear();
        trace.activity = "";
        trace.range = (0, 0);
        trace.next_range = (0, 0);
        trace.segment = Some(Segment::new("entry", now, None));
        eprintln!("p17_profile:{name}");
    });
}

pub(super) fn stage(value: &str) {
    observe(|trace| {
        let now = trace.finish_segment();
        trace.stage = value.into();
        trace.activity = "";
        trace.range = trace.next_range;
        trace.segment = Some(Segment::new("stage", now, None));
    });
}

pub(super) fn activity(value: &'static str) {
    observe(|trace| {
        let now = trace.finish_segment();
        trace.activity = value;
        trace.segment = Some(Segment::new("activity", now, None));
    });
}

pub(super) fn range(start: u32, end: u32) {
    observe(|trace| {
        trace.next_range = (start, end);
    });
}

pub(super) fn work(files: u64, bytes: u64) {
    observe(|trace| {
        let now = trace.finish_segment();
        trace.segment = Some(Segment::new("work", now, Some((files, bytes))));
    });
}

pub(super) fn advance(files: u64, bytes: u64) {
    observe(|trace| {
        let now = trace.now();
        if let Some(segment) = &mut trace.segment {
            segment.advance(now, files, bytes);
        }
    });
}

pub(crate) fn stamp() -> Option<Instant> {
    TRACE.with(|trace| trace.borrow().as_ref().map(|_| Instant::now()))
}

pub(crate) fn span(name: &'static str, start: Option<Instant>) {
    let Some(start) = start else {
        return;
    };
    let elapsed = start.elapsed().as_micros();
    observe(|trace| {
        if let Some(segment) = &mut trace.segment {
            let span = segment.spans.entry(name).or_default();
            span.calls += 1;
            span.elapsed_us += elapsed;
        }
    });
}

pub(crate) fn detail(name: &'static str, detail: Value) {
    observe(|trace| {
        let now = trace.now();
        trace
            .write(&json!({
                "event": "detail", "step": trace.step, "name": name,
                "at_us": (now - trace.started).as_micros(), "detail": detail,
            }))
            .expect("write isolated profile detail");
    });
}

pub(crate) fn outcome(result: &crate::MaintenanceResult<()>) {
    observe(|trace| {
        let now = trace.finish_segment();
        trace
            .write(&json!({
                "event": "outcome", "ok": result.is_ok(), "error": result.as_ref().err(),
                "elapsed_us": (now - trace.started).as_micros(),
            }))
            .expect("write isolated profile outcome");
    });
}
