#![forbid(unsafe_code)]

//! Platform-neutral bounded transfer mechanics. Domain adapters retain authority
//! over authentication, durable journals, staging and final publication.

pub mod core;
pub mod client;
pub mod admission;
pub use admission::{select_new_transfer_chunk_bytes, validate_descriptor_limits};
pub mod integrity;
pub mod scheduler;
#[path = "host_scheduler.rs"]
pub mod shared_scheduler;
pub use shared_scheduler::{HostSchedulerSnapshot, SharedTransferScheduler, TransferQuantumPermit};

#[cfg(feature = "host")]
mod host;
#[cfg(feature = "host")]
pub use host::*;
