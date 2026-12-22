use crate::{
    binary_io::{self, Frame},
    caps::{CapStore, FileReadIdentity, Object, Record},
    protocol::*,
    wire::{self, Scheme},
};
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use yichen_file_native::{
    LogicalDrive, NativeDirectory, NativeDomainOwnerLease, NativeError, discover_connected_roots,
    discover_logical_drives, resolve_logical_drive,
};

mod recycle_purge;
mod move_file_streams;
mod move_directory;

struct Work {
    id: u64,
    view: Option<ViewKey>,
    operation: WorkOperation,
    key: ReadKey,
    slow: bool,
}
enum WorkOperation {
    Request { command: Command, bytes: Vec<u8> },
    Reclaim { id: u64 },
    ReapDisplay,
}
struct RequestWork {
    id: u64,
    view: Option<ViewKey>,
    command: Command,
    bytes: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum ReadKey {
    Root(String),
    File { root: String, identity: FileReadIdentity },
    Garbage,
}
impl ReadKey {
    fn conflicts(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Garbage, Self::Garbage) => true,
            (Self::Garbage, _) | (_, Self::Garbage) => false,
            (Self::Root(left), Self::Root(right))
            | (Self::Root(left), Self::File { root: right, .. })
            | (Self::File { root: left, .. }, Self::Root(right)) => left == right,
            (Self::File { identity: a, .. }, Self::File { identity: b, .. }) => a == b,
        }
    }
}
struct Active {
    id: u64,
    view: Option<ViewKey>,
    key: ReadKey,
    slow: bool,
    cancelled: bool,
}
struct Done {
    lane: usize,
    frame: Frame<Header>,
}
enum Event {
    Input(Frame<Header>),
    Done(Done),
}
const READS_BEFORE_GC: usize = 8;
const DISPLAY_REAP_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) fn run() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let first: Frame<Header> = binary_io::read_frame(&mut input)?.ok_or_else(invalid)?;
    let Header::Bootstrap {
        version,
        generation,
        source,
        child_lease,
    } = first.header
    else {
        return Err(invalid());
    };
    if version != VERSION || !key(&generation) || !key(&source) || !first.bytes.is_empty() {
        return Err(invalid());
    }
    // Compare against the exact named object before taking ownership; never acquire.
    let _lease = NativeDomainOwnerLease::accept_child_duplicate(child_lease, &source)
        .map_err(|_| invalid())?;
    let store = Arc::new(CapStore::new(generation.clone(), source.clone()));
    let (output_tx, output_rx) = mpsc::sync_channel::<Frame<Header>>(8);
    thread::spawn(move || {
        let mut output = io::stdout().lock();
        while let Ok(frame) = output_rx.recv() {
            if binary_io::write_frame(&mut output, &frame).is_err() {
                std::process::exit(70);
            }
        }
    });
    output_tx
        .send(Frame::control(Header::Ready {
            version: VERSION,
            build: crate::FileWorkerBuildInfo::current(),
            generation: generation.clone(),
            source: source.clone(),
            pid: std::process::id(),
        }))
        .map_err(|_| invalid())?;
    drop(input);
    let (input_tx, input_rx) = mpsc::sync_channel(16);
    let completion_tx = input_tx.clone();
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            match binary_io::read_frame::<Header>(&mut input) {
                Ok(Some(frame)) => {
                    if input_tx.send(Event::Input(frame)).is_err() {
                        break;
                    }
                }
                // Parent loss stops the entire owned executor, including threads
                // still in native calls. The parent must confirm actual exit.
                _ => std::process::exit(70),
            }
        }
    });
    let (lanes, _workers) = spawn_lanes(&store, &generation, &source, completion_tx);
    let mut active: Vec<Option<Active>> = (0..3).map(|_| None).collect();
    let mut reads = VecDeque::<Work>::new();
    let mut writes = VecDeque::<Work>::new();
    let mut reads_since_gc = 0;
    let mut display_reap_due = None;
    let mut next_display_reap = Instant::now() + DISPLAY_REAP_INTERVAL;
    loop {
        let now = Instant::now();
        if now >= next_display_reap {
            display_reap_due.get_or_insert(now);
            next_display_reap = now + DISPLAY_REAP_INTERVAL;
        }
        dispatch_display_reap(&lanes, &mut active, &mut display_reap_due)?;
        dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut reads_since_gc)?;
        let event = match input_rx.recv_timeout(next_display_reap.saturating_duration_since(Instant::now())) {
            Ok(event) => event,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(invalid()),
        };
        let frame = match event {
            Event::Done(done) => {
                let previous = active[done.lane].take().ok_or_else(invalid)?;
                if previous.id == 0 {
                    continue;
                }
                if previous.cancelled {
                    if let Header::Reply {
                        result: Ok(value), ..
                    } = &done.frame.header
                    {
                        if let Some(cap) = value.opened() {
                            store.release(cap);
                        }
                    }
                    send_reply(
                        &output_tx,
                        &generation,
                        &source,
                        previous.id,
                        Err(NativeError::Unavailable),
                    )?;
                } else {
                    output_tx.try_send(done.frame).map_err(|_| invalid())?;
                }
                continue;
            }
            Event::Input(frame) => frame,
        };
        match frame.header {
            Header::Request {
                generation: frame_generation,
                source: src,
                id,
                view,
                command,
            } => {
                if frame_generation != generation
                    || src != source
                    || id == 0
                    || (command.effect() && view.is_some())
                {
                    return Err(invalid());
                }
                if active.iter().flatten().any(|v| v.id == id)
                    || reads.iter().chain(&writes).any(|v| v.id == id)
                {
                    return Err(invalid());
                }
                if (!matches!(command, Command::Write { .. } | Command::WriteMoveFileStage { .. }
                    | Command::ReopenMoveFileSource { .. } | Command::PrepareMoveFileStage { .. }
                    | Command::ReopenMoveFileStage { .. } | Command::ReopenMoveFileReady { .. }
                    | Command::ApplyMoveDirectoryMetadata { .. }) && !frame.bytes.is_empty())
                    || frame.bytes.len() > binary_io::MAX_BYTES
                {
                    return Err(invalid());
                }
                admit_request(&output_tx, &generation, &source, &store, &mut reads, &mut writes,
                    RequestWork { id, view, command, bytes: frame.bytes })?;
            }
            Header::Ping {
                generation: frame_generation,
            } if frame_generation == generation && frame.bytes.is_empty() => {
                let status = ExecutionStatus {
                    active_reads: active[..READ_SLOTS].iter().flatten().count(),
                    active_write: active[READ_SLOTS].as_ref().map(|work| work.id),
                    queued_reads: reads.len(),
                    queued_writes: writes.len(),
                    retained_objects: store.used(),
                };
                output_tx
                    .try_send(Frame::control(Header::Pong {
                        generation: generation.clone(),
                        status,
                    }))
                    .map_err(|_| invalid())?;
            }
            Header::Cancel {
                generation: frame_generation,
                id,
            } if frame_generation == generation && frame.bytes.is_empty() => {
                if let Some(i) = reads.iter().position(|v| v.id == id) {
                    reads.remove(i);
                    send_reply(
                        &output_tx,
                        &generation,
                        &source,
                        id,
                        Err(NativeError::Unavailable),
                    )?;
                }
                for v in active[..READ_SLOTS]
                    .iter_mut()
                    .flatten()
                    .filter(|v| v.id == id)
                {
                    v.cancelled = true;
                }
            }
            Header::CloseView {
                generation: frame_generation,
                view,
            } if frame_generation == generation && frame.bytes.is_empty() => {
                let ids: Vec<_> = reads
                    .iter()
                    .filter(|v| v.view.as_ref() == Some(&view))
                    .map(|v| v.id)
                    .collect();
                reads.retain(|v| v.view.as_ref() != Some(&view));
                for id in ids {
                    send_reply(
                        &output_tx,
                        &generation,
                        &source,
                        id,
                        Err(NativeError::Unavailable),
                    )?;
                }
                for v in active[..READ_SLOTS]
                    .iter_mut()
                    .flatten()
                    .filter(|v| v.view.as_ref() == Some(&view))
                {
                    v.cancelled = true;
                }
            }
            Header::Release {
                generation: frame_generation,
                caps,
            } if frame_generation == generation && caps.len() <= 64 && frame.bytes.is_empty() => {
                for cap in caps {
                    store.release(&cap);
                }
            }
            Header::Stop {
                generation: frame_generation,
            } if frame_generation == generation && frame.bytes.is_empty() => return Ok(()),
            _ => return Err(invalid()),
        }
    }
}

