#[cfg(feature = "read-diagnostics")]
use std::cell::{Cell, RefCell};

#[cfg(feature = "read-diagnostics")]
#[derive(Debug, Clone, Default)]
pub struct NativeReadObservation {
    pub logical_drive_index_requests: u64,
    pub drive_type_requests: u64,
    pub network_connection_requests: u64,
    pub drive_mapping_requests: u64,
    pub network_provider_requests: u64,
    pub native_open_requests: u64,
    pub snapshot_calls: u64,
    pub metadata_api_requests: u64,
    pub enumeration_api_requests: u64,
    pub enumeration_buffer_capacity_bytes: u64,
    pub observed_directory_records: u64,
    pub data_read_requests: u64,
    pub enumerated_directories: Vec<crate::ObjectIdentity>,
}

#[cfg(feature = "read-diagnostics")]
thread_local! {
    static ACTIVE: RefCell<Option<NativeReadObservation>> = const { RefCell::new(None) };
    static FAILURE_RECORDS: Cell<u8> = const { Cell::new(0) };
}

#[cfg(feature = "read-diagnostics")]
pub fn observe_native_reads<T>(read: impl FnOnce() -> T) -> (T, NativeReadObservation) {
    struct Restore(Option<NativeReadObservation>, u8);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.with(|active| { *active.borrow_mut() = self.0.take(); });
            FAILURE_RECORDS.with(|records| records.set(self.1));
        }
    }
    let previous = ACTIVE.with(|active| active.replace(Some(NativeReadObservation::default())));
    let previous_failures = FAILURE_RECORDS.with(|records| records.replace(0));
    let _restore = Restore(previous, previous_failures);
    let result = read();
    let observed = ACTIVE.with(|active| active.borrow_mut().take()).unwrap_or_default();
    (result, observed)
}

#[cfg(feature = "read-diagnostics")]
pub(crate) fn record_failure(stage: &'static str, detail: std::fmt::Arguments<'_>) {
    use std::io::Write;

    ACTIVE.with(|active| {
        let active = active.borrow();
        let Some(active) = active.as_ref() else { return; };
        let sequence = FAILURE_RECORDS.with(|records| {
            let current = records.get();
            if current >= 8 { return None; }
            records.set(current + 1);
            Some(current + 1)
        });
        if let Some(sequence) = sequence {
            // A diagnostic output failure must not change the native error.
            let _ = writeln!(std::io::stderr().lock(),
                "NATIVE_READ_FAILURE sequence={sequence} stage={stage} open_ordinal={} snapshot_ordinal={} metadata_ordinal={} {detail}",
                active.native_open_requests, active.snapshot_calls, active.metadata_api_requests);
        }
    });
}

#[derive(Clone, Copy)]
pub(crate) enum ReadEvent {
    LogicalDriveIndex,
    DriveType,
    NetworkConnection,
    DriveMapping,
    NetworkProvider,
    Open,
    Snapshot,
    Metadata,
    Enumeration { buffer_bytes: u64 },
    DirectoryRecord,
    DataRead,
}

#[inline]
pub(crate) fn record(event: ReadEvent) {
    #[cfg(feature = "read-diagnostics")]
    ACTIVE.with(|active| {
        if let Some(active) = active.borrow_mut().as_mut() {
            match event {
                ReadEvent::LogicalDriveIndex => active.logical_drive_index_requests += 1,
                ReadEvent::DriveType => active.drive_type_requests += 1,
                ReadEvent::NetworkConnection => active.network_connection_requests += 1,
                ReadEvent::DriveMapping => active.drive_mapping_requests += 1,
                ReadEvent::NetworkProvider => active.network_provider_requests += 1,
                ReadEvent::Open => active.native_open_requests += 1,
                ReadEvent::Snapshot => active.snapshot_calls += 1,
                ReadEvent::Metadata => active.metadata_api_requests += 1,
                ReadEvent::Enumeration { buffer_bytes } => {
                    active.enumeration_api_requests += 1;
                    active.enumeration_buffer_capacity_bytes += buffer_bytes;
                },
                ReadEvent::DirectoryRecord => active.observed_directory_records += 1,
                ReadEvent::DataRead => active.data_read_requests += 1,
            }
        }
    });
    #[cfg(not(feature = "read-diagnostics"))]
    let _ = event;
}

#[inline]
pub(crate) fn enumeration(identity: crate::ObjectIdentity) {
    #[cfg(feature = "read-diagnostics")]
    ACTIVE.with(|active| {
        if let Some(active) = active.borrow_mut().as_mut() {
            if !active.enumerated_directories.contains(&identity) && active.enumerated_directories.len() < 64 {
                active.enumerated_directories.push(identity);
            }
        }
    });
    #[cfg(not(feature = "read-diagnostics"))]
    let _ = identity;
}

#[cfg(all(test, feature = "read-diagnostics"))]
mod tests {
    use super::*;

    #[test]
    fn failure_records_are_bounded_and_nested_or_panicked_sessions_restore_the_budget() {
        FAILURE_RECORDS.with(|records| assert_eq!(records.get(), 0));
        record_failure("inactive", format_args!("code=0"));
        FAILURE_RECORDS.with(|records| assert_eq!(records.get(), 0));
        observe_native_reads(|| {
            for _ in 0..4 { record_failure("outer", format_args!("code=0")); }
            observe_native_reads(|| {
                for _ in 0..10 { record_failure("inner", format_args!("code=0")); }
                FAILURE_RECORDS.with(|records| assert_eq!(records.get(), 8));
            });
            FAILURE_RECORDS.with(|records| assert_eq!(records.get(), 4));
            let panicked = std::panic::catch_unwind(|| observe_native_reads(|| {
                record_failure("panicked", format_args!("code=0"));
                panic!("owned diagnostic session");
            }));
            assert!(panicked.is_err());
            FAILURE_RECORDS.with(|records| assert_eq!(records.get(), 4));
            for _ in 0..10 { record_failure("outer", format_args!("code=0")); }
            FAILURE_RECORDS.with(|records| assert_eq!(records.get(), 8));
        });
        FAILURE_RECORDS.with(|records| assert_eq!(records.get(), 0));
        ACTIVE.with(|active| assert!(active.borrow().is_none()));
    }
}
