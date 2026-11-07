//! Audited process lifetime primitives, independent of browser and application UI.

#[cfg(all(windows, feature = "f14-real-thread-diagnostics"))]
mod own_thread_context;
#[cfg(all(windows, feature = "f14-real-thread-diagnostics"))]
pub use own_thread_context::{
    OwnThreadContextComparison, OwnThreadContextSample, compare_own_thread_context,
    sample_own_thread_context,
};

#[cfg(windows)]
mod windows_job;
#[cfg(windows)]
pub use windows_job::KillOnCloseJob;

#[cfg(windows)]
mod owned_command;
#[cfg(windows)]
pub use owned_command::{OwnedCommandCompletion, run_stdin_gated_command};

#[cfg(not(windows))]
pub struct KillOnCloseJob;

#[cfg(not(windows))]
impl KillOnCloseJob {
    pub fn assign(_child: &std::process::Child) -> Result<Self, &'static str> {
        Err("job_object_unsupported")
    }

    pub fn terminate_and_wait(self, _timeout: std::time::Duration) -> Result<(), &'static str> {
        Err("job_object_unsupported")
    }
}
