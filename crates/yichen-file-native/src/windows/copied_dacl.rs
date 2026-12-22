use super::*;
use super::new_file_publication::{DaclEvidence, dacl_evidence, require_same_owner_group};
use sha2::{Digest, Sha256};
use windows_sys::Wdk::Storage::FileSystem::{NtQuerySecurityObject, NtSetSecurityObject};
use windows_sys::Wdk::System::SystemServices::RtlValidRelativeSecurityDescriptor;
use windows_sys::Win32::System::SystemServices::MAXIMUM_ALLOWED;

mod appcontainer_rx;
pub use appcontainer_rx::NativeFixedWebView2ReadExecuteGrant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeCopySourceDifference {
    pub phase: &'static str,
    pub identity: bool,
    pub object_type: bool,
    pub length: bool,
    pub change_time: bool,
    pub stable_dat: bool,
    pub dacl: Option<bool>,
    pub inheritance: Option<bool>,
}

impl NativeCopySourceDifference {
    fn snapshots(phase: &'static str, expected: ObjectSnapshot, actual: ObjectSnapshot) -> Self {
        Self { phase, identity: actual.identity != expected.identity, object_type: actual.directory != expected.directory,
            length: actual.length != expected.length, change_time: actual.change_time != expected.change_time,
            stable_dat: actual.creation_time != expected.creation_time || actual.last_write_time != expected.last_write_time
                || actual.attributes != expected.attributes,
            dacl: None, inheritance: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeCopySecurityError {
    pub stage: &'static str,
    pub cause: NativeError,
    pub windows_error: Option<u32>,
    pub source_difference: Option<NativeCopySourceDifference>,
}

impl std::fmt::Display for NativeCopySecurityError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:cause={}:win32={:?}", self.stage, self.cause, self.windows_error)?;
        if let Some(change) = self.source_difference {
            write!(formatter, ":source_check={}:diff(identity={},type={},length={},change_time={},stable_dat={},dacl={:?},inheritance={:?})",
                change.phase, change.identity, change.object_type, change.length, change.change_time,
                change.stable_dat, change.dacl, change.inheritance)?;
        }
        Ok(())
    }
}
impl std::error::Error for NativeCopySecurityError {}

impl NativeCopySecurityError {
    fn native(stage: &'static str, cause: NativeError) -> Self {
        Self { stage, cause, windows_error: None, source_difference: None }
    }
    fn win32(stage: &'static str, error: u32) -> Self {
        let cause = if matches!(error, ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD) {
            NativeError::AccessDenied
        } else { NativeError::Unavailable };
        Self { stage, cause, windows_error: Some(error), source_difference: None }
    }
}

type CopyResult<T> = Result<T, NativeCopySecurityError>;

const MAX_COPY_DESCRIPTOR_BYTES: u32 = 1024 * 1024;
const MIN_RELATIVE_DESCRIPTOR_BYTES: u32 = 20;

pub(super) struct CopyDescriptor(Vec<u64>);

impl CopyDescriptor {
    pub(super) fn as_ptr(&self) -> PSECURITY_DESCRIPTOR { self.0.as_ptr().cast_mut().cast() }
    fn as_mut_ptr(&mut self) -> PSECURITY_DESCRIPTOR { self.0.as_mut_ptr().cast() }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DatMetadata {
    creation_time: i64,
    last_access_time: i64,
    last_write_time: i64,
    attributes: u32,
}

impl DatMetadata {
    fn stable_eq(self, other: Self) -> bool {
        // DAT still attempts to copy access time, but reads/enumeration can
        // advance it. It is observation metadata, not a content/security version.
        self.creation_time == other.creation_time && self.last_write_time == other.last_write_time
            && self.attributes == other.attributes
    }
}

/// A source member only, opened relative to its held no-reparse parent.
/// No container/root ACL, owner, group, SACL or privilege is copied.
pub struct NativeCopySecurity {
    parent: NativeDirectory,
    name: OsString,
    snapshot: ObjectSnapshot,
    dat: DatMetadata,
    dacl: DaclEvidence,
    inheritance_control: u16,
}

/// The copied target identity stays pinned through required S and verification.
pub struct NativeCopiedSecurity<'source> {
    source: &'source NativeCopySecurity,
    file: File,
    _parent: NativeDirectory,
    snapshot: ObjectSnapshot,
    owner_group: CopyDescriptor,
}

impl NativeDirectory {
    pub fn capture_child_copy_security(&self, name: &OsStr, directory: bool) -> CopyResult<NativeCopySecurity> {
        let file = open_member(self, name, directory, false)?;
        let snapshot = member_snapshot(&file, self.0.scheme, directory, "source_identity")?;
        let dat = dat_metadata(&file, "source_metadata")?;
        let descriptor = read_descriptor(&file, DACL_SECURITY_INFORMATION, "dacl_read_source")?;
        let (_, dacl, inheritance_control) = supported_dacl(descriptor.as_ptr(), "dacl_validate_source")?;
        let actual = member_snapshot(&file, self.0.scheme, directory, "source_identity")?;
        if actual != snapshot {
            let mut error = NativeCopySecurityError::native("source_changed", NativeError::VersionConflict);
            error.source_difference = Some(NativeCopySourceDifference::snapshots("capture", snapshot, actual));
            return Err(error);
        }
        Ok(NativeCopySecurity { parent: self.clone(), name: name.to_owned(), snapshot, dat, dacl, inheritance_control })
    }
}

impl NativeCopySecurity {
    pub fn dacl_fingerprint(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"yichen.copied-member-dacl.v1\0");
        digest.update(self.dacl.sha256());
        digest.update(self.inheritance_control.to_le_bytes());
        digest.finalize().into()
    }

