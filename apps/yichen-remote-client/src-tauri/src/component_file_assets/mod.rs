//! Component-local references over the original native handle port. Host inputs
//! leave this owner only through the canonical transfer adapter.
mod contract;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod local;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod upload;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod port;

pub(crate) use contract::{FileOperation, LocalSaveBegin, LocalSaveRequest, parse};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use local::{ComponentFileAssets, HeldMediaFile, NativeFileDialogs};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use upload::ComponentUploadCompletion;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use port::execute_file;

