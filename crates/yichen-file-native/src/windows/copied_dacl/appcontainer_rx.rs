use super::*;
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::System::SystemInformation::{OSVERSIONINFOEXW, OSVERSIONINFOW};
use windows_sys::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;

const APP_CONTAINER_RX: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
const PERSISTENT_DACL_CONTROL: u16 = SE_DACL_DEFAULTED | SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED;
const APP_CONTAINER_SIDS: [[u8; 16]; 2] = [
    [1, 2, 0, 0, 0, 0, 0, 15, 2, 0, 0, 0, 2, 0, 0, 0],
    [1, 2, 0, 0, 0, 0, 0, 15, 2, 0, 0, 0, 1, 0, 0, 0],
];

struct GrantState {
    file: File,
    _parent: NativeDirectory,
    before: ObjectSnapshot,
    dat: DatMetadata,
    original: CopyDescriptor,
    original_dacl: DaclEvidence,
    expected_dacl: DaclEvidence,
    control: u16,
    prepared: PreparedAcl,
}

/// A complete, read-only prepared Fixed WebView2 batch. No arbitrary path,
/// SID or access-mask mutation is exposed by this capability.
pub struct NativeFixedWebView2ReadExecuteGrant {
    runtime: NativeDirectory,
    members: Vec<(PathBuf, ObjectIdentity)>,
    grants: Vec<GrantState>,
}

struct PreparedAcl {
    _acl: Vec<u64>,
    descriptor: CopyDescriptor,
}

impl NativeDirectory {
    pub fn windows10_appcontainer_rx_required() -> CopyResult<bool> {
        let mut version = OSVERSIONINFOEXW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
            ..Default::default()
        };
        // SAFETY: the size selects the documented EXW output structure.
        let status = unsafe {
            RtlGetVersion((&mut version as *mut OSVERSIONINFOEXW).cast::<OSVERSIONINFOW>())
        };
        if status < 0 {
            return Err(NativeCopySecurityError::win32(
                "appcontainer_rx_os_version",
                unsafe { RtlNtStatusToDosError(status) },
            ));
        }
        if version.dwPlatformId != 2
            || version.dwMajorVersion == 0
            || version.dwBuildNumber == 0
            || !matches!(version.wProductType, 1..=3)
        {
            return Err(NativeCopySecurityError::native(
                "appcontainer_rx_os_version_invalid",
                NativeError::Unavailable,
            ));
        }
        Ok(windows10_client(
            version.dwMajorVersion,
            version.dwMinorVersion,
            version.dwBuildNumber,
            version.wProductType,
        ))
    }

    /// The caller supplies an already verified new program stage/slot, pinned
    /// by its current identity. Native checks independently enforce OS, actual
    /// stage/slot name, exact subtree and both real PE versions before any write.
    pub fn prepare_fixed_webview2_appcontainer_read_execute(
        &self,
        expected_root: ObjectSnapshot,
        expected_version: [u32; 4],
    ) -> CopyResult<Option<NativeFixedWebView2ReadExecuteGrant>> {
        if !Self::windows10_appcontainer_rx_required()? {
            return Ok(None);
        }
        self.require_strict()
            .map_err(|cause| failure("root", cause))?;
        if self.snapshot().map_err(|cause| failure("root", cause))? != expected_root {
            return Err(failure("root_changed", NativeError::VersionConflict));
        }
        let root = held_root_path(self.strict_file().map_err(|cause| failure("root", cause))?)?;
        if !program_stage_or_slot(&root) || expected_version[0] < 120 {
            return Err(failure(
                "scope_or_version_invalid",
                NativeError::UnsafeObject,
            ));
        }
        let runtime_parent = self
            .open_directory(OsStr::new("runtime"))
            .map_err(|cause| failure("runtime_parent", cause))?;
        let runtime = runtime_parent
            .open_directory(OsStr::new("webview2"))
            .map_err(|cause| failure("runtime", cause))?;
        for (name, kind) in [("msedgewebview2.exe", VFT_APP), ("msedge.dll", VFT_DLL)] {
            let file = runtime
                .open_file(OsStr::new(name), false)
                .map_err(|cause| failure("version_member", cause))?;
            let before = file
                .snapshot()
                .map_err(|cause| failure("version_member", cause))?;
            if pe_version(&root.join("runtime/webview2").join(name), kind)? != expected_version
                || file
                    .snapshot()
                    .map_err(|cause| failure("version_member", cause))?
                    != before
            {
                return Err(failure("version_mismatch", NativeError::VersionConflict));
            }
        }
        let root_snapshot = runtime
            .snapshot()
            .map_err(|cause| failure("runtime", cause))?;
        let mut grants = vec![prepare_member(
            &runtime_parent,
            OsStr::new("webview2"),
            root_snapshot,
        )?];
        let mut members = vec![(PathBuf::new(), root_snapshot.identity)];
        let mut pending = vec![(PathBuf::new(), runtime.clone())];
        while let Some((relative, parent)) = pending.pop() {
            for name in directory_names(&parent)? {
                let child = relative.join(&name);
                let snapshot = parent
                    .metadata(&name)
                    .map_err(|cause| failure("member", cause))?;
                grants.push(prepare_member(&parent, &name, snapshot)?);
                members.push((child.clone(), snapshot.identity));
                if members.len() > 100_000 {
                    return Err(failure("limit", NativeError::LimitExceeded));
                }
                if snapshot.directory {
                    pending.push((
                        child,
                        parent
                            .open_directory(&name)
                            .map_err(|cause| failure("member", cause))?,
                    ));
                }
            }
        }
        members.sort_by(|left, right| left.0.cmp(&right.0));
        if self.snapshot().map_err(|cause| failure("root", cause))? != expected_root {
            return Err(failure("root_changed", NativeError::VersionConflict));
        }
        Ok(Some(NativeFixedWebView2ReadExecuteGrant {
            runtime,
            members,
            grants,
        }))
    }
}

