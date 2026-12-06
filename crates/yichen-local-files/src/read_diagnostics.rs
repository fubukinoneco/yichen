#[cfg(feature = "read-diagnostics")]
use std::{cell::RefCell, time::Instant};

#[cfg(feature = "read-diagnostics")]
#[derive(Debug, Clone, Default)]
pub struct LocalFileReadObservation {
    pub root_catalog_queries: u64,
    pub private_reservation_queries: u64,
    pub entity_quarantine_queries: u64,
    pub shared_source_queries: u64,
    pub directory_fact_queries: u64,
    pub directory_source_queries: u64,
    pub selected_destination_walks: u64,
    pub entry_expiry_sweeps: u64,
    pub entry_expiry_visits: u64,
    pub entry_leases_issued: u64,
    pub cursor_expiry_sweeps: u64,
    pub cursor_expiry_visits: u64,
    pub preparation_us: u64,
    pub strict_directory_us: u64,
    pub scan_qualification_us: u64,
    pub final_qualification_us: u64,
    pub issue_page_us: u64,
}

#[cfg(feature = "read-diagnostics")]
thread_local! {
    static ACTIVE: RefCell<Option<LocalFileReadObservation>> = const { RefCell::new(None) };
}

#[cfg(feature = "read-diagnostics")]
pub fn observe_local_file_reads<T>(read: impl FnOnce() -> T) -> (T, LocalFileReadObservation) {
    struct Restore(Option<LocalFileReadObservation>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.with(|active| {
                *active.borrow_mut() = self.0.take();
            });
        }
    }
    let previous = ACTIVE.with(|active| active.replace(Some(LocalFileReadObservation::default())));
    let _restore = Restore(previous);
    let result = read();
    let observed = ACTIVE
        .with(|active| active.borrow_mut().take())
        .unwrap_or_default();
    (result, observed)
}

pub(crate) enum ReadQuery {
    Roots,
    PrivateReservations,
    EntityQuarantines,
    SharedSource,
    DirectoryFacts,
    DirectorySources,
}

#[inline]
pub(crate) fn selected_destination_walk() {
    #[cfg(feature = "read-diagnostics")]
    ACTIVE.with(|active| {
        if let Some(active) = active.borrow_mut().as_mut() { active.selected_destination_walks += 1; }
    });
}
pub(crate) enum ReadStage {
    Preparation,
    StrictDirectory,
    ScanQualification,
    FinalQualification,
    IssuePage,
}
pub(crate) enum ReadRegistryEvent {
    ExpireEntries { entries: usize },
    IssueEntries { entries: usize },
    ExpireCursors { cursors: usize },
}

#[inline]
pub(crate) fn registry(event: ReadRegistryEvent) {
    #[cfg(feature = "read-diagnostics")]
    ACTIVE.with(|active| {
        if let Some(active) = active.borrow_mut().as_mut() {
            match event {
                ReadRegistryEvent::ExpireEntries { entries } => {
                    active.entry_expiry_sweeps += 1;
                    active.entry_expiry_visits += entries as u64;
                }
                ReadRegistryEvent::IssueEntries { entries } => {
                    active.entry_leases_issued += entries as u64
                }
                ReadRegistryEvent::ExpireCursors { cursors } => {
                    active.cursor_expiry_sweeps += 1;
                    active.cursor_expiry_visits += cursors as u64;
                }
            }
        }
    });
    #[cfg(not(feature = "read-diagnostics"))]
    let _ = event;
}

#[inline]
pub(crate) fn query(query: ReadQuery) {
    #[cfg(feature = "read-diagnostics")]
    ACTIVE.with(|active| {
        if let Some(active) = active.borrow_mut().as_mut() {
            match query {
                ReadQuery::Roots => active.root_catalog_queries += 1,
                ReadQuery::PrivateReservations => active.private_reservation_queries += 1,
                ReadQuery::EntityQuarantines => active.entity_quarantine_queries += 1,
                ReadQuery::SharedSource => active.shared_source_queries += 1,
                ReadQuery::DirectoryFacts => active.directory_fact_queries += 1,
                ReadQuery::DirectorySources => active.directory_source_queries += 1,
            }
        }
    });
    #[cfg(not(feature = "read-diagnostics"))]
    let _ = query;
}

pub(crate) struct ReadTimer {
    #[cfg(feature = "read-diagnostics")]
    last: Instant,
}
impl ReadTimer {
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(feature = "read-diagnostics")]
            last: Instant::now(),
        }
    }
    #[inline]
    pub(crate) fn mark(&mut self, stage: ReadStage) {
        #[cfg(feature = "read-diagnostics")]
        {
            let elapsed = self.last.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            self.last = Instant::now();
            ACTIVE.with(|active| {
                if let Some(active) = active.borrow_mut().as_mut() {
                    match stage {
                        ReadStage::Preparation => active.preparation_us += elapsed,
                        ReadStage::StrictDirectory => active.strict_directory_us += elapsed,
                        ReadStage::ScanQualification => active.scan_qualification_us += elapsed,
                        ReadStage::FinalQualification => active.final_qualification_us += elapsed,
                        ReadStage::IssuePage => active.issue_page_us += elapsed,
                    }
                }
            });
        }
        #[cfg(not(feature = "read-diagnostics"))]
        let _ = stage;
    }
}