    pub fn verify_source(&self) -> CopyResult<()> {
        self.verified_source_descriptor("observe").map(|_| ())
    }

    /// Apply the same copy contract and request an OS file-data flush on the
    /// exact owned target before returning a regular-file receipt.
    pub fn apply_to_durable<'source>(&'source self, target_parent: &NativeDirectory,
        expected: ObjectIdentity) -> CopyResult<NativeCopiedSecurity<'source>> {
        self.apply_durable(target_parent, expected, false)
    }

    /// Preserve exact inherited source ACEs on a newly DAT-copied private
    /// member, without changing the enclosing protected directory.
    pub fn apply_private_copy<'source>(&'source self, private: &NativePrivateCopyDirectory,
        target_parent: &NativeDirectory, expected: ObjectIdentity, durable: bool) -> CopyResult<NativeCopiedSecurity<'source>> {
        if !private.pins_parent(target_parent) {
            return Err(NativeCopySecurityError::native("dacl_private_parent", NativeError::VersionConflict));
        }
        if durable { self.apply_durable(target_parent, expected, true) }
        else { self.apply(target_parent, expected, true) }
    }

    fn apply_durable<'source>(&'source self, target_parent: &NativeDirectory, expected: ObjectIdentity,
        private: bool) -> CopyResult<NativeCopiedSecurity<'source>> {
        if self.snapshot.directory { return self.apply(target_parent, expected, private); }
        let stage = "dacl_flush_target";
        let failure = |cause| NativeCopySecurityError::native(stage, cause);
        let raw = existing_name(&self.name).map_err(failure)?;
        let parent = Some(target_parent.handle().map_err(failure)?);
        let attrs = nt_open_with_access(parent, &raw, FILE_OPEN, false,
            FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE, FILE_SHARE_READ | FILE_SHARE_WRITE, null_mut())
            .map_err(failure)?;
        let before = member_snapshot(&attrs, target_parent.0.scheme, false, stage)?;
        if before.identity != expected { return Err(failure(NativeError::VersionConflict)); }
        let read_only = before.attributes & FILE_ATTRIBUTE_READONLY != 0;
        if read_only { copy_attributes(&attrs, before.attributes & !FILE_ATTRIBUTE_READONLY, stage)?; }
        // Retain write access across restoration of the original attributes
        // and DACL, which may deny a new write open.
        let flush = nt_open_with_access(parent, &raw, FILE_OPEN, false,
            FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES, FILE_SHARE_READ, null_mut());
        if read_only { copy_attributes(&attrs, before.attributes, stage)?; }
        let flush = flush.map_err(failure)?;
        if member_snapshot(&flush, target_parent.0.scheme, false, stage)?.identity != expected {
            return Err(failure(NativeError::VersionConflict));
        }
        let receipt = self.apply(target_parent, expected, private)?;
        flush.sync_all().map_err(|error| NativeCopySecurityError::win32(stage,
            error.raw_os_error().unwrap_or_default() as u32))?;
        Ok(receipt)
    }

    fn verified_source_descriptor(&self, phase: &'static str) -> CopyResult<CopyDescriptor> {
        let file = open_member(&self.parent, &self.name, self.snapshot.directory, false)?;
        let descriptor = read_descriptor(&file, DACL_SECURITY_INFORMATION, "dacl_reread_source")?;
        let (_, dacl, inheritance_control) = supported_dacl(descriptor.as_ptr(), "dacl_validate_source")?;
        let actual = member_snapshot(&file, self.parent.0.scheme, self.snapshot.directory, "source_identity")?;
        let dat = dat_metadata(&file, "source_metadata")?;
        if actual != self.snapshot || !dat.stable_eq(self.dat)
            || dacl != self.dacl || inheritance_control != self.inheritance_control {
            eprintln!("native.copy_source_changed:check_phase={phase}:snapshot_before={:?}:snapshot_after={actual:?}:dat_before={:?}:dat_after={dat:?}:dacl_changed={}:inheritance_before={:#x}:inheritance_after={inheritance_control:#x}",
                self.snapshot, self.dat, dacl != self.dacl, self.inheritance_control);
            let mut difference = NativeCopySourceDifference::snapshots(phase, self.snapshot, actual);
            difference.stable_dat |= !dat.stable_eq(self.dat);
            difference.dacl = Some(dacl != self.dacl);
            difference.inheritance = Some(inheritance_control != self.inheritance_control);
            let mut error = NativeCopySecurityError::native("source_changed", NativeError::VersionConflict);
            error.source_difference = Some(difference);
            return Err(error);
        }
        Ok(descriptor)
    }

    /// `expected` binds the member observed after DAT/inventory qualification,
    /// not the unobservable identity at which an external copier created it.
    pub fn apply_to<'source>(&'source self, target_parent: &NativeDirectory,
        expected: ObjectIdentity) -> CopyResult<NativeCopiedSecurity<'source>> {
        self.apply(target_parent, expected, false)
    }

    fn apply<'source>(&'source self, target_parent: &NativeDirectory, expected: ObjectIdentity,
        private: bool) -> CopyResult<NativeCopiedSecurity<'source>> {
        let mut descriptor = self.verified_source_descriptor("pre_apply")?;
        let file = open_member(target_parent, &self.name, self.snapshot.directory, true)?;
        let before = member_snapshot(&file, target_parent.0.scheme, self.snapshot.directory, "target_identity")?;
        if before.identity != expected {
            return Err(NativeCopySecurityError::native("target_binding_changed", NativeError::VersionConflict));
        }
        if before.identity == self.snapshot.identity {
            return Err(NativeCopySecurityError::native("target_aliases_source", NativeError::UnsafeObject));
        }
        let dat = dat_metadata(&file, "target_metadata")?;
        if !dat.stable_eq(self.dat)
            || (!before.directory && before.length != self.snapshot.length) {
            eprintln!("native.copy_target_dat_mismatch:source_dat={:?}:target_dat={dat:?}:source_length={}:target_snapshot={before:?}",
                self.dat, self.snapshot.length);
            return Err(NativeCopySecurityError::native("dat_mismatch", NativeError::VersionConflict));
        }
        let owner_group = read_descriptor(&file, OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION,
            "target_owner_group")?;
        if private {
            // An unprotected-to-unprotected NT update retains the target's
            // inherited ACEs, not the supplied source ACEs. Re-protect only
            // this private member before applying its complete source DACL.
            super::private_copy_directory::detach_inherited_copy_dacl(&file, before.directory)
                .map_err(|cause| NativeCopySecurityError::native("dacl_private_detach", cause))?;
        }
        // AUTO_INHERITED is the stored result; NT consumes AUTO_INHERIT_REQ to
        // produce it. Prepare only this independently owned write descriptor.
        let request = if self.inheritance_control & SE_DACL_AUTO_INHERITED != 0 { SE_DACL_AUTO_INHERIT_REQ } else { 0 };
        // SAFETY: this just-verified descriptor is valid and privately owned.
        if unsafe { SetSecurityDescriptorControl(descriptor.as_mut_ptr(), SE_DACL_AUTO_INHERIT_REQ, request) } == 0 {
            return Err(NativeCopySecurityError::win32("dacl_prepare_control", unsafe { GetLastError() }));
        }
        // SetSecurityInfo imposes auto-inheritance even on private creation.
        // Set only this held object's DACL, without user-mode child propagation
        // or owner/group/SACL effects. The unchanged verifier checks all bits.
        // SAFETY: the pinned member grants WRITE_DAC; this live descriptor owns
        // the validated non-NULL ACL and the matching inheritance request.
        let status = unsafe { NtSetSecurityObject(file.as_raw_handle(), DACL_SECURITY_INFORMATION, descriptor.as_ptr()) };
        if status < 0 {
            // SAFETY: pure NTSTATUS-to-Win32 diagnostic conversion.
            return Err(NativeCopySecurityError::win32("dacl_apply", unsafe { RtlNtStatusToDosError(status) }));
        }
        let after = member_snapshot(&file, target_parent.0.scheme, self.snapshot.directory, "target_identity")?;
        let after_dat = dat_metadata(&file, "target_metadata")?;
        if after.identity != before.identity || after.directory != before.directory
            || after.length != before.length || !after_dat.stable_eq(self.dat) {
            eprintln!("native.copy_target_changed:snapshot_before={before:?}:snapshot_after={after:?}:source_dat={:?}:target_dat_before={dat:?}:target_dat_after={after_dat:?}", self.dat);
            return Err(NativeCopySecurityError::native("target_changed", NativeError::EffectUncertain));
        }
        let file = if after.directory {
            // MAXIMUM_ALLOWED can grant DELETE; do not keep that access across
            // later no-delete ancestor opens. Re-pin read-only and recheck the
            // exact post-apply identity before proceeding to any child effect.
            drop(file);
            let pinned = open_member(target_parent, &self.name, true, false)?;
            let repinned = member_snapshot(&pinned, target_parent.0.scheme, true, "target_identity")?;
            if repinned != after {
                eprintln!("native.copy_target_changed:repin_before={after:?}:repin_after={repinned:?}");
                return Err(NativeCopySecurityError::native("target_changed", NativeError::EffectUncertain));
            }
            pinned
        } else { file };
        let receipt = NativeCopiedSecurity { source: self, file, _parent: target_parent.clone(),
            snapshot: after, owner_group };
        receipt.verify()?;
        Ok(receipt)
    }
}