fn failure(stage: &'static str, cause: NativeError) -> NativeCopySecurityError {
    NativeCopySecurityError::native(
        match stage {
            "root" => "appcontainer_rx_root",
            "root_changed" => "appcontainer_rx_root_changed",
            "scope_or_version_invalid" => "appcontainer_rx_scope_or_version_invalid",
            "runtime_parent" => "appcontainer_rx_runtime_parent",
            "runtime" => "appcontainer_rx_runtime",
            "version_member" => "appcontainer_rx_version_member",
            "version_mismatch" => "appcontainer_rx_version_mismatch",
            "member" => "appcontainer_rx_member",
            "limit" => "appcontainer_rx_limit",
            _ => "appcontainer_rx_unavailable",
        },
        cause,
    )
}

fn windows10_client(major: u32, minor: u32, build: u32, product: u8) -> bool {
    major == 10 && minor == 0 && (10240..22000).contains(&build) && product == 1
}

fn program_stage_or_slot(path: &Path) -> bool {
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    {
        return false;
    }
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    if let Some(stage) = name.strip_prefix(".yichen-install-stage-") {
        let parts = stage.split('-').collect::<Vec<_>>();
        return parts.len() == 3
            && !parts[0].is_empty()
            && parts[0].bytes().all(|byte| byte.is_ascii_digit())
            && parts[1..].iter().all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            });
    }
    name.len() == 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && path
            .parent()
            .and_then(Path::file_name)
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.eq_ignore_ascii_case("releases"))
}

fn held_root_path(file: &File) -> CopyResult<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    // SAFETY: exact held directory and a finite UTF-16 output buffer.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            VOLUME_NAME_DOS,
        )
    };
    if length == 0 || length as usize >= buffer.len() {
        return Err(failure("root", NativeError::Unavailable));
    }
    buffer.truncate(length as usize);
    Ok(PathBuf::from(OsString::from_wide(&buffer)))
}

