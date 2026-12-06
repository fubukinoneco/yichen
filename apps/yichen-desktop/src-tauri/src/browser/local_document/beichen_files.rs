//! Narrow handoff from the already-authorized original Beichen engineering owner.

use std::{ffi::OsStr, path::{Path, PathBuf}, time::Instant};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_file_native::NativeDirectory;

use crate::browser_service::ConversationBrowserScope;
use crate::browser::{DesktopBrowserState, chat_scoped::emit_chat_browser_changed};
use super::{CAPACITY, DENIED, Document, INVALID, MAX_BYTES, MAX_HTML, MAX_RESOURCES,
    OfferReceipt, context, file_type, hex_id, runtime_candidate};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    path: PathBuf,
    name: String,
    volume: u64,
    object_id: String,
    last_write_100ns: i64,
    size_bytes: u64,
    expected_sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenStage {
    operation_id: String,
    top: Part,
    resources: Vec<Part>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenOfferLookup {
    operation_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenCommit {
    intent_id: String,
}

pub(crate) fn lookup(app: &AppHandle, scope: &ConversationBrowserScope, source_run: &str, request: BeichenOfferLookup)
    -> Result<Option<OfferReceipt>, &'static str> {
    let browser = app.state::<DesktopBrowserState>();
    let owner = context(app)?;
    let state = browser.inner.lock().map_err(|_| CAPACITY)?;
    if state.owner.as_ref() != Some(&owner) { return Ok(None); }
    state.document_offers.beichen_receipt(scope, source_run, &request.operation_id, Instant::now())
}

pub(crate) fn stage(app: &AppHandle, scope: &ConversationBrowserScope, source_run: &str,
    request: BeichenStage, current: impl Fn() -> Result<(), &'static str>) -> Result<OfferReceipt, &'static str> {
    if request.resources.len() > MAX_RESOURCES || !hex_id(&request.operation_id, 32) { return Err(INVALID); }
    let owner = context(app)?;
    let browser = app.state::<DesktopBrowserState>();
    current()?;
    browser.with_scope(owner.clone(), |state| state.document_offers.require_new_beichen_stage(
        scope, source_run, &request.operation_id, Instant::now()))??;
    let parent = request.top.path.parent().filter(|path| local_drive_path(path)).ok_or(INVALID)?.to_owned();
    let folder = NativeDirectory::open_trusted(&parent).map_err(|_| DENIED)?;
    let mut remaining = MAX_BYTES;
    let doc = Document::parts(std::iter::once(request.top).chain(request.resources).enumerate()
        .map(|(index, part)| {
            file_type(&part.name, index == 0)?;
            let limit = if index == 0 { remaining.min(MAX_HTML) } else { remaining };
            let length = usize::try_from(part.size_bytes).ok().filter(|size| *size <= limit).ok_or(INVALID)?;
            if part.path.parent() != Some(parent.as_path()) || part.path.file_name() != Some(OsStr::new(&part.name))
                || !hex_id(&part.object_id, 32) || part.volume == 0
                || part.expected_sha256.as_deref().is_some_and(|value| !hex_id(value, 64))
            { return Err(INVALID); }
            current()?;
            let mut file = folder.open_file(OsStr::new(&part.name), false).map_err(|_| DENIED)?;
            let snapshot = file.snapshot().map_err(|_| DENIED)?;
            let (volume, id) = snapshot.identity.id128_parts().ok_or(DENIED)?;
            if volume != part.volume || hex::encode(id) != part.object_id
                || snapshot.last_write_time != part.last_write_100ns || snapshot.length != part.size_bytes
            { return Err(DENIED); }
            let bytes = file.read_range(snapshot, 0, length as u32).map_err(|_| DENIED)?;
            if part.expected_sha256.as_ref().is_some_and(|expected| *expected != format!("{:x}", Sha256::digest(&bytes))) {
                return Err("browser.document_revision_conflict");
            }
            current()?;
            remaining -= length;
            Ok((part.name, bytes, format!("{volume:016x}{}", part.object_id)))
        }))?;
    current()?;
    browser.with_scope(owner, |state| {
        let now = Instant::now();
        state.document_offers.require_new_beichen_stage(scope, source_run, &request.operation_id, now)?;
        state.document_offers.offer(scope.clone(), request.operation_id, None, doc, Some(source_run.to_owned()),
            None, true, runtime_candidate(app), now)
    })?
}

pub(crate) fn commit(app: &AppHandle, scope: &ConversationBrowserScope, source_run: &str, request: BeichenCommit,
    current: impl Fn() -> Result<(), &'static str>)
    -> Result<OfferReceipt, &'static str> {
    if !hex_id(&request.intent_id, 32) { return Err(INVALID); }
    let browser = app.state::<DesktopBrowserState>();
    let result = browser.with_scope(context(app)?, |state| {
        current()?;
        state.document_offers.commit(scope, source_run, &request.intent_id, Instant::now())
    })??;
    emit_chat_browser_changed(app);
    Ok(result)
}

fn local_drive_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    matches!(path.components().next(), Some(Component::Prefix(value)) if matches!(value.kind(), Prefix::Disk(_)))
        && path.is_absolute()
        && path.components().all(|part| !matches!(part, Component::ParentDir | Component::CurDir))
}