fn copy_attributes(file: &File, attributes: u32, stage: &'static str) -> CopyResult<()> {
    let basic = FILE_BASIC_INFO { FileAttributes: if attributes == 0 { FILE_ATTRIBUTE_NORMAL } else { attributes },
        ..Default::default() };
    // SAFETY: held FILE_WRITE_ATTRIBUTES handle; zero timestamps preserve existing times.
    if unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileBasicInfo,
        (&basic as *const FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>() as u32) } == 0 {
        return Err(NativeCopySecurityError::win32(stage, unsafe { GetLastError() }));
    }
    Ok(())
}

impl NativeCopiedSecurity<'_> {
    pub fn verify(&self) -> CopyResult<()> {
        self.source.verified_source_descriptor("post_apply")?;
        let actual = member_snapshot(&self.file, self._parent.0.scheme, self.snapshot.directory, "target_identity")?;
        let descriptor = read_descriptor(&self.file,
            DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION, "dacl_verify_read")?;
        require_same_owner_group(self.owner_group.as_ptr(), descriptor.as_ptr())
            .map_err(|cause| NativeCopySecurityError::native("owner_group_changed", cause))?;
        let (_, dacl, inheritance_control) = supported_dacl(descriptor.as_ptr(), "dacl_verify")?;
        let dat = dat_metadata(&self.file, "target_metadata")?;
        if actual.identity != self.snapshot.identity || actual.directory != self.snapshot.directory
            || actual.length != self.snapshot.length || !dat.stable_eq(self.source.dat)
            || dacl != self.source.dacl || inheritance_control != self.source.inheritance_control {
            eprintln!("native.copy_dacl_or_metadata_mismatch:snapshot_expected={:?}:snapshot_actual={actual:?}:source_dat={:?}:target_dat={dat:?}:dacl_changed={}:inheritance_expected={:#x}:inheritance_actual={inheritance_control:#x}",
                self.snapshot, self.source.dat, dacl != self.source.dacl, self.source.inheritance_control);
            return Err(NativeCopySecurityError::native("dacl_or_metadata_mismatch", NativeError::EffectUncertain));
        }
        Ok(())
    }
}

