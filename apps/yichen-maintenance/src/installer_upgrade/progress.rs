use std::path::Path;

#[cfg(windows)]
use std::{cell::RefCell, ffi::OsStr, time::Instant};
#[cfg(windows)]
use yichen_file_native::{NativeDirectory, NativeFile};

#[cfg(windows)]
struct State { file: NativeFile, started: Instant, stage: String, counts: Option<(u64, u64, bool)> }
#[cfg(windows)]
thread_local! { static ACTIVE: RefCell<Option<State>> = const { RefCell::new(None) }; }
pub(crate) struct Scope;
impl Drop for Scope {
    fn drop(&mut self) { #[cfg(windows)] ACTIVE.with(|active| { active.borrow_mut().take(); }); }
}

pub(crate) fn begin(path: Option<&Path>) -> Scope {
    #[cfg(windows)]
    if let Some(path) = path {
        let file = path.parent().and_then(|parent| NativeDirectory::open_trusted(parent).ok())
            .and_then(|parent| path.file_name().and_then(OsStr::to_str).and_then(|name| parent.create_file(name).ok()));
        if let Some(file) = file { ACTIVE.with(|active| { *active.borrow_mut() = Some(State {
            file, started: Instant::now(), stage: "checking".into(), counts: None }); }); }
        stage("checking");
    }
    #[cfg(not(windows))] let _ = path;
    Scope
}

pub(crate) fn stage(value: &str) {
    #[cfg(windows)]
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        if let Some(state) = active.as_mut() { state.stage = value.into(); state.counts = None; }
    });
    #[cfg(not(windows))] let _ = value;
    emit();
}

pub(crate) fn copied(files: u64, bytes: u64, complete: bool) {
    #[cfg(windows)] ACTIVE.with(|active| { if let Some(state) = active.borrow_mut().as_mut() { state.counts = Some((files, bytes, complete)); } });
    #[cfg(not(windows))] let _ = (files, bytes, complete);
    emit();
}

fn emit() {
    #[cfg(windows)]
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let Some(state) = active.as_mut() else { return; };
        let mut text = format!("[progress]\r\nschema_version=1\r\nstage={}\r\nelapsed_ms={}\r\n", state.stage, state.started.elapsed().as_millis());
        if let Some((files, bytes, complete)) = state.counts {
            text.push_str(&format!("counts_scope=current_copy_tree\r\nfiles_total={files}\r\nbytes_total={bytes}\r\n"));
            if complete { text.push_str(&format!("files_done={files}\r\nbytes_done={bytes}\r\n")); }
        }
        // Fixed-size same-handle writes avoid reopening an externally replaceable progress path.
        let mut units = std::iter::once(0xfeff).chain(text.encode_utf16()).collect::<Vec<_>>();
        units.resize(2048, u16::from(b' '));
        let bytes = units.into_iter().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        if state.file.write_range(0, &bytes).and_then(|()| state.file.sync()).is_err() { active.take(); }
    });
}