fn request_work(store: &CapStore, request: RequestWork) -> Result<Work, NativeError> {
    let RequestWork { id, view, command, bytes } = request;
    let root = command.scope();
    let slow = match &command {
        Command::Discover | Command::LogicalDrives | Command::ResolveDrive { .. } => true,
        Command::OpenRoot { root, .. } => root_slow(root),
        #[cfg(feature = "worker-proof")]
        Command::ProofArmCreateExit { root, .. } => root_slow(root),
        #[cfg(feature = "worker-proof")]
        Command::ProofReadDelay { slow, .. } => *slow,
        _ => store.slow(command.primary().ok_or(NativeError::Unavailable)?)
            .map_err(|_| NativeError::Unavailable)?,
    };
    for cap in command.secondary().into_iter().chain(command.tertiary()) {
        if cap.root != root || store.get(cap).is_err() {
            return Err(NativeError::AccessDenied);
        }
    }
    let key = match &command {
        Command::Read { cap, expected, .. } => store.get(cap)?.file_read_identity((*expected).into())
            .map(|identity| ReadKey::File { root: root.clone(), identity })
            .unwrap_or_else(|| ReadKey::Root(root.clone())),
        _ => ReadKey::Root(root.clone()),
    };
    Ok(Work { id, view, operation: WorkOperation::Request { command, bytes }, key, slow })
}