fn open_member(parent: &NativeDirectory, name: &OsStr, directory: bool, target: bool) -> CopyResult<File> {
    let stage = if target { "dacl_open_target" } else { "dacl_open_source" };
    parent.require_strict().map_err(|cause| NativeCopySecurityError::native(stage, cause))?;
    let name = existing_name(name).map_err(|cause| NativeCopySecurityError::native(stage, cause))?;
    let access = if target && directory { MAXIMUM_ALLOWED | SYNCHRONIZE } else {
        READ_CONTROL | FILE_READ_ATTRIBUTES | SYNCHRONIZE | if target { WRITE_DAC } else { 0 }
    };
    nt_open_with_access(Some(parent.handle().map_err(|cause| NativeCopySecurityError::native(stage, cause))?), &name, FILE_OPEN, directory, access,
        FILE_SHARE_READ | FILE_SHARE_WRITE, null_mut())
        .map_err(|cause| NativeCopySecurityError::native(stage, cause))
}

fn member_snapshot(file: &File, scheme: WindowsIdentityScheme, directory: bool,
    stage: &'static str) -> CopyResult<ObjectSnapshot> {
    let snapshot = snapshot_with_scheme(file, scheme)
        .map_err(|cause| NativeCopySecurityError::native(stage, cause))?;
    if snapshot.directory != directory {
        return Err(NativeCopySecurityError::native(stage, NativeError::UnsafeObject));
    }
    Ok(snapshot)
}

