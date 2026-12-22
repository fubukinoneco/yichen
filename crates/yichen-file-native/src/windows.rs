use std::{
    ffi::{OsStr, OsString, c_void},
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    mem::{offset_of, size_of},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle as StdOwnedHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
};
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_CREATE, FILE_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
            FILE_RENAME_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT, FILE_WRITE_THROUGH, FileRenameInformation,
            NtCreateFile, NtSetInformationFile,
        },
    },
    Win32::{
        Foundation::*,
        NetworkManagement::WNet::*,
        Security::{Authorization::*, *},
        Storage::FileSystem::*,
        System::{
            IO::IO_STATUS_BLOCK,
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            Threading::{CreateMutexW, GetCurrentProcess, OpenProcessToken},
            WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE, DRIVE_REMOVABLE},
        },
    },
};

use crate::{
    NativeError, ObjectIdentity, ObjectSnapshot, WindowsFileIdentity, WindowsIdentityScheme,
    validate_new_name,
};

mod private_staging_io;
pub use private_staging_io::{NativeOwnedStaging, PrivateStagingFile};
mod staged_file_writer;
pub use staged_file_writer::NativeStagedFileWriter;
mod private_control_security;
pub use private_control_security::NativePrivateControlSecurity;
mod private_copy_directory;
pub use private_copy_directory::NativePrivateCopyDirectory;
mod private_library_io;
pub use private_library_io::NativePrivateLibraryTarget;
mod identity_binding;
pub use identity_binding::{
    WindowsContinuityProfile, WindowsDirectoryIdentityProof, WindowsRootContinuityEvidence,
    WindowsSourceProvider,
};
use identity_binding::{choose_connected_scheme, snapshot_with_provider, snapshot_with_scheme};
mod network_profile;
mod identity_evidence;
mod available_space;
pub use available_space::{WindowsAvailableSpace, WindowsCapacityNamespace};
mod owner_lease;
#[cfg(feature = "project-publication-fixture")]
mod publication_barrier;
#[cfg(feature = "project-publication-fixture")]
pub use publication_barrier::{ProjectNewFile, ProjectPublicationBarrier};
mod overwrite;
pub use overwrite::{NativeOverwrite, OverwriteInfo, OverwritePhase, OverwriteStep};
mod directory_move;
mod recycle;
mod recycle_purge;
pub use recycle_purge::{NativePurgeCursor, NativePurgeEntry, NativePurgePage, NativePurgeRefusal, NativePurgeRemoval, PURGE_PAGE_LIMIT};
mod new_file_publication;
pub use new_file_publication::NewFilePublication;
mod move_file_streams;
pub use move_file_streams::{MoveDirectoryMetadata, MoveDirectoryStageProof, MoveFileExtendedAttribute, MoveFileMetadata, MoveFileMetadataCheck,
    MoveFilePublicationProof, MoveFileRetirementProof, MoveFileStageMetadataProof, MoveFileStream,
    NativeMoveFilePublicationReady, NativeMoveFileSource, NativeMoveFileStage};
mod copied_dacl;
pub use copied_dacl::{NativeFixedWebView2ReadExecuteGrant,
    NativeCopiedSecurity, NativeCopySecurity, NativeCopySecurityError, NativeCopySourceDifference};
mod os_version;
pub use os_version::{Windows11X64SupportError, require_windows_11_x64};
mod metadata_batch;
mod list_observed;
mod display_cursor;
pub use display_cursor::{NativeDisplayCursor, DISPLAY_SCAN_LIMIT, DISPLAY_LIST_PAGE_LIMIT,
    DISPLAY_SNAPSHOT_BYTE_LIMIT, DISPLAY_METADATA_POOL_BYTE_LIMIT};
mod member_name_snapshot;
pub use member_name_snapshot::NativeMemberNameSnapshot;
#[cfg(feature = "read-diagnostics")]
mod security_diagnostics;
mod browse_read;
pub use identity_evidence::{
    NativeConnectedRootIdentityEvidence, WindowsApiEvidence, WindowsHandleIdentityEvidence,
    WindowsObjectMetadata, WindowsRemoteProtocolEvidence, WindowsRouteKind, WindowsVolumeEvidence,
};

/// A lifetime lease, not thread-affine mutex ownership. Reject an existing
/// object rather than waiting or taking over while its native worker is alive.
pub struct NativeDomainOwnerLease {
    _handle: StdOwnedHandle,
    digest: String,
}
impl NativeDomainOwnerLease {
    pub fn acquire(trusted_database_module_digest: &str) -> Result<Self, NativeError> {
        if trusted_database_module_digest.len() != 64
            || !trusted_database_module_digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
        {
            return Err(NativeError::InvalidName);
        }
        let name: Vec<u16> = format!("Global\\YichenLocalFiles-{trusted_database_module_digest}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let user = current_user()?;
        let mut sid_text = null_mut();
        // SAFETY: live token buffer retains its SID; LocalFree owns the output.
        if unsafe { ConvertSidToStringSidW(user.sid(), &mut sid_text) } == 0 {
            return Err(NativeError::Unavailable);
        }
        let sid_text = LocalAllocation(sid_text.cast());
        let sid = allocated_string(sid_text.0.cast())?;
        let text: Vec<_> = format!("D:P(A;;0x001F0001;;;{sid})")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut descriptor = null_mut();
        // SAFETY: bounded NUL-terminated SDDL and live output; no privileges.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(NativeError::Unavailable);
        }
        let descriptor = LocalAllocation(descriptor);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        // SAFETY: all inputs remain alive. FALSE intentionally acquires no
        // thread ownership; the object existence is the process lifetime fence.
        let handle = unsafe { CreateMutexW(&attributes, 0, name.as_ptr()) };
        let error = unsafe { GetLastError() };
        if handle.is_null() {
            return Err(if error == ERROR_ACCESS_DENIED {
                NativeError::AccessDenied
            } else {
                NativeError::Unavailable
            });
        }
        let handle = unsafe { StdOwnedHandle::from_raw_handle(handle) };
        if error == ERROR_ALREADY_EXISTS {
            return Err(NativeError::Conflict);
        }
        Ok(Self { _handle: handle, digest: trusted_database_module_digest.to_owned() })
    }
}

#[derive(Debug, Clone)]
pub struct ConnectedRoot {
    pub path: PathBuf,
    pub source: OsString,
    pub label: String,
    pub network: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LogicalDrive(u8);
impl LogicalDrive {
    pub fn new(letter: u8) -> Result<Self, NativeError> {
        if !letter.is_ascii_uppercase() { return Err(NativeError::InvalidName); }
        Ok(Self(letter))
    }
    pub fn letter(self) -> u8 { self.0 }
    pub fn label(self) -> String { format!("{}:\\", char::from(self.0)) }
    pub fn from_path(path: &Path) -> Option<Self> {
        match path.components().next()? {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Self::new(letter.to_ascii_uppercase()).ok(),
                _ => None,
            },
            _ => None,
        }
    }
}

fn parse_logical_drive_strings(names: &[u16]) -> Result<Vec<LogicalDrive>, NativeError> {
    if names.len() < 5 || names.len() > 26 * 4 + 1 || !names.ends_with(&[0, 0])
        || (names.len() - 1) % 4 != 0 {
        return Err(NativeError::Unavailable);
    }
    let mut drives = Vec::new();
    for name in names[..names.len() - 1].chunks_exact(4) {
        if name[1..] != [u16::from(b':'), u16::from(b'\\'), 0] { return Err(NativeError::Unavailable); }
        let letter = u8::try_from(name[0]).map_err(|_| NativeError::Unavailable)?.to_ascii_uppercase();
        let drive = LogicalDrive::new(letter).map_err(|_| NativeError::Unavailable)?;
        if drives.contains(&drive) { return Err(NativeError::Unavailable); }
        drives.push(drive);
    }
    Ok(drives)
}

/// Namespace strings only: no drive type, provider query or filesystem open.
pub fn discover_logical_drives() -> Result<Vec<LogicalDrive>, NativeError> {
    let mut names = vec![0u16; 4096];
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::LogicalDriveIndex);
    // SAFETY: the live UTF-16 buffer covers the advertised capacity, including its final NUL.
    let count = unsafe { GetLogicalDriveStringsW(names.len() as u32, names.as_mut_ptr()) } as usize;
    if count == 0 || count >= names.len() { return Err(NativeError::Unavailable); }
    parse_logical_drive_strings(&names[..=count])
}

