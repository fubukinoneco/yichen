use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use crate::activation::{SHORT_RELEASES_DIRECTORY, SHORT_SLOT_LEN};
use crate::data_scope::BackupDataScope;
use crate::installer_upgrade::progress;
use crate::manifest::{fast_program::{BROWSER_RUNTIME_MEMBERS, STARTUP_MEMBERS}, lower_hex};
use crate::tree;

#[derive(Debug)]
pub(super) enum Failure {
    Busy(String),
    Fatal(String),
}

type ProbeResult<T> = Result<T, Failure>;

#[derive(Clone, Copy)]
enum FileProbe { Ordinary, Executable, Data }

struct Probe<'a> { root: &'a Path, scope: &'static str, deadline: Option<Instant> }

pub(crate) fn describe(code: &str, scope: &str, relative: &Path, operation: &str, error: Option<&io::Error>) -> String {
    let relative = if relative.as_os_str().is_empty() { Path::new(".") } else { relative };
    let os = error.and_then(io::Error::raw_os_error).map_or_else(|| "none".into(), |code| code.to_string());
    format!("{code}:scope={scope}:relative_path={relative:?}:operation={operation}:os_error={os}")
}

impl Probe<'_> {
    fn failure(&self, code: &str, relative: &Path, operation: &str) -> Failure {
        Failure::Fatal(describe(code, self.scope, relative, operation, None))
    }

    fn check(&self, relative: &Path, operation: &str) -> ProbeResult<()> {
        if self.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(self.failure("maintenance.cold_stop_scan_timeout", relative, operation));
        }
        Ok(())
    }

    fn io<T>(&self, relative: &Path, operation: &'static str, code: &str,
        run: impl FnOnce() -> io::Result<T>) -> ProbeResult<T> {
        self.check(relative, operation)?;
        #[cfg(all(test, windows))]
        observation::record(self.scope, relative, operation);
        let result = run().map_err(|error| {
            if matches!(error.raw_os_error(), Some(32 | 33)) {
                Failure::Busy(describe("maintenance.file_in_use", self.scope, relative, operation, Some(&error)))
            } else {
                Failure::Fatal(describe(code, self.scope, relative, operation, Some(&error)))
            }
        })?;
        self.check(relative, operation)?;
        Ok(result)
    }

    fn plain(&self, metadata: &fs::Metadata, relative: &Path) -> ProbeResult<()> {
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        let reparse = metadata.file_type().is_symlink();
        #[cfg(windows)]
        let reparse = reparse || metadata.file_attributes() & 0x400 != 0;
        if reparse { return Err(self.failure("maintenance.link_not_supported", relative, "metadata")); }
        Ok(())
    }

    fn directory(&self, relative: &Path, metadata: &fs::Metadata) -> ProbeResult<()> {
        self.plain(metadata, relative)?;
        if !metadata.is_dir() { return Err(self.failure("maintenance.directory_expected", relative, "metadata")); }
        Ok(())
    }

    fn metadata(&self, relative: &Path) -> ProbeResult<fs::Metadata> {
        self.io(relative, "metadata", "maintenance.path_unavailable", || {
            if relative.as_os_str().is_empty() { fs::symlink_metadata(self.root) }
            else { fs::symlink_metadata(self.root.join(relative)) }
        })
    }

    fn present_metadata(&self, relative: &Path) -> ProbeResult<Option<fs::Metadata>> {
        self.io(relative, "metadata", "maintenance.path_unavailable", || match fs::symlink_metadata(self.root.join(relative)) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        })
    }

    fn file(&self, relative: &Path, mode: FileProbe) -> ProbeResult<()> {
        let mut options = OpenOptions::new();
        // Executable images can retain a section after closing their ordinary
        // handles. A write-capable open detects that image lock without writing.
        options.read(true).write(matches!(mode, FileProbe::Executable));
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
            if !matches!(mode, FileProbe::Ordinary) { options.share_mode(0); }
        }
        let file = self.io(relative, "open_file", "maintenance.file_unreadable", || options.open(self.root.join(relative)))?;
        #[cfg(windows)]
        {
            let information = self.io(relative, "file_identity", "maintenance.file_identity_unavailable", || {
                winapi_util::file::information(&file)
            })?;
            let attributes = information.file_attributes();
            if attributes & 0x400 != 0 { return Err(self.failure("maintenance.link_not_supported", relative, "file_identity")); }
            if attributes & 0x10 != 0 { return Err(self.failure("maintenance.file_expected", relative, "file_identity")); }
            if information.number_of_links() != 1 {
                return Err(self.failure("maintenance.hard_link_not_supported", relative, "file_identity"));
            }
        }
        #[cfg(not(windows))]
        {
            let metadata = self.io(relative, "file_identity", "maintenance.file_identity_unavailable", || file.metadata())?;
            if !metadata.is_file() { return Err(self.failure("maintenance.file_expected", relative, "file_identity")); }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.nlink() != 1 {
                    return Err(self.failure("maintenance.hard_link_not_supported", relative, "file_identity"));
                }
            }
        }
        Ok(())
    }

    fn startup_file(&self, relative: &Path) -> ProbeResult<()> {
        let parent = relative.parent().expect("bound startup path has a parent");
        let mut prefix = PathBuf::new();
        for component in parent.components() {
            let Component::Normal(name) = component else {
                return Err(self.failure("maintenance.activation_resource_scope_invalid", relative, "metadata"));
            };
            prefix.push(name);
            self.directory(&prefix, &self.metadata(&prefix)?)?;
        }
        let metadata = self.metadata(relative)?;
        self.plain(&metadata, relative)?;
        if !metadata.is_file() { return Err(self.failure("maintenance.file_expected", relative, "metadata")); }
        self.file(relative, FileProbe::Executable)
    }

    fn walk(&self, data_scope: Option<BackupDataScope>) -> ProbeResult<()> {
        let mut pending = vec![PathBuf::new()];
        let (mut files, mut directories) = (0, 0);
        while let Some(directory) = pending.pop() {
            self.directory(&directory, &self.metadata(&directory)?)?;
            let mut entries = self.io(&directory, "read_directory", "maintenance.directory_unreadable", || {
                fs::read_dir(self.root.join(&directory))
            })?;
            let mut seen = BTreeSet::new();
            while let Some(entry) = self.io(&directory, "next_entry", "maintenance.directory_unreadable", || entries.next().transpose())? {
                let relative = directory.join(entry.file_name());
                let name = relative.to_str().ok_or_else(|| self.failure("maintenance.path_encoding_not_supported", &relative, "enumerate"))?;
                if data_scope.is_some() && name.replace('\\', "/").eq_ignore_ascii_case(tree::WRITER_LOCK) { continue; }
                if data_scope.is_none() && directory.as_os_str().is_empty() {
                    if name.eq_ignore_ascii_case("data") || tree::is_resource_data_name(name) { continue; }
                    if name == crate::automatic_backup::DIRECTORY {
                        crate::automatic_backup::validate_namespace(self.root).map_err(|error| {
                            self.failure(&error, &relative, "validate_automatic_backup")
                        })?;
                        continue;
                    }
                }
                if !seen.insert(entry.file_name().to_string_lossy().to_lowercase()) {
                    return Err(self.failure("maintenance.case_alias_not_supported", &relative, "enumerate"));
                }
                if data_scope.is_some_and(|scope| scope.retains_retired_browser_entry(&relative)) { continue; }
                let metadata = self.io(&relative, "metadata", "maintenance.path_unavailable", || entry.metadata())?;
                self.plain(&metadata, &relative)?;
                if let Some(scope) = data_scope {
                    scope.validate_entry(&relative, metadata.is_dir())
                        .map_err(|error| self.failure(error, &relative, "metadata"))?;
                }
                if metadata.is_dir() {
                    if !data_scope.is_some_and(|scope| scope.excludes_directory(&relative)
                        || scope.retains_live_component_webview(self.root, &relative)) { pending.push(relative); }
                    continue;
                }
                if !metadata.is_file() { return Err(self.failure("maintenance.file_expected", &relative, "metadata")); }
                if data_scope.is_some_and(|scope| scope.excludes_file(&relative)) {
                    continue;
                }
                let suffix = &name.as_bytes()[name.len().saturating_sub(4)..];
                let mode = if data_scope.is_some() { FileProbe::Data }
                    else if suffix.eq_ignore_ascii_case(b".exe") || suffix.eq_ignore_ascii_case(b".dll") { FileProbe::Executable }
                    else { FileProbe::Ordinary };
                self.file(&relative, mode)?;
                files += 1;
                progress::scan(files, directories);
            }
            directories += 1;
            progress::scan(files, directories);
        }
        self.check(Path::new(""), "scan_complete")
    }
}