fn dat_metadata(file: &File, stage: &'static str) -> CopyResult<DatMetadata> {
    let mut basic = FILE_BASIC_INFO::default();
    // SAFETY: live exact handle and correctly sized initialized metadata buffer.
    if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo,
        (&mut basic as *mut FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>() as u32) } == 0 {
        return Err(NativeCopySecurityError::win32(stage, unsafe { GetLastError() }));
    }
    Ok(DatMetadata { creation_time: basic.CreationTime, last_access_time: basic.LastAccessTime,
        last_write_time: basic.LastWriteTime, attributes: basic.FileAttributes })
}

pub(super) fn read_descriptor(file: &File, information: u32, stage: &'static str) -> CopyResult<CopyDescriptor> {
    if information == 0 || information & !(DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION) != 0 {
        return Err(NativeCopySecurityError::native(stage, NativeError::Unavailable));
    }
    // Win32 GetSecurityInfo can reshape a legacy DACL relative to its current
    // parent. Copy evidence must describe the persistent SD, not that view.
    query_descriptor(information, stage, |buffer, length, needed| {
        // SAFETY: held READ_CONTROL handle, non-SACL mask and caller-owned
        // aligned output; NT returns a self-relative descriptor in that buffer.
        unsafe { NtQuerySecurityObject(file.as_raw_handle(), information, buffer, length, needed) }
    })
}

