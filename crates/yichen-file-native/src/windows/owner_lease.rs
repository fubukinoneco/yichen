use super::*;
use std::process::Child;
use windows_sys::Win32::System::Threading::{MUTEX_ALL_ACCESS, OpenMutexW};

impl NativeDomainOwnerLease {
    pub fn binding_digest(&self) -> &str {
        &self.digest
    }

    /// Duplicate only into the process represented by this live owned Child.
    /// The opaque bootstrap value is private composition data, never a file RPC.
    pub fn duplicate_for_child(&self, child: &Child) -> Result<u64, NativeError> {
        let mut duplicate = null_mut();
        // SAFETY: both handles are owned and live; the child process handle pins
        // identity across PID reuse. FALSE does not grant inheritance to descendants.
        if unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                self._handle.as_raw_handle(),
                child.as_raw_handle(),
                &mut duplicate,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(NativeError::Unavailable);
        }
        // The target process owns this reference, including failed bootstrap.
        // Its actual exit, not a missing ACK, is the release boundary.
        Ok(duplicate as usize as u64)
    }

    /// Only called by the private worker before accepting commands. A mere
    /// same-name object is insufficient: compare the transferred kernel object.
    pub fn accept_child_duplicate(value: u64, digest: &str) -> Result<Self, NativeError> {
        if value == 0
            || value > usize::MAX as u64
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(NativeError::InvalidName);
        }
        let candidate = value as usize as HANDLE;
        let name: Vec<u16> = format!("Global\\YichenLocalFiles-{digest}")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // SAFETY: exact terminated name; open only, no acquire or ownership wait.
        let expected = unsafe { OpenMutexW(MUTEX_ALL_ACCESS, 0, name.as_ptr()) };
        if expected.is_null() {
            return Err(NativeError::AccessDenied);
        }
        let expected = unsafe { StdOwnedHandle::from_raw_handle(expected) };
        // SAFETY: kernel comparison validates the candidate; no user pointer is
        // dereferenced. Do not adopt or close an unproved candidate handle.
        if unsafe { CompareObjectHandles(candidate, expected.as_raw_handle()) } == 0 {
            return Err(NativeError::AccessDenied);
        }
        let mut owned = null_mut();
        // SAFETY: comparison proved a live mutex. Give the Rust owner a distinct
        // reference rather than adopting an externally supplied integer twice.
        if unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                candidate,
                GetCurrentProcess(),
                &mut owned,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(NativeError::Unavailable);
        }
        // The single bootstrap reference stays process-owned until actual exit,
        // including native threads that outlive the worker main loop.
        Ok(Self {
            _handle: unsafe { StdOwnedHandle::from_raw_handle(owned) },
            digest: digest.to_owned(),
        })
    }
}