fn admit_request(
    output: &mpsc::SyncSender<Frame<Header>>, generation: &str, source: &str,
    store: &CapStore, reads: &mut VecDeque<Work>, writes: &mut VecDeque<Work>, request: RequestWork,
) -> io::Result<()> {
    let id = request.id;
    let effect = request.command.effect();
    let work = match request_work(store, request) {
        Ok(work) => work,
        Err(error) => return send_reply(output, generation, source, id, Err(error)),
    };
    let queue = if effect { writes } else { reads };
    if queue.len() >= READ_QUEUE {
        return send_reply(output, generation, source, id, Err(NativeError::LimitExceeded));
    }
    queue.push_back(work);
    Ok(())
}

fn spawn_lanes(
    store: &Arc<CapStore>, generation: &str, source: &str, completion: mpsc::SyncSender<Event>,
) -> (Vec<mpsc::SyncSender<Work>>, Vec<thread::JoinHandle<()>>) {
    let mut lanes = Vec::new();
    let mut workers = Vec::new();
    for lane in 0..3 {
        let (tx, rx) = mpsc::sync_channel::<Work>(1);
        let done = completion.clone();
        let caps = store.clone();
        let gen_copy = generation.to_owned();
        let source_copy = source.to_owned();
        workers.push(thread::spawn(move || {
            while let Ok(work) = rx.recv() {
                let (result, counts) = crate::read_diagnostics::observe(|| match work.operation {
                    WorkOperation::Request { command, bytes } => execute(&caps, command, &bytes, work.view.as_ref()),
                    WorkOperation::Reclaim { id } => {
                        caps.reclaim(id);
                        Ok((Value::Unit, Vec::new()))
                    }
                    WorkOperation::ReapDisplay => {
                        caps.reap_display_cursors(Instant::now());
                        Ok((Value::Unit, Vec::new()))
                    }
                });
                let (result, bytes) = match result {
                    Ok((v, b)) => (Ok(v), b),
                    Err(e) => (Err(e.into()), Vec::new()),
                };
                let frame = Frame {
                    header: Header::Reply {
                        generation: gen_copy.clone(), source: source_copy.clone(), id: work.id,
                        result, counts,
                    },
                    bytes,
                };
                if done.send(Event::Done(Done { lane, frame })).is_err() {
                    break;
                }
            }
        }));
        lanes.push(tx);
    }
    (lanes, workers)
}

fn dispatch_display_reap(
    lanes: &[mpsc::SyncSender<Work>], active: &mut [Option<Active>], due: &mut Option<Instant>,
) -> io::Result<()> {
    if due.is_none() || active[..READ_SLOTS].iter().flatten().any(|work| work.key == ReadKey::Garbage) {
        return Ok(());
    }
    if let Some(lane) = active[..READ_SLOTS].iter().position(Option::is_none) {
        due.take().ok_or_else(invalid)?;
        start(lane, lanes, active, Work { id: 0, view: None,
            operation: WorkOperation::ReapDisplay, key: ReadKey::Garbage, slow: false })?;
    }
    Ok(())
}

