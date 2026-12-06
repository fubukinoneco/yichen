use std::collections::BTreeMap;
use std::io;
use std::mem::zeroed;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetFileInformationByHandle, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use crate::wire::{Identity, Request};

const MAX_PATH_WORDS: usize = 1024;
const MAX_DEPTH: usize = 64;
// DRIVE_FIXED, as documented for GetDriveTypeW.
const DRIVE_FIXED: u32 = 3;

#[derive(Debug)]
struct Pin {
    _handle: OwnedHandle,
    identity: Identity,
    directory: bool,
    #[cfg(feature = "codex-elevated")]
    links: u32,
}

#[derive(Debug, Default)]
pub struct PathPins {
    objects: BTreeMap<String, Pin>,
}

#[derive(Debug)]
#[cfg_attr(
    all(feature = "codex-elevated", not(feature = "machine-backend")),
    allow(dead_code)
)]
pub struct PolicyPaths {
    pub executable: String,
    pub cwd: String,
    pub scratch: String,
    pub read: Vec<String>,
    pub write: Vec<String>,
    pub deny: Vec<String>,
    // Keep every existing component pinned until the Job is empty.
    _pins: PathPins,
}

pub fn validate(request: &Request) -> Result<PolicyPaths, &'static str> {
    let mut pins = PathPins::default();
    let exe = syntax(&request.executable)?;
    if !exe.to_ascii_lowercase().ends_with(".exe") {
        return Err("the executable must be a native .exe");
    }
    let exe_parent = exe.rsplit_once('\\').ok_or("missing executable parent")?.0;
    // A drive-root executable would require a drive-wide grant; do not accept it.
    let exe_parent = pins.authorized(exe_parent, &request.identities, Kind::Directory)?;
    let executable = pins.checked(&exe, Kind::Executable)?.0;
    if !contains(&exe_parent, &executable) {
        return Err("executable parent changed");
    }
    let cwd = pins.authorized(&request.cwd, &request.identities, Kind::Directory)?;
    let scratch = pins.authorized(&request.scratch, &request.identities, Kind::Directory)?;
    let mut read = pins.roots(&request.read_roots, &request.identities, Kind::Directory)?;
    let write = pins.roots(&request.write_roots, &request.identities, Kind::Directory)?;
    let mut deny = pins.roots(&request.deny_roots, &request.identities, Kind::Deny)?;
    let protected = pins.roots(&request.protected_roots, &request.identities, Kind::Deny)?;
    let grants = read.iter().chain(&write);
    if protected
        .iter()
        .any(|p| grants.clone().any(|g| contains(p, g) || contains(g, p)))
    {
        return Err("protected filesystem roots overlap a grant");
    }
    deny.extend(protected);
    if deny.iter().any(|d| grants.clone().any(|g| contains(d, g))) {
        return Err("a grant overlaps or is nested inside a deny");
    }
    if !grants.clone().any(|g| contains(g, &cwd))
        || !grants.clone().any(|g| contains(g, &executable))
        || deny
            .iter()
            .any(|d| contains(d, &cwd) || contains(d, &executable))
    {
        return Err("working directory or executable is outside the effective grants");
    }
    if !write.iter().any(|g| same(g, &scratch))
        || deny
            .iter()
            .any(|d| contains(d, &scratch) || contains(&scratch, d))
        || contains(&scratch, &cwd)
        || contains(&scratch, &executable)
        || grants
            .clone()
            .any(|g| !same(g, &scratch) && (contains(g, &scratch) || contains(&scratch, g)))
    {
        return Err("scratch must be a separate writable directory");
    }

    // An equal-path write is ambiguous, and writing within a read root must
    // not accidentally relax it. A nested read carveout within a write root is
    // intentionally stricter, e.g. for version-control metadata.
    if read.iter().any(|r| write.iter().any(|w| contains(r, w))) {
        return Err("writable filesystem roots may not overlap read-only authority");
    }
    // Prune redundant nested grants of the same mode, after checking identities.
    read = minimal(read);
    let write = minimal(write);
    let deny = minimal(deny);
    Ok(PolicyPaths {
        executable,
        cwd,
        scratch,
        read,
        write,
        deny,
        _pins: pins,
    })
}

#[derive(Clone, Copy)]
enum Kind {
    Directory,
    Executable,
    Deny,
    #[cfg(feature = "codex-elevated")]
    ProtectedObject,
}