pub(super) fn postgres_cold(data: &Path, deadline: Option<Instant>) -> ProbeResult<()> {
    let probe = Probe { root: data, scope: "data", deadline };
    let root = Path::new("");
    probe.directory(root, &probe.metadata(root)?)?;
    for relative in [Path::new("postgres"), Path::new("postgres/cluster")] {
        let Some(metadata) = probe.present_metadata(relative)? else { return Ok(()); };
        probe.directory(relative, &metadata)?;
    }
    // The presence of a marker blocks maintenance, but never authorizes a kill
    // or removal. Permission or other IO errors are not evidence of absence.
    let marker = Path::new("postgres/cluster/postmaster.pid");
    if probe.present_metadata(marker)?.is_some() {
        return Err(Failure::Busy(describe("maintenance.postgres_not_cold", "data", marker, "metadata", None)));
    }
    Ok(())
}

pub(super) fn startup_files(installation: &Path, current: &Path, deadline: Option<Instant>) -> ProbeResult<()> {
    let probe = Probe { root: installation, scope: "program", deadline };
    let root = Path::new("");
    probe.directory(root, &probe.metadata(root)?)?;
    let slot = current.strip_prefix(installation).map_err(|_| {
        probe.failure("maintenance.activation_resource_scope_invalid", root, "select_startup_files")
    })?;
    if !slot.as_os_str().is_empty() {
        let mut components = slot.components();
        if !matches!(components.next(), Some(Component::Normal(name)) if name == SHORT_RELEASES_DIRECTORY)
            || !matches!(components.next(), Some(Component::Normal(name)) if name.to_str().is_some_and(|name| lower_hex(name, SHORT_SLOT_LEN)))
            || components.next().is_some() {
            return Err(probe.failure("maintenance.activation_resource_scope_invalid", slot, "select_startup_files"));
        }
        probe.startup_file(Path::new("yichen.exe"))?;
    }
    for name in STARTUP_MEMBERS { probe.startup_file(&slot.join(name))?; }
    // A WebView subprocess can outlive the desktop and its writer lease. Its
    // fixed runtime is program material, unlike the retained profile/credentials.
    // Historical system-runtime packages have no bundled directory to retire.
    let browser_runtime = slot.join("runtime/webview2");
    if let Some(metadata) = probe.present_metadata(&browser_runtime)? {
        probe.directory(&browser_runtime, &metadata)?;
        for name in BROWSER_RUNTIME_MEMBERS { probe.startup_file(&slot.join(name))?; }
    }
    probe.check(slot, "startup_files_complete")
}