fn dispatch(
    lanes: &[mpsc::SyncSender<Work>],
    active: &mut [Option<Active>],
    reads: &mut VecDeque<Work>,
    writes: &mut VecDeque<Work>,
    store: &CapStore,
    reads_since_gc: &mut usize,
) -> io::Result<()> {
    if active[2].is_none() {
        if let Some(work) = writes.pop_front() {
            start(2, lanes, active, work)?;
        }
    }
    for lane in 0..READ_SLOTS {
        if active[lane].is_some() {
            continue;
        }
        let slow_busy = active[..READ_SLOTS].iter().flatten().any(|v| v.slow);
        let eligible = |key: &ReadKey, slow: bool| {
            !active[..READ_SLOTS].iter().flatten().any(|v| v.key.conflicts(key))
                && (!slow || !slow_busy)
        };
        let read = reads.iter().enumerate().find(|(index, work)| {
            eligible(&work.key, work.slow)
                && !reads.iter().take(*index).any(|earlier| {
                    matches!(&earlier.key, ReadKey::Root(_)) && earlier.key.conflicts(&work.key)
                })
        }).map(|(index, _)| index);
        let garbage = if eligible(&ReadKey::Garbage, false) {
            store.garbage_candidate(!slow_busy)
        } else {
            None
        };
        let work = if garbage.is_some() && (read.is_none() || *reads_since_gc >= READS_BEFORE_GC) {
            let garbage = garbage.expect("checked ready garbage");
            *reads_since_gc = 0;
            Some(Work {
                id: 0, view: None, operation: WorkOperation::Reclaim { id: garbage.id },
                key: ReadKey::Garbage, slow: garbage.slow,
            })
        } else if let Some(index) = read {
            *reads_since_gc = reads_since_gc.saturating_add(1);
            reads.remove(index)
        } else {
            None
        };
        if let Some(work) = work {
            start(lane, lanes, active, work)?;
        }
    }
    Ok(())
}
fn start(
    lane: usize,
    lanes: &[mpsc::SyncSender<Work>],
    active: &mut [Option<Active>],
    work: Work,
) -> io::Result<()> {
    active[lane] = Some(Active {
        id: work.id,
        view: work.view.clone(),
        key: work.key.clone(),
        slow: work.slow,
        cancelled: false,
    });
    lanes[lane].try_send(work).map_err(|_| invalid())
}
fn send_reply(
    tx: &mpsc::SyncSender<Frame<Header>>,
    generation: &str,
    source: &str,
    id: u64,
    result: Result<Value, NativeError>,
) -> io::Result<()> {
    tx.try_send(Frame::control(Header::Reply {
        generation: generation.into(),
        source: source.into(),
        id,
        result: result.map_err(Into::into),
        counts: None,
    }))
    .map_err(|_| invalid())
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "native worker protocol failure")
}

fn directory(record: &Record) -> Result<&NativeDirectory, NativeError> {
    match &record.object {
        Object::Directory(v) | Object::MoveDirectoryStage(v) => Ok(v),
        _ => Err(NativeError::AccessDenied),
    }
}
fn private(record: &Record) -> Result<&yichen_file_native::NativePrivateDirectory, NativeError> {
    match &record.object {
        Object::Private(v) => Ok(v),
        _ => Err(NativeError::AccessDenied),
    }
}
fn file(
    record: &Record,
) -> Result<std::sync::MutexGuard<'_, yichen_file_native::NativeFile>, NativeError> {
    match &record.object {
        Object::File(v) => v.lock().map_err(|_| NativeError::Unavailable),
        _ => Err(NativeError::AccessDenied),
    }
}