/// Classification/source capture is explicit and is not an entity or operation grant.
pub fn resolve_logical_drive(drive: LogicalDrive) -> Result<ConnectedRoot, NativeError> {
    let label = drive.label();
    let path = PathBuf::from(&label);
    let terminated: Vec<_> = label.encode_utf16().chain(std::iter::once(0)).collect();
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::DriveType);
    // SAFETY: bounded, terminated single drive path; no connection or credentials are changed.
    let kind = unsafe { GetDriveTypeW(terminated.as_ptr()) };
    let (source, network) = match kind {
        DRIVE_FIXED | DRIVE_REMOVABLE => (path.as_os_str().to_owned(), false),
        DRIVE_REMOTE => (ConnectedDriveMapping::query(drive.letter())?.remote, true),
        _ => return Err(NativeError::Unavailable),
    };
    Ok(ConnectedRoot { path, source, label, network })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConnectedDriveMapping {
    letter: u8,
    remote: OsString,
    raw_native_route: Vec<u16>,
    device_links: Vec<(Vec<u16>, Vec<u16>)>,
    native_route: Vec<u16>,
}
impl ConnectedDriveMapping {
    fn query(letter: u8) -> Result<Self, NativeError> {
        if !letter.is_ascii_uppercase() {
            return Err(NativeError::InvalidName);
        }
        let local = [u16::from(letter), b':' as u16, 0];
        let mut remote = vec![0u16; 32768];
        let mut length = remote.len() as u32;
        // SAFETY: fixed one-device query, bounded live buffers; no connection or credentials.
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::NetworkConnection);
        let status =
            unsafe { WNetGetConnectionW(local.as_ptr(), remote.as_mut_ptr(), &mut length) };
        #[cfg(test)]
        eprintln!("fixture WNetGetConnection({letter}): {status:#x}");
        if status != NO_ERROR {
            return Err(NativeError::SourceUnavailable);
        }
        let end = remote
            .iter()
            .position(|c| *c == 0)
            .ok_or(NativeError::Unavailable)?;
        let remote = OsString::from_wide(&remote[..end]);
        let mut routes = vec![0u16; 32768];
        // SAFETY: non-NULL input means only this device, never device enumeration.
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::DriveMapping);
        let count =
            unsafe { QueryDosDeviceW(local.as_ptr(), routes.as_mut_ptr(), routes.len() as u32) }
                as usize;
        #[cfg(test)]
        if count == 0 {
            eprintln!("fixture QueryDosDevice({letter}) error={:#x}", unsafe {
                GetLastError()
            });
        }
        if count == 0 || count >= routes.len() {
            return Err(NativeError::Unavailable);
        }
        // Microsoft specifies the first string as current; subsequent strings
        // are old mappings and must never be selected as alternative sources.
        let end = routes[..count]
            .iter()
            .position(|c| *c == 0)
            .ok_or(NativeError::Unavailable)?;
        let raw_native_route = routes[..end].to_vec();
        if !raw_native_route.starts_with(&"\\Device\\".encode_utf16().collect::<Vec<_>>()) {
            return Err(NativeError::Unavailable);
        }
        let (native_route, device_links) = resolve_connected_device_aliases(&raw_native_route)?;
        Ok(Self {
            letter,
            remote,
            raw_native_route,
            device_links,
            native_route,
        })
    }
    fn unchanged(&self) -> Result<(), NativeError> {
        if Self::query(self.letter)? != *self {
            return Err(NativeError::VersionConflict);
        }
        Ok(())
    }
}

type OpenSymbolicLink =
    unsafe extern "system" fn(*mut HANDLE, u32, *const OBJECT_ATTRIBUTES) -> NTSTATUS;
type QuerySymbolicLink =
    unsafe extern "system" fn(HANDLE, *mut UNICODE_STRING, *mut u32) -> NTSTATUS;

struct DeviceAliasApi {
    open: OpenSymbolicLink,
    query: QuerySymbolicLink,
}
impl DeviceAliasApi {
    fn load() -> Result<Self, NativeError> {
        let module_name: Vec<u16> = "ntdll.dll"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: query the module already loaded by Windows; no DLL search or load.
        let module = unsafe { GetModuleHandleW(module_name.as_ptr()) };
        if module.is_null() {
            return Err(NativeError::Unavailable);
        }
        // Microsoft documents runtime lookup for these two exact ntdll exports.
        // SAFETY: function names are terminated and the module remains loaded.
        let open = unsafe { GetProcAddress(module, b"NtOpenSymbolicLinkObject\0".as_ptr()) }
            .ok_or(NativeError::Unavailable)?;
        let query = unsafe { GetProcAddress(module, b"NtQuerySymbolicLinkObject\0".as_ptr()) }
            .ok_or(NativeError::Unavailable)?;
        Ok(Self {
            // SAFETY: exact published Windows ABI; never used for arbitrary exports.
            open: unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, OpenSymbolicLink>(open)
            },
            query: unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, QuerySymbolicLink>(
                    query,
                )
            },
        })
    }
    fn target(&self, name: &[u16]) -> Result<Option<Vec<u16>>, NativeError> {
        let bytes = u16::try_from(
            name.len()
                .checked_mul(2)
                .ok_or(NativeError::LimitExceeded)?,
        )
        .map_err(|_| NativeError::LimitExceeded)?;
        let mut name = name.to_vec();
        let mut unicode = UNICODE_STRING {
            Length: bytes,
            MaximumLength: bytes,
            Buffer: name.as_mut_ptr(),
        };
        let attrs = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: null_mut(),
            ObjectName: &mut unicode,
            // The typed API opens the link itself. Explicit OBJ_OPENLINK is
            // rejected by the tested Windows implementation, even without
            // OBJ_DONT_REPARSE. File opens below retain both no-reparse flags.
            Attributes: 0,
            SecurityDescriptor: null_mut(),
            SecurityQualityOfService: null_mut(),
        };
        let mut handle = null_mut();
        // SAFETY: the exact device-object name came from this drive's Windows
        // mapping, not a filesystem path or an RPC. Access is SYMBOLIC_LINK_QUERY.
        let status = unsafe { (self.open)(&mut handle, 1, &attrs) };
        #[cfg(test)]
        eprintln!(
            "fixture NtOpenSymbolicLinkObject({:?}): {status:#x}",
            OsString::from_wide(&name)
        );
        if status == STATUS_OBJECT_TYPE_MISMATCH {
            if !handle.is_null() {
                unsafe {
                    CloseHandle(handle);
                }
            }
            return Ok(None);
        }
        if status < 0 || handle.is_null() {
            if !handle.is_null() {
                unsafe {
                    CloseHandle(handle);
                }
            }
            return Err(if status == STATUS_ACCESS_DENIED {
                NativeError::AccessDenied
            } else {
                NativeError::Unavailable
            });
        }
        let handle = unsafe { StdOwnedHandle::from_raw_handle(handle) };
        // UNICODE_STRING.MaximumLength is a byte-sized u16, not a character count.
        let mut buffer = vec![0u16; 32767];
        let mut target = UNICODE_STRING {
            Length: 0,
            MaximumLength: 65534,
            Buffer: buffer.as_mut_ptr(),
        };
        let mut returned = 0;
        // SAFETY: owned typed link handle, bounded live Unicode/output buffers.
        let status = unsafe { (self.query)(handle.as_raw_handle(), &mut target, &mut returned) };
        #[cfg(test)]
        eprintln!(
            "fixture NtQuerySymbolicLinkObject: {status:#x}, length={}, returned={returned}",
            target.Length
        );
        if status == STATUS_BUFFER_TOO_SMALL || status == STATUS_BUFFER_OVERFLOW {
            return Err(NativeError::LimitExceeded);
        }
        if status < 0 {
            return Err(NativeError::Unavailable);
        }
        let length = usize::from(target.Length);
        if length == 0 || length % 2 != 0 || length > usize::from(target.MaximumLength) {
            return Err(NativeError::UnsafeObject);
        }
        buffer.truncate(length / 2);
        if buffer.contains(&0) {
            return Err(NativeError::UnsafeObject);
        }
        Ok(Some(buffer))
    }
}

/// Resolve only local device aliases returned for one connected drive. Modern
/// redirector names may themselves be Object Manager links to MUP; they are not
/// filesystem junctions. All subsequent filesystem opens still prohibit reparse.
fn resolve_connected_device_aliases(
    route: &[u16],
) -> Result<(Vec<u16>, Vec<(Vec<u16>, Vec<u16>)>), NativeError> {
    let api = DeviceAliasApi::load()?;
    resolve_connected_device_aliases_with(route, |name| api.target(name))
}
fn resolve_connected_device_aliases_with(
    route: &[u16],
    mut query: impl FnMut(&[u16]) -> Result<Option<Vec<u16>>, NativeError>,
) -> Result<(Vec<u16>, Vec<(Vec<u16>, Vec<u16>)>), NativeError> {
    let prefix: Vec<u16> = "\\Device\\".encode_utf16().collect();
    let mut resolved = route.to_vec();
    let mut links = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..4 {
        if !resolved.starts_with(&prefix) {
            return Err(NativeError::UnsafeObject);
        }
        let end = resolved[prefix.len()..]
            .iter()
            .position(|c| *c == b'\\' as u16)
            .map_or(resolved.len(), |offset| prefix.len() + offset);
        if end == prefix.len() {
            return Err(NativeError::UnsafeObject);
        }
        let device = resolved[..end].to_vec();
        if !seen.insert(device.clone()) {
            return Err(NativeError::UnsafeObject);
        }
        let Some(target) = query(&device)? else {
            if !links.is_empty() && device != "\\Device\\Mup".encode_utf16().collect::<Vec<_>>() {
                return Err(NativeError::UnsafeObject);
            }
            return Ok((resolved, links));
        };
        if target.len() * 2 > 65534 {
            return Err(NativeError::LimitExceeded);
        }
        if !target.starts_with(&prefix) || target.contains(&0) {
            return Err(NativeError::UnsafeObject);
        }
        let mut next = target.clone();
        next.extend(&resolved[end..]);
        if next.len() * 2 > 65534 {
            return Err(NativeError::LimitExceeded);
        }
        links.push((device, target));
        resolved = next;
    }
    Err(NativeError::LimitExceeded)
}

