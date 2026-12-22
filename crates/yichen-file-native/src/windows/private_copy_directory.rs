use super::*;
use super::copied_dacl::read_descriptor;
use windows_sys::Wdk::Storage::FileSystem::NtSetSecurityObject;
use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;

const PROPAGATE: u8 = (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) as u8;

/// A verified local NTFS container with owner-only inheritance, not an application control slot.
pub struct NativePrivateCopyDirectory(NativeDirectory);

impl NativeDirectory {
    /// Install the restricted, inheritable DACL at FILE_CREATE; never repair an
    /// existing name. The retained handle also pins each non-reparse ancestor.
    pub fn create_private_copy_directory(&self, name: &str) -> Result<NativePrivateCopyDirectory, NativeError> {
        validate_new_name(name)?;
        require_local_ntfs(self)?;
        let user = current_user()?;
        let descriptor = private_descriptor(&user, true)?;
        let file = nt_open_provider_bound(&self.0.provider, self.0.scheme, Some(self.handle()?),
            &name.encode_utf16().collect::<Vec<_>>(), FILE_CREATE, true, false, false, descriptor.0)?;
        let directory = Self::from_file(file, Some(self.clone())).map_err(|_| NativeError::EffectUncertain)?;
        verify_owner_dacl(directory.strict_file()?, &user, true, PROPAGATE)
            .map_err(|_| NativeError::EffectUncertain)?;
        Ok(NativePrivateCopyDirectory(directory))
    }

    pub fn open_private_copy_directory(&self, name: &OsStr) -> Result<NativePrivateCopyDirectory, NativeError> {
        let directory = self.open_directory(name)?;
        directory.verify_private_copy_root()?;
        Ok(NativePrivateCopyDirectory(directory))
    }

    /// Read-only proof for a completed stage or a held fresh container.
    pub fn verify_private_copy_root(&self) -> Result<(), NativeError> {
        require_local_ntfs(self)?;
        self.snapshot()?;
        verify_owner_dacl(self.strict_file()?, &current_user()?, true, PROPAGATE)
    }

    /// Qualify a DAT-created member and its security on the *same* held object.
    pub fn verify_private_copy_child(&self, name: &OsStr, directory: bool) -> Result<ObjectSnapshot, NativeError> {
        let file = nt_open_with_access(Some(self.handle()?), &existing_name(name)?, FILE_OPEN, directory,
            READ_CONTROL | FILE_READ_ATTRIBUTES | SYNCHRONIZE, FILE_SHARE_READ | FILE_SHARE_WRITE, null_mut())?;
        let snapshot = snapshot_with_provider(&file, self.0.scheme, &self.0.provider)?;
        if snapshot.directory != directory { return Err(NativeError::UnsafeObject); }
        verify_owner_dacl(&file, &current_user()?, false, if directory { PROPAGATE } else { 0 })?;
        Ok(snapshot)
    }
}

impl NativePrivateCopyDirectory {
    pub fn directory(&self) -> &NativeDirectory { &self.0 }
    pub fn verify(&self) -> Result<(), NativeError> { self.0.verify_private_copy_root() }

    pub(super) fn pins_parent(&self, parent: &NativeDirectory) -> bool {
        let mut path = Some(parent);
        while let Some(directory) = path {
            if Arc::ptr_eq(&directory.0, &self.0.0) { return true; }
            path = directory.0._parent.as_ref();
        }
        false
    }

    /// The DAT child process uses the process token. A distinct default owner
    /// could get implicit WRITE_DAC on a new child despite its restricted ACEs.
    pub fn verify_for_inheritance(&self) -> Result<(), NativeError> {
        self.verify()?;
        let user = current_user()?;
        let mut needed = 0;
        // SAFETY: probe only; the process token remains held by user.
        unsafe { GetTokenInformation(user._handle.0, TokenOwner, null_mut(), 0, &mut needed); }
        if needed < size_of::<TOKEN_OWNER>() as u32 || needed > 65_536 { return Err(NativeError::Unavailable); }
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        // SAFETY: aligned buffer retains room for the probed token-owner record and SID.
        unsafe {
            if GetTokenInformation(user._handle.0, TokenOwner, buffer.as_mut_ptr().cast(), needed, &mut needed) == 0 {
                return Err(NativeError::Unavailable);
            }
            let owner = (*buffer.as_ptr().cast::<TOKEN_OWNER>()).Owner;
            if owner.is_null() || IsValidSid(owner) == 0 || EqualSid(owner, user.sid()) == 0 {
                return Err(NativeError::UnsafeObject);
            }
        }
        Ok(())
    }
}