fn pe_version(path: &Path, kind: VS_FIXEDFILEINFO_FILE_TYPE) -> CopyResult<[u32; 4]> {
    let mut path = path.as_os_str().encode_wide().collect::<Vec<_>>();
    path.push(0);
    let mut ignored = 0;
    // SAFETY: immutable terminated path beneath held no-reparse ancestors.
    let length = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), &mut ignored) };
    if length == 0 || length > 1024 * 1024 {
        return Err(failure("version_member", NativeError::Unavailable));
    }
    let mut buffer = vec![0u64; (length as usize).div_ceil(size_of::<u64>())];
    let mut value = null_mut();
    let mut returned = 0;
    // SAFETY: bounded owned output and root query; DLL/EXE code is never loaded.
    if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, length, buffer.as_mut_ptr().cast()) } == 0
        || unsafe {
            VerQueryValueW(
                buffer.as_ptr().cast(),
                [b'\\' as u16, 0].as_ptr(),
                &mut value,
                &mut returned,
            )
        } == 0
    {
        return Err(failure("version_member", NativeError::Unavailable));
    }
    let offset = (value as usize)
        .checked_sub(buffer.as_ptr() as usize)
        .ok_or_else(|| failure("version_member", NativeError::Unavailable))?;
    if returned < size_of::<VS_FIXEDFILEINFO>() as u32
        || offset
            .checked_add(returned as usize)
            .is_none_or(|end| end > length as usize)
    {
        return Err(failure("version_member", NativeError::Unavailable));
    }
    // SAFETY: the returned structure span was just bounded against its owner.
    let version = unsafe { std::ptr::read_unaligned(value.cast::<VS_FIXEDFILEINFO>()) };
    if version.dwSignature != 0xfeef04bd || u32::try_from(kind).ok() != Some(version.dwFileType) {
        return Err(failure("version_member", NativeError::Unavailable));
    }
    Ok([
        version.dwFileVersionMS >> 16,
        version.dwFileVersionMS & 0xffff,
        version.dwFileVersionLS >> 16,
        version.dwFileVersionLS & 0xffff,
    ])
}

fn directory_names(parent: &NativeDirectory) -> CopyResult<Vec<OsString>> {
    let mut names = Vec::new();
    loop {
        let (page, more) = parent
            .list_page(names.len(), 4096)
            .map_err(|cause| failure("member", cause))?;
        names.extend(page);
        if names.len() > 100_000 {
            return Err(failure("limit", NativeError::LimitExceeded));
        }
        if !more {
            return Ok(names);
        }
    }
}

fn prepare_member(
    parent: &NativeDirectory,
    name: &OsStr,
    expected: ObjectSnapshot,
) -> CopyResult<GrantState> {
    let name = existing_name(name).map_err(|cause| failure("member", cause))?;
    // Only this private helper can address an individual child; callers receive
    // only the complete OS/version/scope-qualified fixed-runtime capability.
    let file = nt_open_with_access(
        Some(parent.handle().map_err(|cause| failure("member", cause))?),
        &name,
        FILE_OPEN,
        expected.directory,
        READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        null_mut(),
    )
    .map_err(|cause| failure("member", cause))?;
    let before = member_snapshot(
        &file,
        parent.0.scheme,
        expected.directory,
        "appcontainer_rx_identity",
    )?;
    if before != expected {
        return Err(failure("member", NativeError::VersionConflict));
    }
    let dat = dat_metadata(&file, "appcontainer_rx_metadata")?;
    let original = read_descriptor(
        &file,
        DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION,
        "appcontainer_rx_read",
    )?;
    let (_, original_dacl, _) = supported_dacl(original.as_ptr(), "appcontainer_rx_dacl")?;
    let control = persistent_control(original.as_ptr())?;
    let expected_dacl = plan_dacl(&original_dacl, expected.directory)?;
    let prepared = PreparedAcl::new(&expected_dacl, control)?;
    let state = GrantState {
        file,
        _parent: parent.clone(),
        before,
        dat,
        original,
        original_dacl,
        expected_dacl,
        control,
        prepared,
    };
    state.verify(false)?;
    Ok(state)
}

fn persistent_control(descriptor: PSECURITY_DESCRIPTOR) -> CopyResult<u16> {
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: caller owns the bounded, validated descriptor.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
        return Err(NativeCopySecurityError::win32(
            "appcontainer_rx_control",
            unsafe { GetLastError() },
        ));
    }
    if control & SE_DACL_AUTO_INHERIT_REQ != 0 {
        return Err(NativeCopySecurityError::native(
            "appcontainer_rx_pending_inheritance",
            NativeError::Unavailable,
        ));
    }
    Ok(control & PERSISTENT_DACL_CONTROL)
}

fn rx_ace(sid: &[u8; 16], directory: bool) -> Vec<u8> {
    let mut ace = vec![
        0,
        if directory {
            (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) as u8
        } else {
            0
        },
        24,
        0,
    ];
    ace.extend_from_slice(&APP_CONTAINER_RX.to_le_bytes());
    ace.extend_from_slice(sid);
    ace
}