/// Mount/connection indexes only. Does not open roots or enumerate file contents.
pub fn discover_connected_roots() -> Result<Vec<ConnectedRoot>, NativeError> {
    let mut names = vec![0u16; 4096];
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::LogicalDriveIndex);
    // SAFETY: writable UTF-16 buffer is valid for its advertised bounded length.
    let count = unsafe { GetLogicalDriveStringsW(names.len() as u32, names.as_mut_ptr()) } as usize;
    if count == 0 || count >= names.len() {
        return Err(NativeError::Unavailable);
    }
    let mut roots = Vec::new();
    for name in names[..count].split(|c| *c == 0).filter(|n| !n.is_empty()) {
        let mut terminated = name.to_vec();
        terminated.push(0);
        // SAFETY: terminated buffer lives through the call; only drive type is queried.
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::DriveType);
        let kind = unsafe { GetDriveTypeW(terminated.as_ptr()) };
        if !matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_REMOTE) {
            continue;
        }
        let path = PathBuf::from(OsString::from_wide(name));
        let source = if kind == DRIVE_REMOTE {
            let local = [name[0], b':' as u16, 0];
            let mut remote = vec![0u16; 32_768];
            let mut len = remote.len() as u32;
            // SAFETY: both input/output buffers are valid; this queries an existing mapping.
            crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::NetworkConnection);
            if unsafe { WNetGetConnectionW(local.as_ptr(), remote.as_mut_ptr(), &mut len) }
                != NO_ERROR
            {
                continue;
            }
            let end = remote
                .iter()
                .position(|c| *c == 0)
                .ok_or(NativeError::Unavailable)?;
            OsString::from_wide(&remote[..end])
        } else {
            path.as_os_str().to_owned()
        };
        roots.push(ConnectedRoot {
            label: path.to_string_lossy().into_owned(),
            path,
            source,
            network: kind == DRIVE_REMOTE,
        });
    }
    let mut enumeration = null_mut();
    // SAFETY: enumeration output points to a live handle slot. RESOURCE_CONNECTED is not global discovery.
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::NetworkProvider);
    if unsafe {
        WNetOpenEnumW(
            RESOURCE_CONNECTED,
            RESOURCETYPE_DISK,
            0,
            null(),
            &mut enumeration,
        )
    } == NO_ERROR
    {
        let _enumeration = NetworkEnumeration(enumeration);
        let mut buffer = vec![0u64; 8192];
        loop {
            let mut count = 256;
            let mut length = (buffer.len() * 8) as u32;
            // SAFETY: buffer is aligned for NETRESOURCEW and bounded; output pointers refer inside it.
            crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::NetworkProvider);
            let result = unsafe {
                WNetEnumResourceW(
                    enumeration,
                    &mut count,
                    buffer.as_mut_ptr().cast(),
                    &mut length,
                )
            };
            if result == ERROR_NO_MORE_ITEMS {
                break;
            }
            if result != NO_ERROR || roots.len() > 512 {
                return Err(NativeError::Unavailable);
            }
            if count as usize > (buffer.len() * 8) / size_of::<NETRESOURCEW>() {
                return Err(NativeError::Unavailable);
            }
            // SAFETY: OS reports count complete NETRESOURCEW records within the checked aligned buffer.
            let resources = unsafe {
                std::slice::from_raw_parts(buffer.as_ptr().cast::<NETRESOURCEW>(), count as usize)
            };
            for resource in resources {
                if resource.lpRemoteName.is_null() || !resource.lpLocalName.is_null() {
                    continue;
                }
                let remote = bounded_buffer_string(resource.lpRemoteName, &buffer)?;
                let path = PathBuf::from(&remote);
                if !roots.iter().any(|root| root.source == remote) {
                    roots.push(ConnectedRoot {
                        label: "Connected network location".into(),
                        path,
                        source: remote,
                        network: true,
                    });
                }
            }
            if count == 0 {
                break;
            }
        }
    }
    Ok(roots)
}

fn bounded_buffer_string(pointer: *const u16, buffer: &[u64]) -> Result<OsString, NativeError> {
    let start = buffer.as_ptr() as usize;
    let end = start + buffer.len() * 8;
    let address = pointer as usize;
    if address < start || address >= end || address % 2 != 0 {
        return Err(NativeError::Unavailable);
    }
    // SAFETY: validated pointer is aligned and fully bounded inside the OS output buffer.
    let string = unsafe { std::slice::from_raw_parts(pointer, (end - address) / 2) };
    let length = string
        .iter()
        .position(|c| *c == 0)
        .ok_or(NativeError::Unavailable)?;
    Ok(OsString::from_wide(&string[..length]))
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            /* SAFETY: owns this live OS handle exactly once. */
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
struct NetworkEnumeration(HANDLE);
impl Drop for NetworkEnumeration {
    fn drop(&mut self) {
        /* SAFETY: owns the WNet enumeration exactly once. */
        unsafe {
            WNetCloseEnum(self.0);
        }
    }
}
struct LocalAllocation(*mut c_void);
impl Drop for LocalAllocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            /* SAFETY: returned by a LocalAlloc-family Windows API. */
            unsafe {
                LocalFree(self.0);
            }
        }
    }
}

struct DirectoryInner {
    file: Option<File>,
    _parent: Option<NativeDirectory>,
    enumerate: Mutex<()>,
    scheme: WindowsIdentityScheme,
    provider: WindowsSourceProvider,
    browse_location: Option<browse_read::BrowseLocation>,
}
#[derive(Clone)]
pub struct NativeDirectory(Arc<DirectoryInner>);
pub struct NativePrivateDirectory(NativeDirectory);
pub struct NativeFile {
    file: File,
    _parent: NativeDirectory,
    movable: bool,
    private_stage: Option<OsString>,
    // Overwrite targets can be writable without movable/private-stage rights.
    read_only: bool,
}
pub struct NativeEntry {
    pub name: OsString,
    pub snapshot: ObjectSnapshot,
}
struct DirectoryListingRecord {
    name: OsString,
    attributes: u32,
    length: i64,
    creation_time: i64,
    last_write_time: i64,
    change_time: i64,
    file_id: i64,
}

/// Enumeration fields only, for synthetic diagnostic comparisons, not an
/// authorized entry or a substitute for strict object qualification.
#[cfg(feature = "read-diagnostics")]
pub struct DiagnosticDisplayRecord {
    pub name: OsString,
    pub directory: bool,
    pub length: u64,
    pub last_write_time: i64,
}

impl NativeDirectory {
    /// A connected mapping comes only from the trusted Windows index. The
    /// current native device target is used opaquely, not a hardcoded redirector
    /// route. All filesystem components retain the same strict no-reparse opens.
    pub fn open_connected(source: &ConnectedRoot) -> Result<Self, NativeError> {
        Self::open_connected_with_scheme(source, None)
    }