fn query_descriptor(information: u32, stage: &'static str,
    mut query: impl FnMut(PSECURITY_DESCRIPTOR, u32, &mut u32) -> NTSTATUS) -> CopyResult<CopyDescriptor> {
    let mut needed = 0;
    let status = query(null_mut(), 0, &mut needed);
    if status != STATUS_BUFFER_TOO_SMALL {
        return Err(if status < 0 {
            // SAFETY: pure diagnostic mapping of the returned NTSTATUS.
            NativeCopySecurityError::win32(stage, unsafe { RtlNtStatusToDosError(status) })
        } else { NativeCopySecurityError::native(stage, NativeError::Unavailable) });
    }
    if !(MIN_RELATIVE_DESCRIPTOR_BYTES..=MAX_COPY_DESCRIPTOR_BYTES).contains(&needed) {
        return Err(NativeCopySecurityError::native(stage, NativeError::Unavailable));
    }
    let capacity = needed;
    let mut descriptor = CopyDescriptor(vec![0; (capacity as usize).div_ceil(size_of::<u64>())]);
    let status = query(descriptor.as_mut_ptr(), capacity, &mut needed);
    if status == STATUS_BUFFER_TOO_SMALL {
        return Err(NativeCopySecurityError::native(stage, NativeError::VersionConflict));
    }
    if status < 0 {
        // SAFETY: pure diagnostic mapping, no privilege or filesystem effect.
        return Err(NativeCopySecurityError::win32(stage, unsafe { RtlNtStatusToDosError(status) }));
    }
    if needed > capacity { return Err(NativeCopySecurityError::native(stage, NativeError::VersionConflict)); }
    if needed < MIN_RELATIVE_DESCRIPTOR_BYTES {
        return Err(NativeCopySecurityError::native(stage, NativeError::Unavailable));
    }
    // SAFETY: the native bounded validator receives the actual returned span,
    // before any ACL/SID pointer can be traversed. Vec owns aligned storage.
    if !unsafe { RtlValidRelativeSecurityDescriptor(descriptor.as_ptr(), needed, information) } {
        return Err(NativeCopySecurityError::native(stage, NativeError::Unavailable));
    }
    Ok(descriptor)
}

fn supported_dacl(descriptor: PSECURITY_DESCRIPTOR, stage: &'static str) -> CopyResult<(*mut ACL, DaclEvidence, u16)> {
    let (dacl, evidence) = dacl_evidence(descriptor)
        .map_err(|cause| NativeCopySecurityError::native(stage, cause))?;
    if dacl.is_null() || !matches!(evidence, DaclEvidence::Acl { .. }) {
        return Err(NativeCopySecurityError::native(stage, NativeError::Unavailable));
    }
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: descriptor was validated by the shared bounded DACL reader.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
        return Err(NativeCopySecurityError::win32(stage, unsafe { GetLastError() }));
    }
    if control & SE_DACL_AUTO_INHERIT_REQ != 0 {
        return Err(NativeCopySecurityError::native("dacl_request_control_not_persistent", NativeError::Unavailable));
    }
    Ok((dacl, evidence, control & (SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ)))
}

#[cfg(test)]
mod tests;
