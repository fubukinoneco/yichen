//! Native-only passive recovery facts for the original canonical transfers.
//! This module does not publish a queue or authorize filesystem access.
mod journal;
mod maintenance;
mod record;
mod recovery;
mod receiver_expectation;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) mod receiver_retirement;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod receiver_resume;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod upload_resume;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod receiver_capacity;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub use receiver_retirement::ReceiverMaintenanceConfig;
#[cfg(all(windows, feature = "owned-consumer-fixture"))]
mod receiver_resume_fixture;
#[cfg(all(windows, feature = "owned-consumer-fixture"))]
pub use receiver_resume_fixture::{OwnedReceiverRecovery, OwnedReceiverBeforeCommit,
    OwnedReceiverCapacityCeiling, OwnedReceiverRecoverySnapshot, OwnedReceiverMaintenanceStep};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) mod platform;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use platform::{BulkPermit, NativeFileConfig, NativeFiles, NativeOwner};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) mod workspace_port;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) mod userdata_port;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[path = "../component_media_sources/network.rs"]
pub(crate) mod media_port;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use userdata_port::{UserDataReceive, NativeUserDataResult, CompletedUserDataRequest,
    NativeUserDataReader, receive_userdata, read_userdata_result, release_userdata_result};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod upload_driver;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use upload_driver::{NativeUploadCompletion, NativeUploadDriver, NativeUploadFence,
    NativeUploadIntent, NativeUploadResult};
mod choices;
mod picker_contract;
pub(crate) use picker_contract::{FileChoice, FilePickPurpose};
#[cfg(windows)]
mod owner;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod picker;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod client_picker;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use picker::FilePicker;
#[cfg(windows)]
mod windows;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod preparation;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod sink;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod source;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod byte_channel;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use byte_channel::ByteChannel;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod guard;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod download_driver;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod completed;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod cache_port;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod cache_manifest;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use cache_port::{AppearanceReceive, CompletedCacheRequest, NativeCacheFiles, NativeCacheReceipt};

#[cfg(all(test, windows))]
mod native_tests;
#[cfg(all(test, windows))]
mod picker_native_tests;

#[cfg(test)]
mod tests;