    /// A persisted binding supplies its fixed scheme. API failure never silently
    /// changes that scheme; only a new owner-selected binding may select one.
    pub fn open_connected_with_scheme(
        source: &ConnectedRoot,
        expected: Option<WindowsIdentityScheme>,
    ) -> Result<Self, NativeError> {
        if !source.network {
            if expected == Some(WindowsIdentityScheme::WindowsFileIndex64) {
                return Err(NativeError::UnsupportedIdentityProfile);
            }
            return Self::open_trusted(&source.path);
        }
        let mut components = source.path.components();
        let letter = match components.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter.to_ascii_uppercase(),
                _ if expected != Some(WindowsIdentityScheme::WindowsFileIndex64) => {
                    return Self::open_trusted(&source.path);
                }
                _ => return Err(NativeError::UnsupportedIdentityProfile),
            },
            _ => return Err(NativeError::InvalidName),
        };
        let mapping = ConnectedDriveMapping::query(letter)?;
        if mapping.remote != source.source {
            return Err(NativeError::VersionConflict);
        }
        let prefix: Vec<_> = r"\Device\Mup\;LanmanRedirector\".encode_utf16().collect();
        let provider = if mapping.native_route.starts_with(&prefix) {
            WindowsSourceProvider::WindowsLanmanRedirector {
                remote_source: mapping.remote.clone(),
            }
        } else {
            WindowsSourceProvider::Unverified
        };
        let mut base = mapping.native_route.clone();
        base.push(b'\\' as u16);
        let file = nt_open_fixed_handle(None, &base, FILE_OPEN, true, false, false, null_mut())?;
        let evidence = identity_evidence::handle_evidence(&file)?;
        let scheme = choose_connected_scheme(&evidence, &provider, expected)?;
        let mut directory = Self::from_file_bound(file, None, scheme, provider)?;
        mapping.unchanged()?;
        for component in components {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => directory = directory.open_directory(name)?,
                _ => return Err(NativeError::InvalidName),
            }
        }
        mapping.unchanged()?;
        Ok(directory)
    }
    /// Trusted host paths only. Every path component is opened relative to its
    /// fixed parent; no DOS-name lookup or symlink following occurs thereafter.
    pub fn open_trusted(path: &Path) -> Result<Self, NativeError> {
        if !path.is_absolute() {
            return Err(NativeError::InvalidName);
        }
        let mut components = path.components();
        let prefix = match components.next() {
            Some(Component::Prefix(prefix)) => prefix.kind(),
            _ => return Err(NativeError::InvalidName),
        };
        let base = match prefix {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                format!("\\??\\{}:\\", letter as char)
                    .encode_utf16()
                    .collect::<Vec<_>>()
            }
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                let mut value: Vec<_> = "\\??\\UNC\\".encode_utf16().collect();
                value.extend(server.encode_wide());
                value.push(b'\\' as u16);
                value.extend(share.encode_wide());
                value.push(b'\\' as u16);
                value
            }
            _ => return Err(NativeError::InvalidName),
        };
        let file = nt_open(None, &base, FILE_OPEN, true, false, false, null_mut())?;
        let provider = match prefix {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => WindowsSourceProvider::LocalKernelVolume,
            _ => WindowsSourceProvider::Unverified,
        };
        let mut directory = Self::from_file_bound(
            file,
            None,
            WindowsIdentityScheme::WindowsFileId128,
            provider,
        )?;
        for component in components {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => directory = directory.open_directory(name)?,
                _ => return Err(NativeError::InvalidName),
            }
        }
        Ok(directory)
    }
    fn from_file(file: File, parent: Option<Self>) -> Result<Self, NativeError> {
        let (scheme, provider) = parent.as_ref().map_or(
            (
                WindowsIdentityScheme::WindowsFileId128,
                WindowsSourceProvider::LocalKernelVolume,
            ),
            |parent| (parent.0.scheme, parent.0.provider.clone()),
        );
        Self::from_file_bound(file, parent, scheme, provider)
    }
    fn from_file_bound(
        file: File,
        parent: Option<Self>,
        scheme: WindowsIdentityScheme,
        provider: WindowsSourceProvider,
    ) -> Result<Self, NativeError> {
        if let Some(parent) = &parent {
            parent.require_strict()?;
        }
        if !snapshot_with_provider(&file, scheme, &provider)?.directory {
            return Err(NativeError::UnsafeObject);
        }
        Ok(Self(Arc::new(DirectoryInner {
            file: Some(file),
            _parent: parent,
            enumerate: Mutex::new(()),
            scheme,
            provider,
            browse_location: None,
        })))
    }
    fn strict_file(&self) -> Result<&File, NativeError> {
        self.require_strict()?;
        self.0.file.as_ref().ok_or(NativeError::UnsafeObject)
    }
    fn handle(&self) -> Result<HANDLE, NativeError> {
        Ok(self.strict_file()?.as_raw_handle())
    }
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        if self.is_browse_read_only() {
            return self.with_browse_read(|scope| scope.snapshot());
        }
        snapshot_with_provider(self.strict_file()?, self.0.scheme, &self.0.provider)
    }
    pub fn open_directory(&self, name: &OsStr) -> Result<Self, NativeError> {
        if self.is_browse_read_only() {
            return self.with_browse_read(|scope| scope.open_directory(name));
        }
        let raw = existing_name(name)?;
        let file = nt_open_provider_bound(
            &self.0.provider,
            self.0.scheme,
            Some(self.handle()?),
            &raw,
            FILE_OPEN,
            true,
            false,
            false,
            null_mut(),
        )?;
        Self::from_file(file, Some(self.clone()))
    }
    /// One same-parent metadata effect. Ordinary directory/ancestor handles
    /// still deny DELETE; a live descendant therefore refuses before rename.
    pub fn rename_child_directory(
        &self,
        name: &OsStr,
        expected: ObjectSnapshot,
        new_name: &str,
    ) -> Result<ObjectSnapshot, NativeError> {
        self.require_strict()?;
        validate_new_name(new_name)?;
        if !expected.directory || expected.creation_time <= 0 {
            return Err(NativeError::UnsafeObject);
        }
        let parent = self.snapshot()?;
        if expected.identity.scheme() != parent.identity.scheme()
            || expected.identity.volume() != parent.identity.volume()
        {
            return Err(NativeError::Unavailable);
        }
        let raw = existing_name(name)?;
        let file = nt_open_provider_bound(&self.0.provider, self.0.scheme, Some(self.handle()?), &raw,
            FILE_OPEN, true, true, false, null_mut())?;
        let before = snapshot_with_provider(&file, self.0.scheme, &self.0.provider)?;
        if before != expected {
            return Err(NativeError::VersionConflict);
        }
        rename_file_handle(&file, self, new_name)?;
        let after = snapshot_with_provider(&file, self.0.scheme, &self.0.provider)
            .map_err(|_| NativeError::EffectUncertain)?;
        if !after.directory || after.identity != before.identity
            || after.creation_time != before.creation_time
        {
            return Err(NativeError::EffectUncertain);
        }
        Ok(after)
    }
    /// Remove exactly one owned entity, never a path-recursive tree. The caller
    /// supplies a current snapshot; nonempty directories remain OS-rejected.
    pub fn remove_owned_child(&self, name: &OsStr, expected: ObjectSnapshot) -> Result<(), NativeError> {
        self.remove_owned_child_diagnostic(name, expected).map_err(|(error, _)| error)
    }

    /// As above, retaining the Win32 code if setting the disposition failed.
    pub fn remove_owned_child_diagnostic(
        &self, name: &OsStr, expected: ObjectSnapshot,
    ) -> Result<(), (NativeError, Option<i32>)> {
        let file = self.open_owned_for_removal(name, expected).map_err(|error| (error, None))?;
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: same live DELETE-capable handle validated above, with the exact Win32 structure size.
        let result = unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(), size_of::<FILE_DISPOSITION_INFO>() as u32) };
        if result == 0 {
            let error = std::io::Error::last_os_error();
            let code = error.raw_os_error();
            return Err((io_error(error), code));
        }
        drop(file);
        Ok(())
    }

    fn open_owned_for_removal(&self, name: &OsStr, expected: ObjectSnapshot) -> Result<File, NativeError> {
        self.require_strict()?;
        let raw = existing_name(name)?;
        let file = nt_open_provider_bound(&self.0.provider, self.0.scheme, Some(self.handle()?), &raw,
            FILE_OPEN, expected.directory, true, false, null_mut())?;
        if snapshot_with_provider(&file, self.0.scheme, &self.0.provider)? != expected {
            return Err(NativeError::VersionConflict);
        }
        Ok(file)
    }

    /// Only for empty directories proven by recovery. Never change attributes on a
    /// surviving object; Windows still enforces DELETE access and emptiness.
    pub fn remove_owned_recovery_directory(&self, name: &OsStr, expected: ObjectSnapshot) -> Result<(), NativeError> {
        if !expected.directory {
            return Err(NativeError::UnsafeObject);
        }
        if expected.attributes & FILE_ATTRIBUTE_READONLY == 0 {
            return self.remove_owned_child(name, expected);
        }
        let file = self.open_owned_for_removal(name, expected)?;
        let disposition = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        };
        // SAFETY: the checked DELETE handle and exact disposition buffer are live for this call.
        let result = unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileDispositionInfoEx,
            (&disposition as *const FILE_DISPOSITION_INFO_EX).cast(), size_of::<FILE_DISPOSITION_INFO_EX>() as u32) };
        if result == 0 {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        Ok(())
    }

    pub fn open_file(&self, name: &OsStr, movable: bool) -> Result<NativeFile, NativeError> {
        self.require_strict()?;
        let raw = existing_name(name)?;
        let file = nt_open_provider_bound(&self.0.provider, self.0.scheme, Some(self.handle()?), &raw,
            FILE_OPEN, false, movable, false, null_mut())?;
        let file = NativeFile {
            file,
            _parent: self.clone(),
            movable,
            private_stage: None,
            read_only: !movable,
        };
        if file.snapshot()?.directory {
            return Err(NativeError::UnsafeObject);
        }
        Ok(file)
    }
    pub fn create_directory(&self, name: &str) -> Result<Self, NativeError> {
        self.require_strict()?;
        validate_new_name(name)?;
        let file = nt_open_provider_bound(
            &self.0.provider,
            self.0.scheme,
            Some(self.handle()?),
            &name.encode_utf16().collect::<Vec<_>>(),
            FILE_CREATE,
            true,
            false,
            false,
            null_mut(),
        )?;
        Self::from_file(file, Some(self.clone())).map_err(|_| NativeError::EffectUncertain)
    }
    pub fn create_chart_webview_profile(&self) -> Result<PathBuf, NativeError> {
        self.create_webview_profile("webview-profile")
    }
    /// Prepare only a create-new WebView profile while its no-reparse directory
    /// and ancestors are held. Never modify the parent's DACL.
    pub fn create_webview_profile(&self, name: &str) -> Result<PathBuf, NativeError> {
        let profile = self.create_directory(name)?;
        let mut path = vec![0u16; 32768];
        // SAFETY: a held directory and an initialized, bounded UTF-16 buffer.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                profile.handle()?,
                path.as_mut_ptr(),
                path.len() as u32,
                VOLUME_NAME_DOS,
            )
        } as usize;
        if length == 0 || length >= path.len() {
            return Err(NativeError::Unavailable);
        }
        path.truncate(length + 1);
        path[length] = 0;

        let mut dacl = null_mut();
        let mut descriptor = null_mut();
        // SAFETY: this is the terminated path of the fresh, held directory;
        // the two outputs have distinct writable storage.
        let result = unsafe {
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        let _descriptor = LocalAllocation(descriptor);
        if result != ERROR_SUCCESS {
            return Err(io_error(std::io::Error::from_raw_os_error(result as i32)));
        }
        // A NULL DACL already allows access; do not narrow it to just one user.
        if !dacl.is_null() {
            let user = current_user()?;
            let grant = EXPLICIT_ACCESS_W {
                grfAccessPermissions: GENERIC_ALL,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
                Trustee: TRUSTEE_W {
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_USER,
                    ptstrName: user.sid().cast(),
                    ..Default::default()
                },
            };
            let mut merged = null_mut();
            // SAFETY: the returned descriptor and process token retain the DACL
            // and SID respectively, and the merged ACL is separately allocated.
            let result = unsafe { SetEntriesInAclW(1, &grant, dacl, &mut merged) };
            let _merged = LocalAllocation(merged.cast());
            if result != ERROR_SUCCESS {
                return Err(io_error(std::io::Error::from_raw_os_error(result as i32)));
            }
            // Chromium changes the network cache DACLs; without this inheritable
            // owner grant those children can become inaccessible to cleanup.
            // SAFETY: the fresh profile is still held and the merged ACL is live.
            let result = unsafe {
                SetNamedSecurityInfoW(
                    path.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    merged,
                    null_mut(),
                )
            };
            if result != ERROR_SUCCESS {
                return Err(io_error(std::io::Error::from_raw_os_error(result as i32)));
            }
        }
        Ok(PathBuf::from(OsString::from_wide(&path[..length])))
    }
    pub fn create_file(&self, name: &str) -> Result<NativeFile, NativeError> {
        self.create_file_with_snapshot(name).map(|(file, _)| file)
    }
    fn create_file_with_snapshot(&self, name: &str) -> Result<(NativeFile, ObjectSnapshot), NativeError> {
        self.require_strict()?;
        validate_new_name(name)?;
        let file = nt_open_provider_bound(
            &self.0.provider,
            self.0.scheme,
            Some(self.handle()?),
            &name.encode_utf16().collect::<Vec<_>>(),
            FILE_CREATE,
            false,
            true,
            true,
            null_mut(),
        )?;
        let snapshot = snapshot_with_provider(&file, self.0.scheme, &self.0.provider)?;
        if snapshot.directory {
            return Err(NativeError::UnsafeObject);
        }
        Ok((NativeFile {
            file,
            _parent: self.clone(),
            movable: true,
            private_stage: None,
            read_only: false,
        }, snapshot))
    }
    pub fn create_private_directory(
        &self,
        name: &str,
    ) -> Result<NativePrivateDirectory, NativeError> {
        self.require_strict()?;
        validate_new_name(name)?;
        let descriptor = self.application_control_descriptor()?;
        let file = nt_open_provider_bound(
            &self.0.provider,
            self.0.scheme,
            Some(self.handle()?),
            &name.encode_utf16().collect::<Vec<_>>(),
            FILE_CREATE,
            true,
            false,
            false,
            descriptor.as_ref().map_or(null_mut(), |descriptor| descriptor.0),
        )?;
        let directory = Self::from_file(file, Some(self.clone()))
            .map_err(|_| NativeError::EffectUncertain)?;
        directory.verify_application_control(directory.strict_file()?).map_err(|_| NativeError::EffectUncertain)?;
        Ok(NativePrivateDirectory(directory))
    }
    pub fn open_private_directory(
        &self,
        name: &OsStr,
        expected: ObjectIdentity,
    ) -> Result<NativePrivateDirectory, NativeError> {
        self.require_strict()?;
        let directory = self.open_directory(name)?;
        if directory.snapshot()?.identity != expected {
            return Err(NativeError::VersionConflict);
        }
        directory.verify_application_control(directory.strict_file()?)?;
        Ok(NativePrivateDirectory(directory))
    }
    /// Only this directory is enumerated. The ordinal is private cursor state,
    /// never a public total. Root/child contents are never opened recursively.
    pub fn list_page(
        &self,
        skip: usize,
        limit: usize,
    ) -> Result<(Vec<OsString>, bool), NativeError> {
        let (records, more) = self.list_records(skip, limit)?;
        Ok((records.into_iter().map(|record| record.name).collect(), more))
    }
    #[cfg(feature = "read-diagnostics")]
    pub fn diagnostic_display_page(&self, skip: usize, limit: usize) -> Result<(Vec<DiagnosticDisplayRecord>, bool), NativeError> {
        let (records, more) = self.list_records(skip, limit)?;
        let records = records.into_iter().map(|record| Ok(DiagnosticDisplayRecord {
            name: record.name,
            directory: record.attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
            length: u64::try_from(record.length).map_err(|_| NativeError::UnsafeObject)?,
            last_write_time: record.last_write_time,
        })).collect::<Result<Vec<_>, NativeError>>()?;
        Ok((records, more))
    }
    fn list_records(&self, skip: usize, limit: usize) -> Result<(Vec<DirectoryListingRecord>, bool), NativeError> {
        let (_, records, more) = self.list_records_with_parent(skip, limit)?;
        Ok((records, more))
    }
    fn list_records_with_parent(&self, skip: usize, limit: usize)
        -> Result<(ObjectSnapshot, Vec<DirectoryListingRecord>, bool), NativeError> {
        if self.is_browse_read_only() {
            return self.with_browse_read(|scope| scope.list_records_with_parent(skip, limit));
        }
        if limit == 0 || limit > 4096 || skip > 1_000_000 {
            return Err(NativeError::LimitExceeded);
        }
        let mut seen = 0;
        let mut result = Vec::new();
        let mut more = false;
        let before = self.visit_strict_directory_records(|| Ok(()), |record| {
            if seen >= skip {
                if result.len() == limit {
                    more = true;
                    return Ok(false);
                }
                result.push(record);
            }
            seen += 1;
            Ok(true)
        })?;
        Ok((before, result, more))
    }

    fn visit_strict_directory_records(&self,
        mut before_query: impl FnMut() -> Result<(), NativeError>,
        mut visit: impl FnMut(DirectoryListingRecord) -> Result<bool, NativeError>)
        -> Result<ObjectSnapshot, NativeError> {
        self.require_strict()?;
        let _enumeration = self
            .0
            .enumerate
            .lock()
            .map_err(|_| NativeError::Unavailable)?;
        let before = self.snapshot()?;
        crate::read_diagnostics::enumeration(before.identity);
        let mut buffer = vec![0u64; 8192];
        let header = offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
        let capacity = buffer.len() * 8;
        let mut restart = true;
        'pages: loop {
            before_query()?;
            let class = if restart {
                FileIdBothDirectoryRestartInfo
            } else {
                FileIdBothDirectoryInfo
            };
            restart = false;
            // SAFETY: checked live directory handle and 8-byte aligned 64KiB writable buffer.
            crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Enumeration { buffer_bytes: (buffer.len() * 8) as u64 });
            if unsafe {
                GetFileInformationByHandleEx(
                    self.handle()?,
                    class,
                    buffer.as_mut_ptr().cast(),
                    (buffer.len() * 8) as u32,
                )
            } == 0
            {
                // SAFETY: GetLastError is read immediately after the failed operation.
                let windows_error = unsafe { GetLastError() };
                if windows_error == ERROR_NO_MORE_FILES {
                    break;
                }
                if matches!(self.0.provider, WindowsSourceProvider::WindowsLanmanRedirector { .. }) {
                    return Err(identity_evidence::query_error(windows_error));
                }
                return Err(NativeError::Unavailable);
            }
            let mut offset = 0;
            loop {
                checked_record_end(offset, size_of::<FILE_ID_BOTH_DIR_INFO>(), capacity)?;
                // SAFETY: the fixed header lies within the aligned OS allocation.
                let info = unsafe { buffer.as_ptr().cast::<u8>().add(offset).cast::<FILE_ID_BOTH_DIR_INFO>().read_unaligned() };
                let bytes = info.FileNameLength as usize;
                let name_start = checked_record_end(offset, header, capacity)?;
                checked_record_end(name_start, bytes, capacity)?;
                if bytes % 2 != 0 { return Err(NativeError::Unavailable); }
                // SAFETY: the checked UTF-16 tail lies within the OS allocation.
                let name = OsString::from_wide(unsafe {
                    std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>().add(name_start).cast::<u16>(), bytes / 2)
                });
                if name != "." && name != ".." {
                    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::DirectoryRecord);
                    if !visit(DirectoryListingRecord { name, attributes: info.FileAttributes, length: info.EndOfFile,
                        creation_time: info.CreationTime, last_write_time: info.LastWriteTime,
                        change_time: info.ChangeTime, file_id: info.FileId })? {
                        break 'pages;
                    }
                }
                if info.NextEntryOffset == 0 { break; }
                let step = info.NextEntryOffset as usize;
                let next = checked_record_end(offset, step, capacity)?;
                if step < header || step % 8 != 0 || next == capacity { return Err(NativeError::Unavailable); }
                offset = next;
            }
        }
        if before != self.snapshot()? {
            return Err(NativeError::VersionConflict);
        }
        Ok(before)
    }
    pub fn metadata(&self, name: &OsStr) -> Result<ObjectSnapshot, NativeError> {
        if self.is_browse_read_only() {
            return self.with_browse_read(|scope| scope.metadata(name));
        }
        let raw = existing_name(name)?;
        let file = nt_open_provider_bound(
            &self.0.provider,
            self.0.scheme,
            Some(self.handle()?),
            &raw,
            FILE_OPEN,
            false,
            false,
            false,
            null_mut(),
        )?;
        snapshot_with_provider(&file, self.0.scheme, &self.0.provider)
    }
}