fn plan_dacl(original: &DaclEvidence, directory: bool) -> CopyResult<DaclEvidence> {
    let DaclEvidence::Acl {
        protected,
        revision,
        aces,
    } = original
    else {
        return Err(NativeCopySecurityError::native(
            "appcontainer_rx_nonconcrete_dacl",
            NativeError::Unavailable,
        ));
    };
    let mut inherited_at = aces.len();
    let mut explicit_allow = false;
    for (index, ace) in aces.iter().enumerate() {
        if ace.len() < 16
            || !matches!(ace[0], 0 | 1)
            || ace[1] & !0x1f != 0
            || usize::from(u16::from_le_bytes([ace[2], ace[3]])) != ace.len()
            || ace[8] != 1
            || ace[9] > 15
            || 16 + usize::from(ace[9]) * 4 != ace.len()
        {
            return Err(NativeCopySecurityError::native(
                "appcontainer_rx_unsupported_ace",
                NativeError::Unavailable,
            ));
        }
        if u32::from(ace[1]) & INHERITED_ACE != 0 {
            inherited_at = inherited_at.min(index);
            if ace[0] == 1 {
                return Err(NativeCopySecurityError::native(
                    "appcontainer_rx_inherited_deny_not_supported",
                    NativeError::Unavailable,
                ));
            }
        } else {
            if inherited_at != aces.len() || (ace[0] == 1 && explicit_allow) {
                return Err(NativeCopySecurityError::native(
                    "appcontainer_rx_noncanonical_dacl",
                    NativeError::Unavailable,
                ));
            }
            explicit_allow |= ace[0] == 0;
        }
    }
    let additions = APP_CONTAINER_SIDS
        .iter()
        .map(|sid| rx_ace(sid, directory))
        .filter(|ace| !aces.contains(ace))
        .collect::<Vec<_>>();
    let mut expected = aces.clone();
    // Existing deny ACEs remain before the new allows. Existing ACE bytes and
    // their relative order never change; inherited-deny ambiguity fails closed.
    expected.splice(inherited_at..inherited_at, additions);
    Ok(DaclEvidence::Acl {
        protected: *protected,
        revision: *revision,
        aces: expected,
    })
}

impl PreparedAcl {
    fn new(expected: &DaclEvidence, control: u16) -> CopyResult<Self> {
        let DaclEvidence::Acl { revision, aces, .. } = expected else {
            return Err(NativeCopySecurityError::native(
                "appcontainer_rx_nonconcrete_dacl",
                NativeError::Unavailable,
            ));
        };
        let length = aces
            .iter()
            .try_fold(size_of::<ACL>(), |total, ace| total.checked_add(ace.len()))
            .filter(|length| *length <= u16::MAX as usize)
            .ok_or_else(|| {
                NativeCopySecurityError::native(
                    "appcontainer_rx_acl_too_large",
                    NativeError::Unavailable,
                )
            })?;
        let mut acl = vec![0u64; length.div_ceil(size_of::<u64>())];
        let pointer = acl.as_mut_ptr().cast::<ACL>();
        let mut descriptor = CopyDescriptor(vec![
            0;
            size_of::<SECURITY_DESCRIPTOR>()
                .div_ceil(size_of::<u64>())
        ]);
        // SAFETY: aligned owned buffers, bounded ACE spans, original revision.
        if unsafe { InitializeAcl(pointer, length as u32, u32::from(*revision)) } == 0 {
            return Err(NativeCopySecurityError::win32(
                "appcontainer_rx_build_acl",
                unsafe { GetLastError() },
            ));
        }
        for ace in aces {
            if unsafe {
                AddAce(
                    pointer,
                    u32::from(*revision),
                    u32::MAX,
                    ace.as_ptr().cast(),
                    ace.len() as u32,
                )
            } == 0
            {
                return Err(NativeCopySecurityError::win32(
                    "appcontainer_rx_build_ace",
                    unsafe { GetLastError() },
                ));
            }
        }
        let request = if control & SE_DACL_AUTO_INHERITED != 0 {
            SE_DACL_AUTO_INHERIT_REQ
        } else {
            0
        };
        // SAFETY: the absolute descriptor and its ACL remain alive together.
        if unsafe {
            InitializeSecurityDescriptor(descriptor.as_mut_ptr(), SECURITY_DESCRIPTOR_REVISION)
        } == 0
            || unsafe {
                SetSecurityDescriptorDacl(
                    descriptor.as_mut_ptr(),
                    1,
                    pointer,
                    i32::from(control & SE_DACL_DEFAULTED != 0),
                )
            } == 0
            || unsafe {
                SetSecurityDescriptorControl(
                    descriptor.as_mut_ptr(),
                    SE_DACL_PROTECTED | SE_DACL_AUTO_INHERIT_REQ,
                    (control & SE_DACL_PROTECTED) | request,
                )
            } == 0
        {
            return Err(NativeCopySecurityError::win32(
                "appcontainer_rx_build_descriptor",
                unsafe { GetLastError() },
            ));
        }
        Ok(Self {
            _acl: acl,
            descriptor,
        })
    }
}