pub(super) fn walk_program(program: &Path, deadline: Option<Instant>) -> ProbeResult<()> {
    Probe { root: program, scope: "program", deadline }.walk(None)
}

pub(super) fn walk_data(data: &Path, scope: BackupDataScope, deadline: Option<Instant>) -> ProbeResult<()> {
    Probe { root: data, scope: "data", deadline }.walk(Some(scope))
}

#[cfg(windows)]
pub(crate) fn probe_data_member(root: &Path, relative: &Path, exclusive: bool) -> crate::MaintenanceResult<()> {
    // The source inventory already rejected non-files/reparses. The read
    // handle also validates the actual opened object and link count.
    let mode = if exclusive { FileProbe::Data } else { FileProbe::Ordinary };
    Probe { root, scope: "data", deadline: None }.file(relative, mode).map_err(|error| match error {
        Failure::Busy(error) | Failure::Fatal(error) => error,
    })
}

#[cfg(all(test, windows))]
pub(super) mod observation {
    use super::*;
    use std::cell::RefCell;

    type Operation = (&'static str, PathBuf, &'static str);
    thread_local! { static TRACE: RefCell<Option<Vec<Operation>>> = const { RefCell::new(None) }; }

    pub(super) fn record(scope: &'static str, relative: &Path, operation: &'static str) {
        TRACE.with(|trace| {
            if let Some(trace) = trace.borrow_mut().as_mut() { trace.push((scope, relative.to_path_buf(), operation)); }
        });
    }

    pub(in crate::cold) fn observe<T>(run: impl FnOnce() -> T) -> (T, Vec<Operation>) {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) { TRACE.with(|trace| { trace.borrow_mut().take(); }); }
        }
        TRACE.with(|trace| { assert!(trace.borrow_mut().replace(Vec::new()).is_none()); });
        let _reset = Reset;
        let result = run();
        (result, TRACE.with(|trace| trace.borrow_mut().take().expect("active trace")))
    }
}