fn checked_record_end(start: usize, length: usize, capacity: usize) -> Result<usize, NativeError> {
    start
        .checked_add(length)
        .filter(|end| *end <= capacity)
        .ok_or(NativeError::Unavailable)
}

impl NativePrivateDirectory {
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        self.0.snapshot()
    }
    pub fn identity(&self) -> Result<ObjectIdentity, NativeError> {
        Ok(self.0.snapshot()?.identity)
    }
    pub fn create_staging(&self, name: &str) -> Result<NativeFile, NativeError> {
        self.0.require_strict()?;
        self.control_security()?;
        validate_new_name(name)?;
        let descriptor = self.0.application_control_descriptor()?;
        let file = nt_open_provider_bound(
            &self.0.0.provider,
            self.0.0.scheme,
            Some(self.0.handle()?),
            &name.encode_utf16().collect::<Vec<_>>(),
            FILE_CREATE,
            false,
            true,
            true,
            descriptor.as_ref().map_or(null_mut(), |descriptor| descriptor.0),
        )?;
        self.0.verify_application_control(&file).map_err(|_| NativeError::EffectUncertain)?;
        Ok(NativeFile {
            file,
            _parent: self.0.clone(),
            movable: true,
            private_stage: Some(name.into()),
            read_only: false,
        })
    }
    /// Standard IO is limited to a newly created, exclusively held private work
    /// file. Ordinary file-domain handles cannot acquire this capability.
    pub fn create_private_staging(
        &self,
        name: &str,
        max_bytes: u64,
    ) -> Result<PrivateStagingFile, NativeError> {
        if max_bytes == 0 || max_bytes > i64::MAX as u64 {
            return Err(NativeError::LimitExceeded);
        }
        PrivateStagingFile::new(self.create_staging(name)?, max_bytes)
    }
    pub fn open_staging(&self, name: &OsStr) -> Result<NativeFile, NativeError> {
        self.0.require_strict()?;
        self.control_security()?;
        let file = nt_open_provider_bound(
            &self.0.0.provider,
            self.0.0.scheme,
            Some(self.0.handle()?),
            &existing_name(name)?,
            FILE_OPEN,
            false,
            true,
            true,
            null_mut(),
        )?;
        if snapshot_with_provider(&file, self.0.0.scheme, &self.0.0.provider)?.directory {
            return Err(NativeError::UnsafeObject);
        }
        Ok(NativeFile {
            file,
            _parent: self.0.clone(),
            movable: true,
            private_stage: Some(name.to_owned()),
            read_only: false,
        })
    }
    pub fn receive(&self, source: &NativeFile, name: &str) -> Result<ObjectSnapshot, NativeError> {
        self.0.require_strict()?;
        source._parent.require_strict()?;
        self.control_security()?;
        source.rename_to(&self.0, name)
    }
}