impl GrantState {
    fn verify(&self, applied: bool) -> CopyResult<()> {
        let actual = member_snapshot(
            &self.file,
            self._parent.0.scheme,
            self.before.directory,
            "appcontainer_rx_identity",
        )?;
        let dat = dat_metadata(&self.file, "appcontainer_rx_metadata")?;
        let descriptor = read_descriptor(
            &self.file,
            DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION,
            "appcontainer_rx_verify",
        )?;
        require_same_owner_group(self.original.as_ptr(), descriptor.as_ptr()).map_err(|cause| {
            NativeCopySecurityError::native("appcontainer_rx_owner_group_changed", cause)
        })?;
        let (_, dacl, _) = supported_dacl(descriptor.as_ptr(), "appcontainer_rx_verify")?;
        let expected = if applied {
            &self.expected_dacl
        } else {
            &self.original_dacl
        };
        if (!applied && actual != self.before)
            || actual.identity != self.before.identity
            || actual.directory != self.before.directory
            || actual.length != self.before.length
            || !dat.stable_eq(self.dat)
            || dacl != *expected
            || persistent_control(descriptor.as_ptr())? != self.control
        {
            return Err(NativeCopySecurityError::native(
                "appcontainer_rx_readback_changed",
                if applied {
                    NativeError::EffectUncertain
                } else {
                    NativeError::VersionConflict
                },
            ));
        }
        Ok(())
    }
}

impl NativeFixedWebView2ReadExecuteGrant {
    pub fn apply(self) -> CopyResult<u64> {
        // Every member's descriptor was built and checked before this method
        // became available. Recheck the whole batch before its first write.
        for grant in &self.grants {
            grant.verify(false)?;
        }
        for grant in &self.grants {
            if grant.original_dacl != grant.expected_dacl {
                // SAFETY: held child only, DACL only. No Win32 child propagation,
                // parent ACL, owner/group, SACL or token/privilege change occurs.
                let status = unsafe {
                    NtSetSecurityObject(
                        grant.file.as_raw_handle(),
                        DACL_SECURITY_INFORMATION,
                        grant.prepared.descriptor.as_ptr(),
                    )
                };
                if status < 0 {
                    return Err(NativeCopySecurityError::win32(
                        "appcontainer_rx_apply",
                        unsafe { RtlNtStatusToDosError(status) },
                    ));
                }
            }
        }
        for grant in &self.grants {
            grant.verify(true)?;
        }
        let mut actual = vec![(
            PathBuf::new(),
            self.runtime
                .snapshot()
                .map_err(|cause| failure("runtime", cause))?
                .identity,
        )];
        let mut pending = vec![(PathBuf::new(), self.runtime.clone())];
        while let Some((relative, parent)) = pending.pop() {
            for name in directory_names(&parent)? {
                let child = relative.join(&name);
                let snapshot = parent
                    .metadata(&name)
                    .map_err(|cause| failure("member", cause))?;
                actual.push((child.clone(), snapshot.identity));
                if actual.len() > 100_000 {
                    return Err(failure("limit", NativeError::LimitExceeded));
                }
                if snapshot.directory {
                    pending.push((
                        child,
                        parent
                            .open_directory(&name)
                            .map_err(|cause| failure("member", cause))?,
                    ));
                }
            }
        }
        actual.sort_by(|left, right| left.0.cmp(&right.0));
        if actual != self.members {
            return Err(failure("member", NativeError::EffectUncertain));
        }
        Ok(self.grants.len() as u64)
    }
}

#[cfg(test)]
mod tests;
