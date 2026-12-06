use crate::wire::Identity;
use serde::{Deserialize, Serialize};
#[cfg(feature = "read-diagnostics")]
use std::cell::RefCell;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Counts {
    pub logical_drive_index: u64,
    pub drive_type: u64,
    pub network_connection: u64,
    pub drive_mapping: u64,
    pub network_provider: u64,
    pub opens: u64,
    pub snapshots: u64,
    pub metadata: u64,
    pub enumeration: u64,
    pub enumeration_bytes: u64,
    pub records: u64,
    pub data_reads: u64,
    pub directories: Vec<Identity>,
    pub native_us: u64,
}
#[cfg(feature = "read-diagnostics")]
#[derive(Debug, Clone, Default)]
pub struct WorkerReadObservation {
    pub ipc_requests: u64,
    pub commands: WorkerCommandObservation,
    pub native: yichen_file_native::NativeReadObservation,
    pub native_us: u64,
}
/// Completed host commands, not child OS API telemetry. Available even when the
/// normal production child correctly has native diagnostics disabled.
#[cfg(feature = "read-diagnostics")]
#[derive(Debug, Clone, Default, Serialize)]
pub struct WorkerCommandObservation {
    pub root_opens: u64,
    pub directory_opens: u64,
    pub file_opens: u64,
    pub drive_resolutions: u64,
    pub continuity_queries: u64,
    pub directory_snapshots: u64,
    pub file_snapshots: u64,
    pub range_reads: u64,
    pub list_requests: u64,
    pub display_cursor_opens: u64,
    pub display_page_requests: u64,
    pub metadata_batches: u64,
    pub member_names_captures: u64,
    pub member_names_pages: u64,
}
#[cfg(feature = "read-diagnostics")]
pub(crate) fn command_kind(command: &crate::protocol::Command) -> u8 {
    use crate::protocol::{Command, Kind};
    match command {
        Command::OpenRoot { .. } => 1,
        Command::OpenDirectory { .. } => 2,
        Command::OpenFile { .. } => 3,
        Command::ResolveDrive { .. } => 4,
        Command::Continuity { .. } => 5,
        Command::Snapshot { cap } if cap.kind == Kind::Directory => 6,
        Command::Snapshot { cap } if cap.kind == Kind::File => 7,
        Command::Read { .. } => 8,
        Command::List { .. } | Command::ListObserved { .. } => 9,
        Command::OpenDisplayCursor { .. } => 10,
        Command::NextDisplayPage { .. } => 11,
        Command::Metadata { .. } => 12,
        Command::CaptureMemberNames { .. } => 13,
        Command::ReadMemberNames { .. } => 14,
        _ => 0,
    }
}
#[cfg(feature = "read-diagnostics")]
pub(crate) fn completed_command(kind: u8) {
    ACTIVE.with(|active| {
        if let Some(total) = active.borrow_mut().as_mut() {
            let counter = match kind {
                1 => &mut total.commands.root_opens,
                2 => &mut total.commands.directory_opens,
                3 => &mut total.commands.file_opens,
                4 => &mut total.commands.drive_resolutions,
                5 => &mut total.commands.continuity_queries,
                6 => &mut total.commands.directory_snapshots,
                7 => &mut total.commands.file_snapshots,
                8 => &mut total.commands.range_reads,
                9 => &mut total.commands.list_requests,
                10 => &mut total.commands.display_cursor_opens,
                11 => &mut total.commands.display_page_requests,
                12 => &mut total.commands.metadata_batches,
                13 => &mut total.commands.member_names_captures,
                14 => &mut total.commands.member_names_pages,
                _ => return,
            };
            *counter += 1;
        }
    });
}
#[cfg(feature = "read-diagnostics")]
thread_local! { static ACTIVE: RefCell<Option<WorkerReadObservation>> = const { RefCell::new(None) }; }
#[cfg(feature = "read-diagnostics")]
pub fn observe_worker_reads<T>(f: impl FnOnce() -> T) -> (T, WorkerReadObservation) {
    struct Restore(Option<WorkerReadObservation>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.with(|v| {
                *v.borrow_mut() = self.0.take();
            });
        }
    }
    let previous = ACTIVE.with(|v| v.replace(Some(WorkerReadObservation::default())));
    let _restore = Restore(previous);
    let result = f();
    let observed = ACTIVE.with(|v| v.borrow_mut().take()).unwrap_or_default();
    (result, observed)
}
pub(crate) fn record(counts: Option<&Counts>) {
    #[cfg(feature = "read-diagnostics")]
    ACTIVE.with(|v| {
        if let Some(total) = v.borrow_mut().as_mut() {
            total.ipc_requests += 1;
            if let Some(c) = counts {
                total.native.logical_drive_index_requests += c.logical_drive_index;
                total.native.drive_type_requests += c.drive_type;
                total.native.network_connection_requests += c.network_connection;
                total.native.drive_mapping_requests += c.drive_mapping;
                total.native.network_provider_requests += c.network_provider;
                total.native.native_open_requests += c.opens;
                total.native.snapshot_calls += c.snapshots;
                total.native.metadata_api_requests += c.metadata;
                total.native.enumeration_api_requests += c.enumeration;
                total.native.enumeration_buffer_capacity_bytes += c.enumeration_bytes;
                total.native.observed_directory_records += c.records;
                total.native.data_read_requests += c.data_reads;
                total.native_us += c.native_us;
                for identity in &c.directories {
                    let identity = (*identity).into();
                    if !total.native.enumerated_directories.contains(&identity) {
                        total.native.enumerated_directories.push(identity);
                    }
                }
            }
        }
    });
    #[cfg(not(feature = "read-diagnostics"))]
    let _ = counts;
}
#[cfg(feature = "read-diagnostics")]
pub(crate) fn observe<T>(f: impl FnOnce() -> T) -> (T, Option<Counts>) {
    let started = std::time::Instant::now();
    let (result, c) = yichen_file_native::observe_native_reads(f);
    (
        result,
        Some(Counts {
            logical_drive_index: c.logical_drive_index_requests,
            drive_type: c.drive_type_requests,
            network_connection: c.network_connection_requests,
            drive_mapping: c.drive_mapping_requests,
            network_provider: c.network_provider_requests,
            opens: c.native_open_requests,
            snapshots: c.snapshot_calls,
            metadata: c.metadata_api_requests,
            enumeration: c.enumeration_api_requests,
            enumeration_bytes: c.enumeration_buffer_capacity_bytes,
            records: c.observed_directory_records,
            data_reads: c.data_read_requests,
            directories: c
                .enumerated_directories
                .into_iter()
                .map(Into::into)
                .collect(),
            native_us: started.elapsed().as_micros().try_into().unwrap_or(u64::MAX),
        }),
    )
}
#[cfg(not(feature = "read-diagnostics"))]
pub(crate) fn observe<T>(f: impl FnOnce() -> T) -> (T, Option<Counts>) {
    (f(), None)
}