/// Conservative case-insensitive namespace comparison, not a pathname open.
pub fn equivalent_existing_names(left: &[u16], right: &[u16]) -> Result<bool, NativeError> {
    use windows_sys::Win32::Globalization::{CompareStringOrdinal, CSTR_EQUAL};
    if left.is_empty() || right.is_empty() || left.len() > 255 || right.len() > 255 {
        return Err(NativeError::InvalidName);
    }
    // SAFETY: both initialized slices remain alive and explicit lengths are bounded.
    let result = unsafe { CompareStringOrdinal(left.as_ptr(), left.len() as i32, right.as_ptr(), right.len() as i32, 1) };
    if result == 0 { return Err(NativeError::Unavailable); }
    Ok(result == CSTR_EQUAL)
}

fn finish_file_read(expected: ObjectSnapshot, actual: ObjectSnapshot, bytes: Vec<u8>) -> Result<Vec<u8>, NativeError> {
    if actual != expected { return Err(NativeError::VersionConflict); }
    Ok(bytes)
}

impl NativeFile {
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        snapshot_with_provider(&self.file, self._parent.0.scheme, &self._parent.0.provider)
    }
    pub fn read_range(
        &mut self,
        expected: ObjectSnapshot,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, NativeError> {
        if length > 1_048_576
            || offset
                .checked_add(u64::from(length))
                .is_none_or(|end| end > expected.length)
        {
            return Err(NativeError::LimitExceeded);
        }
        if self.snapshot()? != expected {
            return Err(NativeError::VersionConflict);
        }
        self.file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        let mut bytes = vec![0u8; length as usize];
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::DataRead);
        self.file.read_exact(&mut bytes).map_err(io_error)?;
        finish_file_read(expected, self.snapshot()?, bytes)
    }
    pub fn write_range(&mut self, offset: u64, bytes: &[u8]) -> Result<(), NativeError> {
        self._parent.require_strict()?;
        if self.read_only { return Err(NativeError::AccessDenied); }
        if bytes.len() > 1_048_576 || offset.checked_add(bytes.len() as u64).is_none() {
            return Err(NativeError::LimitExceeded);
        }
        self.file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        self.file.write_all(bytes).map_err(io_error)?;
        self.file.sync_all().map_err(io_error)
    }
    pub fn sync(&self) -> Result<(), NativeError> {
        self._parent.require_strict()?;
        if self.read_only { return Err(NativeError::AccessDenied); }
        self.file.sync_all().map_err(io_error)
    }
    pub fn rename_to(
        &self,
        parent: &NativeDirectory,
        name: &str,
    ) -> Result<ObjectSnapshot, NativeError> {
        self._parent.require_strict()?;
        parent.require_strict()?;
        if !self.movable {
            return Err(NativeError::Unavailable);
        }
        validate_new_name(name)?;
        let before = self.snapshot()?;
        if self._parent.0.provider != parent.0.provider
            || before.identity.scheme() != parent.snapshot()?.identity.scheme()
            || before.identity.volume() != parent.snapshot()?.identity.volume()
        {
            return Err(NativeError::Unavailable);
        }
        rename_file_handle(&self.file, parent, name)?;
        let after = self.snapshot().map_err(|_| NativeError::EffectUncertain)?;
        if after.identity != before.identity {
            return Err(NativeError::EffectUncertain);
        }
        Ok(after)
    }
    /// Applies source security only to newly owned staging, before any source
    /// effect. Unsupported special file attributes fail closed.
    pub fn preserve_replacement_security(&self, source: &NativeFile) -> Result<(), NativeError> {
        self._parent.require_strict()?;
        source._parent.require_strict()?;
        // The draft below does not yet preserve labels/streams/EA/audit policy.
        // Do not allow a caller to mistake owner/group/DACL copy for full CAS.
        const COMPLETE_SECURITY_PRESERVATION_PROVEN: bool = false;
        if !COMPLETE_SECURITY_PRESERVATION_PROVEN {
            return Err(NativeError::Unavailable);
        }
        let snapshot = source.snapshot()?;
        let special = FILE_ATTRIBUTE_REPARSE_POINT
            | FILE_ATTRIBUTE_ENCRYPTED
            | FILE_ATTRIBUTE_COMPRESSED
            | FILE_ATTRIBUTE_SPARSE_FILE
            | FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_READONLY
            | FILE_ATTRIBUTE_SYSTEM;
        if snapshot.attributes & special != 0 {
            return Err(NativeError::Unavailable);
        }
        let mut owner = null_mut();
        let mut group = null_mut();
        let mut dacl = null_mut();
        let mut descriptor = null_mut();
        // SAFETY: live handles/output slots; all pointers remain owned by descriptor until copy finishes.
        unsafe {
            if GetSecurityInfo(
                source.file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                &mut group,
                &mut dacl,
                null_mut(),
                &mut descriptor,
            ) != NO_ERROR
            {
                return Err(NativeError::Unavailable);
            }
        }
        let _descriptor = LocalAllocation(descriptor);
        if dacl.is_null() {
            return Err(NativeError::Unavailable);
        }
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: valid allocated security descriptor and writable scalar outputs.
        if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
            return Err(NativeError::Unavailable);
        }
        let protection = if control & SE_DACL_PROTECTED != 0 {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        // SAFETY: only newly owned staging handle is modified; no original user DACL is changed.
        if unsafe {
            SetSecurityInfo(
                self.file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION
                    | GROUP_SECURITY_INFORMATION
                    | DACL_SECURITY_INFORMATION
                    | protection,
                owner,
                group,
                dacl,
                null(),
            )
        } != NO_ERROR
        {
            return Err(NativeError::Unavailable);
        }
        let mut basic = FILE_BASIC_INFO {
            CreationTime: snapshot.creation_time,
            LastAccessTime: 0,
            LastWriteTime: 0,
            ChangeTime: 0,
            FileAttributes: snapshot.attributes,
        };
        // SAFETY: initialized basic metadata applied by live staging handle.
        if unsafe {
            SetFileInformationByHandle(
                self.file.as_raw_handle(),
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            )
        } == 0
        {
            return Err(NativeError::Unavailable);
        }
        Ok(())
    }
}

fn rename_file_handle(file: &File, parent: &NativeDirectory, name: &str) -> Result<(), NativeError> {
    parent.require_strict()?;
    validate_new_name(name)?;
    let name: Vec<_> = name.encode_utf16().collect();
    let length = size_of::<FILE_RENAME_INFORMATION>() + name.len() * 2;
    let mut buffer = vec![0u64; length.div_ceil(8)];
    let mut io = IO_STATUS_BLOCK::default();
    // SAFETY: aligned initialized header/tail and both held handles outlive
    // this synchronous call. ReplaceIfExists is zero; no path reopen occurs.
    unsafe {
        let rename = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        (*rename).RootDirectory = parent.handle()?;
        (*rename).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(), buffer.as_mut_ptr().cast::<u8>()
            .add(offset_of!(FILE_RENAME_INFORMATION, FileName)).cast::<u16>(), name.len());
        let status = NtSetInformationFile(file.as_raw_handle(), &mut io,
            buffer.as_ptr().cast(), length as u32, FileRenameInformation);
        if status < 0 {
            #[cfg(feature = "read-diagnostics")]
            crate::read_diagnostics::record_failure("rename_file_handle.failed", format_args!(
                "ntstatus={status:#x} io_status={:#x}", io.Anonymous.Status));
            return Err(if status == STATUS_OBJECT_NAME_COLLISION || status == STATUS_SHARING_VIOLATION {
                NativeError::Conflict
            } else if status == STATUS_OBJECT_NAME_NOT_FOUND || status == STATUS_OBJECT_PATH_NOT_FOUND {
                NativeError::NotFound
            } else if status == STATUS_ACCESS_DENIED { NativeError::AccessDenied
            } else if matches!(status, STATUS_BAD_NETWORK_PATH | STATUS_BAD_NETWORK_NAME
                | STATUS_NETWORK_NAME_DELETED | STATUS_CONNECTION_DISCONNECTED) { NativeError::SourceUnavailable
            } else if status == STATUS_REPARSE_POINT_ENCOUNTERED || status == STATUS_REPARSE_POINT_NOT_RESOLVED {
                NativeError::UnsafeObject
            } else { NativeError::Unavailable });
        }
        if status == STATUS_PENDING || io.Anonymous.Status < 0 {
            #[cfg(feature = "read-diagnostics")]
            crate::read_diagnostics::record_failure("rename_file_handle.incomplete", format_args!(
                "ntstatus={status:#x} io_status={:#x}", io.Anonymous.Status));
            return Err(NativeError::EffectUncertain);
        }
    }
    Ok(())
}

