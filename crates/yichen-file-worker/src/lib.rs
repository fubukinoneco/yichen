//! Private native executor. File permissions, SQL, receipts and transfer
//! authority remain in the host; capabilities are not user authorizations.
#![forbid(unsafe_code)]

mod binary_io;
mod build_info;
pub use build_info::{FILE_WORKER_PROTOCOL_VERSION, FileWorkerBuildInfo};
#[cfg(windows)]
mod caps;
#[cfg(windows)]
mod browse_read_access;
#[cfg(windows)]
mod executor;
#[cfg(windows)]
mod handles;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod protocol;
#[cfg(windows)]
mod read_diagnostics;
#[cfg(windows)]
mod wire;
#[cfg(windows)]
mod capacity_wire;
#[cfg(windows)]
mod list_observed_wire;
#[cfg(windows)]
mod overwrite_wire;
#[cfg(windows)]
mod purge_wire;
#[cfg(windows)]
mod move_file_streams;
#[cfg(windows)]
mod move_directory;
#[cfg(all(windows, feature = "read-diagnostics"))]
pub use read_diagnostics::{WorkerCommandObservation, WorkerReadObservation, observe_worker_reads};

#[cfg(windows)]
pub use handles::{RemoteDirectory, RemoteDisplayCursor, RemoteFile, RemoteMemberNameSnapshot, RemotePrivateDirectory, RemoteOverwrite, RemoteOwnedStaging};
#[cfg(windows)]
pub use handles::RemotePurgeCursor;
#[cfg(windows)]
pub use handles::{RemoteMoveFilePublicationReady, RemoteMoveFileSource, RemoteMoveFileStage};
#[cfg(all(windows, feature = "worker-proof"))]
pub use host::NativeWorkerMonitor;
#[cfg(windows)]
pub use host::{FileWorkerConfig, NativeWorker, NativeWorkerLifecycle, NativeWorkerSnapshot, ReadView};

pub fn run_native_worker() -> std::io::Result<()> {
    #[cfg(windows)]
    return executor::run();
    #[cfg(not(windows))]
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Windows native worker required",
    ))
}