impl PathPins {
    fn roots(
        &mut self,
        paths: &[String],
        expected: &BTreeMap<String, Identity>,
        kind: Kind,
    ) -> Result<Vec<String>, &'static str> {
        paths
            .iter()
            .map(|path| self.authorized(path, expected, kind))
            .collect()
    }

    fn authorized(
        &mut self,
        path: &str,
        expected: &BTreeMap<String, Identity>,
        kind: Kind,
    ) -> Result<String, &'static str> {
        let (canonical, pin_path, actual) = self.checked(path, kind)?;
        // Existing paths are bound by the exact input key. For an absent deny
        // tail, compare the closest existing, pinned ancestor instead.
        let key = if same(&canonical, &pin_path) {
            path
        } else {
            &pin_path
        };
        if expected.get(key) != Some(&actual) {
            return Err("missing or stale filesystem identity");
        }
        Ok(canonical)
    }

    fn checked(
        &mut self,
        path: &str,
        kind: Kind,
    ) -> Result<(String, String, Identity), &'static str> {
        let path = syntax(path)?;
        let drive_root = &path[..3];
        if !self.objects.contains_key(drive_root) {
            // SAFETY: the buffer is a NUL-terminated DOS root.
            if unsafe { GetDriveTypeW(wide(drive_root).as_ptr()) } != DRIVE_FIXED {
                return Err("filesystem policy requires local fixed NTFS volumes");
            }
            let pin = open(drive_root, false).map_err(|_| "could not pin volume root")?;
            require_ntfs(&pin)?;
            self.objects.insert(drive_root.to_owned(), pin);
        }

        let mut current = drive_root.to_owned();
        let mut parts = path[3..].split('\\').peekable();
        while let Some(component) = parts.next() {
            let is_leaf = parts.peek().is_none();
            let parent = current.clone();
            if !current.ends_with('\\') {
                current.push('\\');
            }
            current.push_str(component);
            if !self.objects.contains_key(&current) {
                let executable = is_leaf && matches!(kind, Kind::Executable);
                #[cfg(feature = "codex-elevated")]
                let protected = is_leaf && matches!(kind, Kind::ProtectedObject);
                #[cfg(not(feature = "codex-elevated"))]
                let protected = false;
                match open_object(&current, executable, protected) {
                    Ok(pin) => {
                        self.objects.insert(current.clone(), pin);
                    }
                    Err(OpenError::Missing) if matches!(kind, Kind::Deny) => {
                        let parent_pin = self
                            .objects
                            .get(&parent)
                            .ok_or("could not pin deny ancestor")?;
                        return Ok((path, parent, parent_pin.identity));
                    }
                    Err(OpenError::Alias) => {
                        return Err(
                            "filesystem path is a reparse point, alias, or hard-linked file",
                        );
                    }
                    Err(_) => return Err("could not pin filesystem path"),
                }
            }
            let pin = self
                .objects
                .get(&current)
                .ok_or("filesystem path was not pinned")?;
            if (!is_leaf || matches!(kind, Kind::Directory)) && !pin.directory
                || is_leaf && matches!(kind, Kind::Executable) && pin.directory
            {
                return Err("filesystem path has the wrong object type");
            }
        }
        let id = self
            .objects
            .get(&current)
            .ok_or("filesystem path was not pinned")?
            .identity;
        Ok((path, current, id))
    }
}

#[derive(Debug)]
enum OpenError {
    Missing,
    Alias,
    Other,
}

fn open(path: &str, executable: bool) -> Result<Pin, OpenError> {
    open_object(path, executable, false)
}

fn open_object(path: &str, executable: bool, protected: bool) -> Result<Pin, OpenError> {
    // SAFETY: the path is NUL-terminated, local and DOS-normalized. Inspect the
    // final component without resolving its reparse point. The already pinned
    // ancestors cannot be renamed while policy is in use.
    let handle = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            FILE_READ_ATTRIBUTES,
            if executable {
                FILE_SHARE_READ
            } else {
                FILE_SHARE_READ | FILE_SHARE_WRITE
            },
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return match io::Error::last_os_error()
            .raw_os_error()
            .map(|code| code as u32)
        {
            Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => Err(OpenError::Missing),
            _ => Err(OpenError::Other),
        };
    }
    // SAFETY: successful CreateFileW returned a uniquely owned kernel handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    // SAFETY: the handle is valid and info is a correctly sized out-parameter.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0 {
        return Err(OpenError::Other);
    }
    let directory = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (!directory
            && info.nNumberOfLinks != 1
            && !protected
            && !(executable && in_native_system_directory(path)))
    {
        return Err(OpenError::Alias);
    }
    // FILE_NAME_NORMALIZED | VOLUME_NAME_DOS. This also expands 8.3 names and
    // detects substituted drives and final paths on a different volume.
    let mut normalized = vec![0; MAX_PATH_WORDS + 8];
    let capacity = normalized.len() as u32;
    // SAFETY: normalized is a valid buffer for capacity u16 elements.
    let length = unsafe {
        GetFinalPathNameByHandleW(handle.as_raw_handle(), normalized.as_mut_ptr(), capacity, 0)
    };
    if length == 0 || length >= capacity {
        return Err(OpenError::Other);
    }
    let normalized =
        String::from_utf16(&normalized[..length as usize]).map_err(|_| OpenError::Alias)?;
    let canonical = normalized.strip_prefix(r"\\?\").ok_or(OpenError::Alias)?;
    if !same(path, canonical) {
        return Err(OpenError::Alias);
    }
    Ok(Pin {
        _handle: handle,
        identity: Identity {
            volume_serial: info.dwVolumeSerialNumber,
            file_index: u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
        },
        directory,
        #[cfg(feature = "codex-elevated")]
        links: info.nNumberOfLinks,
    })
}