fn existing_name(name: &OsStr) -> Result<Vec<u16>, NativeError> {
    let value: Vec<_> = name.encode_wide().collect();
    if value.is_empty()
        || value.len() > 32_000
        || value.iter().any(|c| matches!(*c, 0 | 47 | 58 | 92))
        || name == "."
        || name == ".."
    {
        return Err(NativeError::InvalidName);
    }
    Ok(value)
}

fn nt_open(
    parent: Option<HANDLE>,
    name: &[u16],
    disposition: u32,
    directory: bool,
    movable: bool,
    writable: bool,
    security: *mut c_void,
) -> Result<File, NativeError> {
    nt_open_bound(
        WindowsIdentityScheme::WindowsFileId128,
        parent,
        name,
        disposition,
        directory,
        movable,
        writable,
        security,
    )
}

fn nt_open_bound(
    scheme: WindowsIdentityScheme,
    parent: Option<HANDLE>,
    name: &[u16],
    disposition: u32,
    directory: bool,
    movable: bool,
    writable: bool,
    security: *mut c_void,
) -> Result<File, NativeError> {
    let file = nt_open_fixed_handle(
        parent,
        name,
        disposition,
        directory,
        movable,
        writable,
        security,
    )?;
    snapshot_with_scheme(&file, scheme).map_err(|error| {
        if disposition == FILE_CREATE {
            NativeError::EffectUncertain
        } else {
            error
        }
    })?;
    Ok(file)
}

fn nt_open_provider_bound(
    provider: &WindowsSourceProvider,
    scheme: WindowsIdentityScheme,
    parent: Option<HANDLE>,
    name: &[u16],
    disposition: u32,
    directory: bool,
    movable: bool,
    writable: bool,
    security: *mut c_void,
) -> Result<File, NativeError> {
    let file = nt_open_fixed_handle(parent, name, disposition, directory, movable, writable, security)?;
    snapshot_with_provider(&file, scheme, provider).map_err(|error| {
        if disposition == FILE_CREATE { NativeError::EffectUncertain } else { error }
    })?;
    Ok(file)
}

// Identity-evidence callers validate type/basic/standard metadata themselves.
// Ordinary file-domain callers retain the mandatory 128-bit snapshot above.
fn nt_open_fixed_handle(
    parent: Option<HANDLE>,
    name: &[u16],
    disposition: u32,
    directory: bool,
    movable: bool,
    writable: bool,
    security: *mut c_void,
) -> Result<File, NativeError> {
    let mut access = FILE_READ_ATTRIBUTES | SYNCHRONIZE | READ_CONTROL;
    access |= if directory { FILE_LIST_DIRECTORY | FILE_TRAVERSE } else { FILE_READ_DATA };
    if movable { access |= DELETE; }
    if writable { access |= FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES | WRITE_DAC | WRITE_OWNER; }
    let sharing = if directory { FILE_SHARE_READ | FILE_SHARE_WRITE } else { FILE_SHARE_READ };
    nt_open_with_access(parent, name, disposition, directory, access, sharing, security)
}

fn nt_open_with_access(
    parent: Option<HANDLE>,
    name: &[u16],
    disposition: u32,
    directory: bool,
    access: u32,
    sharing: u32,
    security: *mut c_void,
) -> Result<File, NativeError> {
    nt_open_with_access_options(parent, name, disposition, directory, access, sharing, security, 0)
}

fn nt_open_with_access_options(
    parent: Option<HANDLE>,
    name: &[u16],
    disposition: u32,
    directory: bool,
    access: u32,
    sharing: u32,
    security: *mut c_void,
    options: u32,
) -> Result<File, NativeError> {
    let bytes = u16::try_from(name.len() * 2).map_err(|_| NativeError::InvalidName)?;
    let mut name = name.to_vec();
    let mut unicode = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_mut_ptr(),
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.unwrap_or(null_mut()),
        ObjectName: &mut unicode,
        Attributes: OBJ_DONT_REPARSE,
        SecurityDescriptor: security.cast(),
        SecurityQualityOfService: null_mut(),
    };
    let mut handle = null_mut();
    let mut io = IO_STATUS_BLOCK::default();
    let options = options | FILE_OPEN_REPARSE_POINT
        | FILE_SYNCHRONOUS_IO_NONALERT
        | if directory { FILE_DIRECTORY_FILE } else { 0 };
    // SAFETY: every structure/buffer is initialized and lives until the synchronous
    // call returns. No backup intent, impersonation, privileges or inherited handles.
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Open);
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &attrs,
            &mut io,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            sharing,
            disposition,
            options,
            null(),
            0,
        )
    };
    // SYNCHRONOUS_IO_NONALERT excludes pending operations; do not treat a
    // pending or failed IO_STATUS_BLOCK as a usable completed root/object.
    let io_status = unsafe { io.Anonymous.Status };
    #[cfg(test)]
    eprintln!("fixture NtCreateFile result={status:#x}, io={io_status:#x}");
    if status == STATUS_PENDING || (status >= 0 && io_status < 0) {
        #[cfg(feature = "read-diagnostics")]
        crate::read_diagnostics::record_failure("nt_open_with_access.incomplete", format_args!(
            "ntstatus={status:#x} io_status={io_status:#x} access={access:#x} share={sharing:#x} disposition={disposition:#x} options={options:#x} object_flags={:#x}",
            attrs.Attributes));
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(handle);
            }
        }
        return Err(NativeError::Unavailable);
    }
    if status < 0 {
        #[cfg(feature = "read-diagnostics")]
        crate::read_diagnostics::record_failure("nt_open_with_access.failed", format_args!(
            "ntstatus={status:#x} io_status={io_status:#x} access={access:#x} share={sharing:#x} disposition={disposition:#x} options={options:#x} object_flags={:#x}",
            attrs.Attributes));
        #[cfg(test)]
        eprintln!("fixture NtCreateFile status={status:#x}");
        if !handle.is_null() {
            /* SAFETY: rare error-path output ownership remains ours. */
            unsafe {
                CloseHandle(handle);
            }
        }
        return Err(
            if status == STATUS_OBJECT_NAME_COLLISION || status == STATUS_SHARING_VIOLATION {
                NativeError::Conflict
            } else if status == STATUS_OBJECT_NAME_NOT_FOUND
                || status == STATUS_OBJECT_PATH_NOT_FOUND
            {
                NativeError::NotFound
            } else if status == STATUS_ACCESS_DENIED {
                NativeError::AccessDenied
            } else if matches!(status, STATUS_BAD_NETWORK_PATH | STATUS_BAD_NETWORK_NAME
                | STATUS_NETWORK_NAME_DELETED | STATUS_CONNECTION_DISCONNECTED) {
                NativeError::SourceUnavailable
            } else if status == STATUS_REPARSE_POINT_ENCOUNTERED
                || status == STATUS_REPARSE_POINT_NOT_RESOLVED
            {
                NativeError::UnsafeObject
            } else {
                NativeError::Unavailable
            },
        );
    }
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        #[cfg(feature = "read-diagnostics")]
        crate::read_diagnostics::record_failure("nt_open_with_access.invalid_handle", format_args!(
            "ntstatus={status:#x} io_status={io_status:#x} access={access:#x} share={sharing:#x} disposition={disposition:#x} options={options:#x} object_flags={:#x}",
            attrs.Attributes));
        return Err(NativeError::Unavailable);
    }
    // SAFETY: successful NtCreateFile returned a uniquely owned non-inherited file handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn snapshot(file: &File) -> Result<ObjectSnapshot, NativeError> {
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Snapshot);
    let mut identity = FILE_ID_INFO::default();
    let mut standard = FILE_STANDARD_INFO::default();
    let mut basic = FILE_BASIC_INFO::default();
    // SAFETY: structures are correctly sized initialized writable outputs; live File owns handle.
    unsafe {
        for (class, pointer, length) in [
            (
                FileIdInfo,
                (&mut identity as *mut FILE_ID_INFO).cast(),
                size_of::<FILE_ID_INFO>(),
            ),
            (
                FileStandardInfo,
                (&mut standard as *mut FILE_STANDARD_INFO).cast(),
                size_of::<FILE_STANDARD_INFO>(),
            ),
            (
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                size_of::<FILE_BASIC_INFO>(),
            ),
        ] {
            crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
            if GetFileInformationByHandleEx(file.as_raw_handle(), class, pointer, length as u32)
                == 0
            {
                #[cfg(any(test, feature = "read-diagnostics"))]
                let windows_error = GetLastError();
                #[cfg(feature = "read-diagnostics")]
                crate::read_diagnostics::record_failure("snapshot.metadata", format_args!(
                    "class={class} windows_error={windows_error:#x}"));
                #[cfg(test)]
                eprintln!(
                    "fixture GetFileInformationByHandleEx class={class:?}, error={:#x}",
                    windows_error
                );
                #[cfg(test)]
                if class == FileIdInfo {
                    diagnose_unsupported_file_id(file);
                }
                return Err(NativeError::Unavailable);
            }
        }
    }
    if basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || standard.DeletePending
        || (!standard.Directory && standard.NumberOfLinks != 1)
    {
        return Err(NativeError::UnsafeObject);
    }
    let length = u64::try_from(standard.EndOfFile).map_err(|_| NativeError::UnsafeObject)?;
    if identity.FileId.Identifier == [0; 16] {
        #[cfg(feature = "read-diagnostics")]
        crate::read_diagnostics::record_failure("snapshot.zero_id128", format_args!(""));
        return Err(NativeError::Unavailable);
    }
    Ok(ObjectSnapshot {
        identity: ObjectIdentity::WindowsFileId128 {
            volume: identity.VolumeSerialNumber,
            file_id: identity.FileId.Identifier,
        },
        directory: standard.Directory,
        length,
        creation_time: basic.CreationTime,
        last_write_time: basic.LastWriteTime,
        change_time: basic.ChangeTime,
        attributes: basic.FileAttributes,
    })
}

