use super::*;
use windows_sys::Win32::System::Threading::{OpenMutexW, ReleaseMutex, WaitForSingleObject};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn MapViewOfFile(mapping: HANDLE, access: u32, high: u32, low: u32, bytes: usize) -> *mut u8;
    fn UnmapViewOfFile(base: *mut u8) -> i32;
    fn GetTickCount64() -> u64;
}

/// One anonymous section from the actual supervised child, not a named
/// authority or a PID selected by a caller. A nonce also rejects handle reuse.
pub struct ProjectPublicationBarrier {
    source: StdOwnedHandle,
    mapping: StdOwnedHandle,
    order: StdOwnedHandle,
    nonce: [u8; 16],
}

impl ProjectPublicationBarrier {
    pub fn open(child: &StdOwnedHandle, nonce: &str, mapping: u64) -> Result<Self, NativeError> {
        if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || mapping == 0 || mapping > isize::MAX as u64 { return Err(NativeError::InvalidName); }
        let mut bytes = [0u8; 16];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = u8::from_str_radix(&nonce[i*2..i*2+2],16).map_err(|_| NativeError::InvalidName)?;
        }
        let name: Vec<_> = format!("Local\\Yichen.ProjectCreate.{nonce}").encode_utf16().chain(Some(0)).collect();
        let mut dup = null_mut();
        // SAFETY: DuplicateHandle validates the handle in the managed child's
        // handle table. Adopt only the newly returned local reference.
        if unsafe { DuplicateHandle(child.as_raw_handle(), mapping as usize as HANDLE, GetCurrentProcess(),
            &mut dup, 6, 0, 0) } == 0 { return Err(NativeError::Unavailable); }
        let mapping = unsafe { StdOwnedHandle::from_raw_handle(dup) };
        let raw = unsafe { OpenMutexW(0x00100001, 0, name.as_ptr()) };
        if raw.is_null() { return Err(NativeError::Unavailable); }
        Ok(Self { mapping, order: unsafe { StdOwnedHandle::from_raw_handle(raw) }, nonce: bytes,
            source: child.try_clone().map_err(io_error)? })
    }

    fn ordered<T>(&self, f: impl FnOnce(&mut i32, u64) -> Result<T, NativeError>) -> Result<T, NativeError> {
        struct Unlock(HANDLE);
        impl Drop for Unlock { fn drop(&mut self) { unsafe { ReleaseMutex(self.0); } } }
        struct Unmap(*mut u8);
        impl Drop for Unmap { fn drop(&mut self) { unsafe { UnmapViewOfFile(self.0); } } }
        let order = self.order.as_raw_handle();
        if unsafe { WaitForSingleObject(self.source.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return Err(NativeError::Unavailable);
        }
        match unsafe { WaitForSingleObject(order, 0) } {
            WAIT_OBJECT_0 => (),
            WAIT_ABANDONED => { drop(Unlock(order)); return Err(NativeError::Unavailable); }
            _ => return Err(NativeError::Conflict),
        }
        let _order = Unlock(order);
        let ptr = unsafe { MapViewOfFile(self.mapping.as_raw_handle(), 6, 0, 0, 32) };
        if ptr.is_null() { return Err(NativeError::Unavailable); }
        let _map = Unmap(ptr);
        // SAFETY: OS-validated 32-byte aligned view, serialized by order in
        // both processes. No state mutation until the private nonce matches.
        unsafe {
            if std::slice::from_raw_parts(ptr, 16) != self.nonce { return Err(NativeError::Unavailable); }
            f(&mut *ptr.add(16).cast::<i32>(), ptr.add(24).cast::<u64>().read())
        }
    }
    pub fn prepare(&self) -> Result<(), NativeError> {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(700);
        loop {
            match self.ordered(|state, _| match *state {
                0 => { *state = 1; Ok(false) }, 1 => Ok(false), 2 => Ok(true), _ => Err(NativeError::Unavailable),
            }) {
                Ok(true) => return Ok(()),
                Ok(false) | Err(NativeError::Conflict) if std::time::Instant::now() < until => (),
                _ => return Err(NativeError::Unavailable),
            }
            std::thread::sleep(std::time::Duration::from_millis(6));
        }
    }
    pub fn with_live<T>(&self, publish: impl FnOnce() -> T) -> Result<T, NativeError> {
        self.ordered(|state, deadline| {
            if *state != 2 || unsafe { GetTickCount64() } >= deadline { return Err(NativeError::Unavailable); }
            *state = 3; // Consumed even on panic, lost acknowledgement or unknown outcome.
            Ok(publish())
        })
    }
}

/// Only an exclusive FILE_CREATE stage can acquire this capability. Dropping
/// an uncommitted stage removes the held object, never a replacement path.
pub struct ProjectNewFile {
    file: File,
    parent: NativeDirectory,
    published: bool,
}

impl ProjectNewFile {
    pub fn stage(parent: &NativeDirectory, random: &str, data: &[u8]) -> Result<Self, NativeError> {
        if data.len() > 32768 || random.len() != 32 || !random.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(NativeError::LimitExceeded);
        }
        parent.require_strict()?;
        let name: Vec<_> = format!(".yichen-project-{random}.tmp").encode_utf16().collect();
        let file = nt_open_with_access(Some(parent.handle()?), &name, FILE_CREATE, false,
            FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | DELETE | SYNCHRONIZE, 0, null_mut())?;
        let mut stage = Self { file, parent: parent.clone(), published: false };
        stage.file.write_all(data).and_then(|_| stage.file.sync_all()).map_err(io_error)?;
        Ok(stage)
    }
    pub fn publish(&mut self, leaf: &str) -> Result<(), NativeError> {
        if self.published { return Err(NativeError::Conflict); }
        rename_file_handle(&self.file, &self.parent, leaf)?;
        self.published = true;
        Ok(())
    }
}
impl Drop for ProjectNewFile {
    fn drop(&mut self) {
        if !self.published {
            let dispose = FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: held DELETE-capable FILE_CREATE handle; no pathname cleanup.
            unsafe { SetFileInformationByHandle(self.file.as_raw_handle(), FileDispositionInfo,
                (&dispose as *const FILE_DISPOSITION_INFO).cast(), size_of::<FILE_DISPOSITION_INFO>() as u32); }
        }
    }
}