fn private_descriptor(user: &TokenUserBuffer, directory: bool) -> Result<LocalAllocation, NativeError> {
    let mut sid_text = null_mut();
    // SAFETY: live token SID and a writable output for LocalFree ownership.
    if unsafe { ConvertSidToStringSidW(user.sid(), &mut sid_text) } == 0 { return Err(NativeError::Unavailable); }
    let _sid_text = LocalAllocation(sid_text.cast());
    let sid = allocated_string(sid_text)?;
    let flags = if directory { "OICI" } else { "" };
    let sddl: Vec<_> = format!("O:{sid}D:P(A;{flags};FA;;;{sid})").encode_utf16().chain([0]).collect();
    let mut descriptor = null_mut();
    // SAFETY: terminated descriptor with a Windows-produced SID and live output.
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1,
        &mut descriptor, null_mut()) } == 0 { return Err(NativeError::Unavailable); }
    Ok(LocalAllocation(descriptor))
}

pub(super) fn detach_inherited_copy_dacl(file: &File, directory: bool) -> Result<(), NativeError> {
    let user = current_user()?;
    let flags = if directory { PROPAGATE } else { 0 };
    verify_owner_dacl(file, &user, false, flags)?;
    let descriptor = private_descriptor(&user, directory)?;
    // SAFETY: verified private member held by the copy plan. Only the DACL
    // changes, from inherited owner-only to protected owner-only; no propagation.
    let status = unsafe { NtSetSecurityObject(file.as_raw_handle(), DACL_SECURITY_INFORMATION, descriptor.0) };
    if status < 0 { return Err(io_error(std::io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32))); }
    verify_owner_dacl(file, &user, true, flags).map_err(|_| NativeError::EffectUncertain)
}

fn require_local_ntfs(directory: &NativeDirectory) -> Result<(), NativeError> {
    let evidence = directory.continuity_evidence()?;
    if !matches!(evidence.profile.provider, WindowsSourceProvider::LocalKernelVolume)
        || !matches!(evidence.profile.volume, WindowsApiEvidence::Available(volume)
            if volume.filesystem_name.eq_ignore_ascii_case("NTFS") && volume.flags & FILE_PERSISTENT_ACLS != 0) {
        return Err(NativeError::UnsupportedIdentityProfile);
    }
    Ok(())
}

fn verify_owner_dacl(file: &File, user: &TokenUserBuffer, protected: bool, flags: u8) -> Result<(), NativeError> {
    let raw = read_descriptor(file, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, "private_copy_descriptor")
        .map_err(|error| error.cause)?;
    let descriptor = raw.as_ptr();
    let mut owner = null_mut();
    let mut dacl = null_mut();
    let mut present = 0;
    let mut defaulted = 0;
    let mut control = 0;
    let mut revision = 0;
    let mut info = ACL_SIZE_INFORMATION::default();
    let mut ace = null_mut();
    // SAFETY: bounded validated raw descriptor and ACL; check the ACE header and
    // exact size for the known SID before interpreting a conventional allow ACE.
    unsafe {
        if GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) == 0 || owner.is_null()
            || GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) == 0
            || present == 0 || dacl.is_null()
            || IsValidSid(owner) == 0 || EqualSid(owner, user.sid()) == 0 || IsValidAcl(dacl) == 0
            || GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) == 0
            || (control & SE_DACL_PROTECTED != 0) != protected
            || GetAclInformation(dacl, (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32, AclSizeInformation) == 0
            || info.AceCount != 1 || GetAce(dacl, 0, &mut ace) == 0 || ace.is_null() {
            return Err(NativeError::UnsafeObject);
        }
        let header = &*ace.cast::<ACE_HEADER>();
        // NTFS also stores legacy inherited ACEs without the INHERITED bit.
        let actual_flags = if protected { header.AceFlags } else { header.AceFlags & !(INHERITED_ACE as u8) };
        if header.AceType != 0 || actual_flags != flags
            || u32::from(header.AceSize) != offset_of!(ACCESS_ALLOWED_ACE, SidStart) as u32 + GetLengthSid(user.sid()) {
            return Err(NativeError::UnsafeObject);
        }
        let allowed = &*ace.cast::<ACCESS_ALLOWED_ACE>();
        let sid = std::ptr::addr_of!(allowed.SidStart).cast_mut().cast();
        if allowed.Mask != FILE_ALL_ACCESS || IsValidSid(sid) == 0 || EqualSid(sid, user.sid()) == 0 {
            return Err(NativeError::UnsafeObject);
        }
    }
    Ok(())
}