fn execute(
    store: &CapStore,
    command: Command,
    bytes: &[u8],
    view: Option<&ViewKey>,
) -> Result<(Value, Vec<u8>), NativeError> {
    crate::browse_read_access::assert_command_access(store, &command, view)?;
    if matches!(command, Command::OpenDisplayCursor { .. } | Command::CaptureMemberNames { .. }) {
        // Reclaim expired browse cursors before reserving cap or payload quota,
        // rather than leaving it behind the generic eight-read garbage fairness.
        store.reap_display_cursors(Instant::now());
    }
    let slot = if command.allocates() {
        Some(store.reserve()?)
    } else {
        None
    };
    let record = command.primary().map(|cap| store.get(cap)).transpose()?;
    let root = command.scope();
    let mut opened = None;
    let value = match command {
        Command::Discover => Value::Roots {
            roots: discover_connected_roots()?.iter().map(Into::into).collect(),
        },
        Command::LogicalDrives => Value::Drives {
            letters: discover_logical_drives()?.iter().map(|drive| drive.letter()).collect(),
        },
        Command::ResolveDrive { letter } => Value::ResolvedDrive {
            root: (&resolve_logical_drive(LogicalDrive::new(letter)?)?).into(),
        },
        Command::OpenRoot { root, expected } => {
            let slow = root_slow(&root);
            let directory = crate::browse_read_access::open_requested_root(root, expected, view)?;
            let scheme = directory.identity_scheme();
            opened = Some((Object::Directory(directory), None, slow, scheme));
            Value::Unit
        }
        #[cfg(feature = "worker-proof")]
        Command::ProofArmCreateExit {
            root,
            name,
            delay_ms,
        } => {
            store.arm_create_exit(root_key(&root), name, delay_ms)?;
            Value::Unit
        }
        command => {
            let record = record.ok_or(NativeError::Unavailable)?;
            match command {
                Command::Snapshot { .. } => Value::Snapshot {
                    snapshot: match &record.object {
                        Object::Directory(v) | Object::MoveDirectoryStage(v) => v.snapshot()?,
                        Object::Private(v) => v.snapshot()?,
                        Object::PurgeCursor(_) | Object::DisplayCursor(_) | Object::MemberNameSnapshot { .. } =>
                            return Err(NativeError::AccessDenied),
                        Object::File(_) => {
                            let snapshot = file(&record)?.snapshot()?;
                            record.remember_file_snapshot(snapshot);
                            snapshot
                        }
                        Object::OwnedStaging { native, .. } => native.lock()
                            .map_err(|_| NativeError::Unavailable)?.snapshot()?,
                        Object::Overwrite { native, .. } => native.lock()
                            .map_err(|_| NativeError::Unavailable)?.info()?.target,
                        Object::MoveFileSource(native) => native.lock().map_err(|_| NativeError::Unavailable)?.metadata()?.source,
                        Object::MoveFileStage(native) => native.lock().map_err(|_| NativeError::Unavailable)?.snapshot()?,
                        Object::MoveFilePublicationReady(native) => native.lock().map_err(|_| NativeError::Unavailable)?.metadata_proof().after,
                        #[cfg(test)]
                        Object::Test(value) => value.snapshot.ok_or(NativeError::AccessDenied)?,
                    }
                    .into(),
                },
                Command::Continuity { .. } => Value::Continuity {
                    evidence: directory(&record)?.continuity_evidence()?.into(),
                },
                Command::AvailableSpace { .. } => Value::AvailableSpace {
                    observation: directory(&record)?.available_to_caller_space()?.into(),
                },
                Command::List { skip, limit, .. } => {
                    if limit == 0 || limit > BATCH_LIMIT {
                        return Err(NativeError::LimitExceeded);
                    }
                    let (names, more) = directory(&record)?.list_page(skip, limit)?;
                    Value::Names {
                        names: names.iter().map(|v| wire::wide(v)).collect(),
                        more,
                    }
                }
                Command::ListObserved { skip, limit, .. } => {
                    if limit == 0 || limit > yichen_file_native::OBSERVED_LIST_PAGE_LIMIT {
                        return Err(NativeError::LimitExceeded);
                    }
                    let (entries, more) = directory(&record)?.list_observed_page(skip, limit)?;
                    Value::ObservedEntries {
                        entries: crate::list_observed_wire::encode_entries(entries)?,
                        more,
                    }
                }
                Command::OpenDisplayCursor { .. } => {
                    let cursor = directory(&record)?.open_display_cursor()?;
                    opened = Some((Object::DisplayCursor(Mutex::new(cursor)), Some(record.clone()),
                        record.slow, record.scheme));
                    Value::Unit
                }
                Command::NextDisplayPage { limit, .. } => {
                    if limit == 0 || limit > yichen_file_native::DISPLAY_LIST_PAGE_LIMIT { return Err(NativeError::LimitExceeded); }
                    let Object::DisplayCursor(cursor) = &record.object else { return Err(NativeError::AccessDenied); };
                    let (entries, more) = cursor.lock().map_err(|_| NativeError::Unavailable)?.next_page(limit)?;
                    Value::DisplayEntries { entries: crate::list_observed_wire::encode_display_entries(entries)?, more }
                }
                Command::CaptureMemberNames { start, .. } => {
                    let view = view.cloned().ok_or(NativeError::AccessDenied)?;
                    let Object::Directory(directory) = &record.object else { return Err(NativeError::AccessDenied); };
                    let native = directory.capture_member_names(start)?;
                    // The cap owns only names and the version, never its parent.
                    opened = Some((Object::MemberNameSnapshot { native: Mutex::new(native), view,
                        viewed: directory.is_browse_read_only() }, None, record.slow, record.scheme));
                    Value::Unit
                }
                Command::ReadMemberNames { directory: fresh_cap, offset, limit, .. } => {
                    let Object::MemberNameSnapshot { native, view: issued_for, viewed } = &record.object
                        else { return Err(NativeError::AccessDenied); };
                    let fresh = store.get(&fresh_cap)?;
                    let Object::Directory(directory) = &fresh.object else { return Err(NativeError::AccessDenied); };
                    if view != Some(issued_for) || fresh.root != record.root || directory.is_browse_read_only() != *viewed {
                        return Err(NativeError::AccessDenied);
                    }
                    match native.lock().map_err(|_| NativeError::Unavailable)?.page(directory, offset, limit)? {
                        Some((names, more)) => Value::Names { names: names.iter().map(|name| wire::wide(name)).collect(), more },
                        None => Value::MemberNamesMiss,
                    }
                }
                Command::Metadata { names, .. } => {
                    if names.len() > BATCH_LIMIT {
                        return Err(NativeError::LimitExceeded);
                    }
                    let names: Vec<_> = names.iter().map(|v| wire::os(v)).collect();
                    Value::Metadata {
                        snapshots: directory(&record)?
                            .metadata_batch(&names)?
                            .into_iter()
                            .map(|v| v.map(Into::into).map_err(Into::into))
                            .collect(),
                    }
                }
                Command::OpenDirectory { name, .. } => {
                    opened = Some((
                        Object::Directory(directory(&record)?.open_directory(&wire::os(&name))?),
                        Some(record.clone()),
                        record.slow,
                        record.scheme,
                    ));
                    Value::Unit
                }
                Command::OpenFile { name, movable, .. } => {
                    opened = Some((
                        Object::File(Mutex::new(
                            directory(&record)?.open_file(&wire::os(&name), movable)?,
                        )),
                        Some(record.clone()),
                        record.slow,
                        record.scheme,
                    ));
                    Value::Unit
                }
                Command::CreateDirectory { name, .. } => {
                    opened = Some((
                        Object::Directory(directory(&record)?.create_directory(&name)?),
                        Some(record.clone()),
                        record.slow,
                        record.scheme,
                    ));
                    Value::Unit
                }
                Command::CreateFile { name, .. } => {
                    let created = directory(&record)?.create_file(&name)?;
                    #[cfg(feature = "worker-proof")]
                    if let Some(delay) = store.take_create_exit(&root, &name) {
                        created.sync()?;
                        let _actual = created.snapshot()?;
                        thread::sleep(Duration::from_millis(delay));
                        std::process::exit(71);
                    }
                    opened = Some((
                        Object::File(Mutex::new(created)),
                        Some(record.clone()),
                        record.slow,
                        record.scheme,
                    ));
                    Value::Unit
                }
                Command::CreatePrivate { name, .. } => {
                    opened = Some((
                        Object::Private(Arc::new(
                            directory(&record)?.create_private_directory(&name)?,
                        )),
                        Some(record.clone()),
                        record.slow,
                        record.scheme,
                    ));
                    Value::Unit
                }
                Command::OpenPrivate { name, expected, .. } => {
                    opened = Some((
                        Object::Private(Arc::new(
                            directory(&record)?
                                .open_private_directory(&wire::os(&name), expected.into())?,
                        )),
                        Some(record.clone()),
                        record.slow,
                        record.scheme,
                    ));
                    Value::Unit
                }
                Command::CreateStaging { name, .. } => {
                    opened = Some((
                        Object::File(Mutex::new(private(&record)?.create_staging(&name)?)),
                        Some(record.clone()),
                        record.slow,
                        record.scheme,
                    ));
                    Value::Unit
                }
                Command::OpenStaging { name, .. } => {
                    opened = Some((
                        Object::File(Mutex::new(
                            private(&record)?.open_staging(&wire::os(&name))?,
                        )),
                        Some(record.clone()),
                        record.slow,
                        record.scheme,
                    ));
                    Value::Unit
                }
                Command::OpenOwnedStaging { name, expected, birth, max_bytes, .. } => {
                    opened = Some((Object::OwnedStaging { native: Mutex::new(private(&record)?
                        .open_owned_staging(&wire::os(&name), expected.into(), birth, max_bytes)?), _origin: None },
                        Some(record.clone()), record.slow, record.scheme));
                    Value::Unit
                }
                Command::ConsumeLiveOwnedStaging { file: cap, name, expected, max_bytes, .. } => {
                    let source = store.get(&cap)?;
                    if source.root != record.root || source.scheme != record.scheme || !source.has_private_stage_origin() {
                        return Err(NativeError::AccessDenied);
                    }
                    let name = wire::os(&name);
                    let expected = expected.into();
                    private(&record)?.qualify_live_owned_staging(&name, &*file(&source)?, expected, max_bytes)?;
                    let consumed = store.consume_file(&cap, source)?;
                    let native = private(&record)?.consume_live_owned_staging(&name, consumed.file, expected, max_bytes)
                        .map_err(|_| NativeError::EffectUncertain)?;
                    opened = Some((Object::OwnedStaging { native: Mutex::new(native), _origin: consumed.origin },
                        Some(record.clone()), record.slow, record.scheme));
                    Value::Unit
                }
                Command::RemoveOwnedStaging { .. } => {
                    match &record.object {
                        Object::OwnedStaging { native, .. } => native.lock()
                            .map_err(|_| NativeError::Unavailable)?.remove_owned()?,
                        _ => return Err(NativeError::AccessDenied),
                    }
                    Value::Unit
                }
                Command::Receive {
                    file: cap, name, ..
                } => {
                    let source = store.get(&cap)?;
                    Value::Snapshot {
                        snapshot: private(&record)?.receive(&*file(&source)?, &name)?.into(),
                    }
                }
                Command::ReceiveDirectory { parent, name, expected, recycle_name, .. } => {
                    let source = store.get(&parent)?;
                    Value::Snapshot { snapshot: private(&record)?.receive_directory(directory(&source)?,
                        &wire::os(&name), expected.into(), &recycle_name)?.into() }
                }
                Command::RestoreDirectory { parent, recycle_name, expected, new_name, .. } => {
                    let target = store.get(&parent)?;
                    Value::Snapshot { snapshot: private(&record)?.restore_directory(&wire::os(&recycle_name),
                        expected.into(), directory(&target)?, &new_name)?.into() }
                }
                Command::PurgeSnapshot { name, expected, .. } => recycle_purge::root_snapshot(&record, &name, expected)?,
                Command::RestoreFile { parent, recycle_name, expected, new_name, .. } => {
                    let target = store.get(&parent)?;
                    Value::Snapshot { snapshot: private(&record)?.restore_file(&wire::os(&recycle_name),
                        expected.into(), directory(&target)?, &new_name)?.into() }
                }
                Command::OpenPurgeCursor { name, expected, relative, .. } => {
                    return recycle_purge::open_cursor(store, record, slot.ok_or(NativeError::Unavailable)?, &name, expected, relative)
                        .map(|value| (value, Vec::new()));
                }
                Command::NextPurgePage { limit, .. } => recycle_purge::next_page(&record, limit)?,
                Command::PurgeEntry { name, expected, relative, .. } => recycle_purge::remove_entry(&record, &name, expected, relative)?,
                Command::Read {
                    expected,
                    offset,
                    length,
                    ..
                } => {
                    let snapshot = expected.into();
                    let bytes = file(&record)?.read_range(snapshot, offset, length)?;
                    record.remember_file_snapshot(snapshot);
                    return Ok((
                        Value::Bytes {
                            length: bytes.len() as u32,
                        },
                        bytes,
                    ));
                }
                Command::Write { offset, .. } => {
                    file(&record)?.write_range(offset, bytes)?;
                    Value::Unit
                }
                Command::Sync { .. } => {
                    file(&record)?.sync()?;
                    Value::Unit
                }
                #[cfg(feature = "worker-proof")]
                Command::ProofSyncDelay { delay_ms, .. } => {
                    if delay_ms > 8_000 {
                        return Err(NativeError::LimitExceeded);
                    }
                    file(&record)?.sync()?;
                    // The bytes may already be durable even when this lane
                    // cannot produce a reply. The control loop still Pongs.
                    thread::sleep(Duration::from_millis(delay_ms));
                    Value::Unit
                }
                Command::Rename { parent, name, .. } => {
                    let target = store.get(&parent)?;
                    Value::Snapshot {
                        snapshot: file(&record)?.rename_to(directory(&target)?, &name)?.into(),
                    }
                }
                Command::PublishNewFile { parent, name, expected_stage, .. } => {
                    let target = store.get(&parent)?;
                    let published = file(&record)?.publish_new_file(directory(&target)?, &name, expected_stage.into())?;
                    Value::NewFilePublished { snapshot: published.snapshot.into(),
                        dacl_sha256: published.dacl_sha256, parent_dacl_sha256: published.parent_dacl_sha256 }
                }
                Command::RenameDirectory { name, expected, new_name, .. } => Value::Snapshot {
                    snapshot: directory(&record)?.rename_child_directory(&wire::os(&name),
                        expected.into(), &new_name)?.into(),
                },
                Command::MoveDirectory { parent, name, expected, new_name, .. } => {
                    let target = store.get(&parent)?;
                    Value::Snapshot {
                        snapshot: directory(&record)?.move_child_directory(&wire::os(&name),
                            expected.into(), directory(&target)?, &new_name)?.into(),
                    }
                }
                Command::PreserveSecurity { source_file, .. } => {
                    let source = store.get(&source_file)?;
                    file(&record)?.preserve_replacement_security(&*file(&source)?)?;
                    Value::Unit
                }
                Command::BeginOverwrite { parent, stage, name, expected, expected_original,
                    expected_stage, expected_new, backup_name, max_backup_bytes, .. } => {
                    let parent = store.get(&parent)?;
                    let stage = store.get(&stage)?;
                    if file(&stage)?.snapshot()? != expected_stage.into() { return Err(NativeError::VersionConflict); }
                    let native = private(&record)?.begin_overwrite(directory(&parent)?, &wire::os(&name),
                        expected.into(), expected_original, expected_stage.into(), expected_new,
                        &backup_name, max_backup_bytes)?;
                    opened = Some((Object::Overwrite { native: Mutex::new(native), parent, stage },
                        Some(record.clone()), record.slow, record.scheme));
                    Value::Unit
                }
                Command::OverwriteInfo { .. } => match &record.object {
                    Object::Overwrite { native, .. } => Value::Overwrite { info: native.lock()
                        .map_err(|_| NativeError::Unavailable)?.info()?.into() },
                    _ => return Err(NativeError::AccessDenied),
                },
                Command::OverwriteStep { step, .. } => match &record.object {
                    Object::Overwrite { native, parent, stage } => {
                        directory(parent)?.snapshot()?;
                        let mut native = native.lock().map_err(|_| NativeError::Unavailable)?;
                        let step = step.into();
                        let info = if step == yichen_file_native::OverwriteStep::Write {
                            let mut stage = file(stage)?;
                            native.step(step, Some(&mut stage))?
                        } else { native.step(step, None)? };
                        Value::Overwrite { info: info.into() }
                    }
                    _ => return Err(NativeError::AccessDenied),
                },
                Command::RetireOverwriteBackup { .. } => {
                    match &record.object {
                        Object::Overwrite { native, .. } => native.lock().map_err(|_| NativeError::Unavailable)?.retire_backup()?,
                        _ => return Err(NativeError::AccessDenied),
                    }
                    Value::Unit
                }
                command @ (Command::OpenMoveFileSource { .. } | Command::ReopenMoveFileSource { .. }
                    | Command::MoveFileSourceMetadata { .. } | Command::VerifyMoveFileSource { .. }
                    | Command::ReadMoveFileSource { .. } | Command::RetireMoveFileSource { .. }
                    | Command::PrepareMoveFileStage { .. } | Command::ReopenMoveFileStage { .. }
                    | Command::ReadMoveFileStage { .. } | Command::WriteMoveFileStage { .. }
                    | Command::ApplyMoveFileMetadata { .. } | Command::ReopenMoveFileReady { .. }
                    | Command::MoveFileReadyProof { .. } | Command::PublishMoveFileReady { .. }) => {
                    return move_file_streams::execute(store, command, bytes, record, slot);
                }
                command @ (Command::MoveDirectoryMetadata { .. } | Command::ApplyMoveDirectoryMetadata { .. }
                    | Command::CreateMoveDirectoryStage { .. } | Command::OpenMoveDirectory { .. }
                    | Command::PublishMoveDirectoryStage { .. }) => {
                    return move_directory::execute(store, command, bytes, record, slot);
                }
                #[cfg(feature = "worker-proof")]
                Command::ProofReadDelay { delay_ms, .. } => {
                    if delay_ms > 60_000 {
                        return Err(NativeError::LimitExceeded);
                    }
                    thread::sleep(Duration::from_millis(delay_ms));
                    let (names, more) = directory(&record)?.list_page(0, 128)?;
                    Value::Names {
                        names: names.iter().map(|v| wire::wide(v)).collect(),
                        more,
                    }
                }
                #[cfg(feature = "worker-proof")]
                Command::ProofCreateThenExit { name, .. } => {
                    let created = directory(&record)?.create_file(&name)?;
                    created.sync()?;
                    let _actual = created.snapshot()?;
                    std::process::exit(71);
                }
                Command::Discover | Command::LogicalDrives | Command::ResolveDrive { .. } | Command::OpenRoot { .. } => {
                    return Err(NativeError::InvalidName);
                }
                #[cfg(feature = "worker-proof")]
                Command::ProofArmCreateExit { .. } => return Err(NativeError::InvalidName),
            }
        }
    };
    if let Some((object, parent, slow, scheme)) = opened {
        let cap = store
            .insert(
                slot.ok_or(NativeError::Unavailable)?,
                object,
                parent,
                root,
                slow,
                scheme,
            )
            .map_err(|_| NativeError::EffectUncertain)?;
        Ok((
            Value::Opened {
                cap,
                scheme: Scheme::from(scheme),
            },
            Vec::new(),
        ))
    } else {
        Ok((value, Vec::new()))
    }
}

#[cfg(test)]
#[path = "executor_tests.rs"]
mod tests;