#[cfg(test)]
fn diagnose_unsupported_file_id(file: &File) {
    let mut legacy = BY_HANDLE_FILE_INFORMATION::default();
    let mut standard = FILE_STANDARD_INFO::default();
    let mut basic = FILE_BASIC_INFO::default();
    let mut remote = identity_evidence::remote_protocol_buffer();
    // SAFETY: only the already strict-opened target handle is queried. These
    // diagnostics never accept a weaker identity, read a path or enumerate.
    unsafe {
        let ok = GetFileInformationByHandle(file.as_raw_handle(), &mut legacy);
        eprintln!(
            "fixture BIF64 ok={ok}, error={:#x}, volume={:#x}, id={:#x}{:08x}, links={}, attrs={:#x}",
            if ok == 0 { GetLastError() } else { 0 },
            legacy.dwVolumeSerialNumber,
            legacy.nFileIndexHigh,
            legacy.nFileIndexLow,
            legacy.nNumberOfLinks,
            legacy.dwFileAttributes,
        );
        let ok = GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&mut standard as *mut FILE_STANDARD_INFO).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        );
        eprintln!(
            "fixture Standard ok={ok}, error={:#x}, directory={}, delete_pending={}, links={}, length={}",
            if ok == 0 { GetLastError() } else { 0 },
            standard.Directory,
            standard.DeletePending,
            standard.NumberOfLinks,
            standard.EndOfFile,
        );
        let ok = GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        );
        eprintln!(
            "fixture Basic ok={ok}, error={:#x}, creation={}, write={}, change={}, attrs={:#x}",
            if ok == 0 { GetLastError() } else { 0 },
            basic.CreationTime,
            basic.LastWriteTime,
            basic.ChangeTime,
            basic.FileAttributes,
        );
        let mut serial = 0;
        let mut maximum_component = 0;
        let mut flags = 0;
        let mut filesystem = [0u16; 256];
        let ok = GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            &mut serial,
            &mut maximum_component,
            &mut flags,
            filesystem.as_mut_ptr(),
            filesystem.len() as u32,
        );
        let end = filesystem
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(filesystem.len());
        eprintln!(
            "fixture Volume ok={ok}, error={:#x}, serial={serial:#x}, flags={flags:#x}, component_limit={maximum_component}, filesystem={:?}",
            if ok == 0 { GetLastError() } else { 0 },
            OsString::from_wide(&filesystem[..end]),
        );
        let ok = GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileRemoteProtocolInfo,
            (&mut remote as *mut FILE_REMOTE_PROTOCOL_INFO).cast(),
            size_of::<FILE_REMOTE_PROTOCOL_INFO>() as u32,
        );
        eprintln!(
            "fixture RemoteProtocol ok={ok}, error={:#x}, structure_version={}, structure_size={}, protocol={:#x}, version={}.{}.{}, flags={:#x}",
            if ok == 0 { GetLastError() } else { 0 },
            remote.StructureVersion,
            remote.StructureSize,
            remote.Protocol,
            remote.ProtocolMajorVersion,
            remote.ProtocolMinorVersion,
            remote.ProtocolRevision,
            remote.Flags,
        );
    }
}

struct TokenUserBuffer {
    _handle: OwnedHandle,
    buffer: Vec<u64>,
}
fn owner_only_descriptor() -> Result<LocalAllocation, NativeError> {
    let token = current_user()?;
    let mut sid_string = null_mut();
    // SAFETY: validated token SID remains alive during conversion; allocation is owned.
    if unsafe { ConvertSidToStringSidW(token.sid(), &mut sid_string) } == 0 {
        return Err(NativeError::Unavailable);
    }
    let _sid = LocalAllocation(sid_string.cast());
    let sid = allocated_string(sid_string)?;
    let sddl: Vec<_> = format!("D:P(A;;FA;;;{sid})")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut descriptor = null_mut();
    // SAFETY: terminated SDDL and writable output; returned allocation outlives NtCreateFile.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(NativeError::Unavailable);
    }
    Ok(LocalAllocation(descriptor))
}
impl TokenUserBuffer {
    fn sid(&self) -> PSID {
        /* SAFETY: GetTokenInformation initialized validated TOKEN_USER header and inline SID. */
        unsafe { (*self.buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }
}
fn current_user() -> Result<TokenUserBuffer, NativeError> {
    let mut handle = null_mut();
    let mut length = 0;
    // SAFETY: current process pseudo handle is valid and token output is uniquely owned.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) } == 0 {
        return Err(NativeError::Unavailable);
    }
    let handle = OwnedHandle(handle);
    // SAFETY: zero-buffer probe only reports required size; no output data dereferenced.
    unsafe {
        GetTokenInformation(handle.0, TokenUser, null_mut(), 0, &mut length);
    }
    if length < size_of::<TOKEN_USER>() as u32 || length > 65_536 {
        return Err(NativeError::Unavailable);
    }
    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    // SAFETY: aligned buffer has probed capacity and is kept alive with the returned wrapper.
    if unsafe {
        GetTokenInformation(
            handle.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(NativeError::Unavailable);
    }
    let user = TokenUserBuffer {
        _handle: handle,
        buffer,
    };
    // SAFETY: SID pointer originates in the valid token buffer.
    if unsafe { IsValidSid(user.sid()) } == 0 {
        return Err(NativeError::Unavailable);
    }
    Ok(user)
}
fn verify_private(file: &File) -> Result<(), NativeError> {
    let token = current_user()?;
    let mut dacl = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: live handle and writable outputs; allocation remains owned throughout validation.
    if unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    } != NO_ERROR
    {
        return Err(NativeError::Unavailable);
    }
    let _descriptor = LocalAllocation(descriptor);
    if dacl.is_null() {
        return Err(NativeError::UnsafeObject);
    }
    let mut control = 0;
    let mut revision = 0;
    let mut information = ACL_SIZE_INFORMATION::default();
    let mut ace = null_mut();
    // SAFETY: Windows-created SD/ACL and bounded single ACE validated before dereferencing SID.
    unsafe {
        if GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) == 0
            || control & SE_DACL_PROTECTED == 0
            || GetAclInformation(
                dacl,
                (&mut information as *mut ACL_SIZE_INFORMATION).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            ) == 0
            || information.AceCount != 1
            || GetAce(dacl, 0, &mut ace) == 0
            || ace.is_null()
        {
            return Err(NativeError::UnsafeObject);
        }
        let allowed = &*ace.cast::<ACCESS_ALLOWED_ACE>();
        if allowed.Header.AceType != 0
            || allowed.Header.AceFlags != 0
            || allowed.Mask != FILE_ALL_ACCESS
            || allowed.Header.AceSize < size_of::<ACCESS_ALLOWED_ACE>() as u16
        {
            return Err(NativeError::UnsafeObject);
        }
        let sid = std::ptr::addr_of!(allowed.SidStart).cast_mut().cast();
        if IsValidSid(sid) == 0 || EqualSid(sid, token.sid()) == 0 {
            return Err(NativeError::UnsafeObject);
        }
    }
    Ok(())
}
fn allocated_string(pointer: *const u16) -> Result<String, NativeError> {
    for length in 0..4096 {
        // SAFETY: Windows conversion returned a terminated allocated SID string;
        // SID string maximum is far below this defensive bound.
        if unsafe { *pointer.add(length) } == 0 {
            return String::from_utf16(unsafe { std::slice::from_raw_parts(pointer, length) })
                .map_err(|_| NativeError::Unavailable);
        }
    }
    Err(NativeError::Unavailable)
}
fn io_error(error: std::io::Error) -> NativeError {
    match error.raw_os_error().map(|error| error as u32) {
        Some(ERROR_BAD_NETPATH | ERROR_NETNAME_DELETED | ERROR_BAD_NET_NAME
            | ERROR_CONNECTION_UNAVAIL | ERROR_NETWORK_UNREACHABLE | ERROR_HOST_UNREACHABLE
            | ERROR_NOT_CONNECTED) => NativeError::SourceUnavailable,
        Some(ERROR_ACCESS_DENIED) => NativeError::AccessDenied,
        _ => NativeError::Unavailable,
    }
}

#[cfg(test)]
mod source_io_tests {
    use super::*;
    #[test]
    fn network_io_disconnect_remains_typed_unavailability_not_permission_or_success() {
        for error in [ERROR_BAD_NETPATH, ERROR_NETNAME_DELETED, ERROR_BAD_NET_NAME,
            ERROR_CONNECTION_UNAVAIL, ERROR_NETWORK_UNREACHABLE, ERROR_HOST_UNREACHABLE, ERROR_NOT_CONNECTED] {
            assert_eq!(io_error(std::io::Error::from_raw_os_error(error as i32)), NativeError::SourceUnavailable);
        }
        assert_eq!(io_error(std::io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32)), NativeError::AccessDenied);
        assert_eq!(io_error(std::io::Error::from_raw_os_error(ERROR_INVALID_PARAMETER as i32)), NativeError::Unavailable);
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