#[cfg(feature = "codex-elevated")]
impl PathPins {
    pub fn protected_object(
        &mut self,
        path: &str,
    ) -> Result<(String, Identity, bool, u32), &'static str> {
        let (canonical, _, identity) = self.checked(path, Kind::ProtectedObject)?;
        let pin = self.objects.get(&canonical).ok_or("object is not pinned")?;
        Ok((canonical, identity, pin.directory, pin.links))
    }
}

fn in_native_system_directory(path: &str) -> bool {
    let mut system = [0u16; 260];
    // SAFETY: system is writable for the stated buffer length.
    let length = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) };
    if length == 0 || length as usize >= system.len() {
        return false;
    }
    // Windows Resource Protection legitimately hard-links System32 binaries
    // to the component store. Do not extend this exception to project tools.
    String::from_utf16(&system[..length as usize]).is_ok_and(|directory| contains(&directory, path))
}

fn require_ntfs(pin: &Pin) -> Result<(), &'static str> {
    let mut name = [0; 32];
    // SAFETY: the volume pin is valid and only the filesystem-name buffer is requested.
    let result = unsafe {
        GetVolumeInformationByHandleW(
            pin._handle.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if result == 0 || !name.starts_with(&[b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0]) {
        return Err("filesystem policy requires local fixed NTFS volumes");
    }
    Ok(())
}

fn syntax(path: &str) -> Result<String, &'static str> {
    let path = path.replace('/', "\\");
    let bytes = path.as_bytes();
    if bytes.len() < 4
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || bytes[2] != b'\\'
        || path.encode_utf16().count() > MAX_PATH_WORDS
    {
        return Err("expected a non-root absolute DOS path");
    }
    let mut depth = 0;
    for component in path[3..].split('\\') {
        depth += 1;
        let stem = component
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ');
        let stem = stem.to_ascii_uppercase();
        let reserved_numbered = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|index| {
                matches!(
                    index,
                    "0" | "1"
                        | "2"
                        | "3"
                        | "4"
                        | "5"
                        | "6"
                        | "7"
                        | "8"
                        | "9"
                        | "\u{b9}"
                        | "\u{b2}"
                        | "\u{b3}"
                )
            });
        if depth > MAX_DEPTH
            || component.is_empty()
            || component.ends_with(['.', ' '])
            || component
                .chars()
                .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || reserved_numbered
        {
            return Err("invalid path component or Windows device/stream path");
        }
    }
    Ok(path)
}

pub fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn same(left: &str, right: &str) -> bool {
    let left: Vec<_> = left.encode_utf16().collect();
    let right: Vec<_> = right.encode_utf16().collect();
    // SAFETY: both pointers reference exactly the stated number of u16 values.
    unsafe {
        CompareStringOrdinal(
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            1,
        ) == CSTR_EQUAL
    }
}

pub fn contains(root: &str, path: &str) -> bool {
    if same(root, path) {
        return true;
    }
    path.match_indices('\\')
        .any(|(index, _)| same(root, &path[..index]))
}

fn minimal(paths: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        if !paths.iter().enumerate().any(|(i, parent)| {
            i != index && contains(parent, path) && (i < index || !same(parent, path))
        }) {
            out.push(path.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_windows_path_alias_syntax_before_open() {
        for path in [
            r"C:\",
            r"C:drive-relative",
            r"C:\foo\..\bar",
            r"C:\foo\\bar",
            r"C:\repo\name:stream",
            r"\\?\C:\repo",
            r"\\.\pipe\test",
            r"\\server\share\repo",
            r"C:\repo\con.txt",
            r"C:\repo\LPT1",
            r"C:\repo\trailing.",
            r"C:\repo\trailing ",
            r"C:\repo\*.txt",
        ] {
            assert!(syntax(path).is_err(), "{path}");
        }
        assert_eq!(
            syntax("I:/repository spaced/leaf").unwrap(),
            r"I:\repository spaced\leaf"
        );
        assert!(contains(r"I:\Repo", r"i:\repo\child"));
        assert!(!contains(r"I:\Repo", r"I:\Repository"));
    }
}
