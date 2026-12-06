//! Audited process lifetime primitives, independent of browser and application UI.

#[cfg(windows)]
#[link(name = "mincore")]
unsafe extern "system" {
    fn QueryUnbiasedInterruptTimePrecise(time_100ns: *mut u64);
}

/// Monotonic Windows working-state time, excluding sleep and hibernation.
#[cfg(windows)]
pub fn windows_awake_time() -> Option<std::time::Duration> {
    let mut time_100ns = 0;
    // SAFETY: the system call only writes one u64 to this live out parameter.
    unsafe { QueryUnbiasedInterruptTimePrecise(&mut time_100ns) };
    if time_100ns == 0 {
        return None;
    }
    time_100ns.checked_mul(100).map(std::time::Duration::from_nanos)
}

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

#[cfg(all(windows, feature = "atomic-owned-process"))]
mod atomic_job_child;
#[cfg(all(windows, feature = "atomic-owned-process"))]
pub use atomic_job_child::{JobChild, JobLaunchError};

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
