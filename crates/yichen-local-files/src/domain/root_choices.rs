use super::{FileError, LocalFileAvailability, LocalFileRootKind, LocalFileRootView, ROOT_CHOICE_LIMIT, REF_TTL_MS};
use std::collections::{BTreeMap, BTreeSet};
use yichen_file_native::{ConnectedRoot, LogicalDrive};

#[derive(Clone)]
pub(super) enum ChoiceSource {
    Deferred(LogicalDrive),
    Captured { drive: LogicalDrive, source: ConnectedRoot },
}
#[derive(Clone)]
pub(super) struct RootChoice {
    pub actor: String,
    pub expires: u64,
    pub source: ChoiceSource,
    pub bound_root_id: Option<String>,
    pub scope: Option<super::browse_views::BrowseScope>,
}
impl RootChoice {
    fn check(&self, actor: &str, now: u64) -> Result<(), FileError> {
        if self.actor != actor { return Err(FileError::Denied); }
        if self.expires <= now { return Err(FileError::StaleReference); }
        Ok(())
    }
    pub fn captured_source(&self) -> Result<&ConnectedRoot, FileError> {
        match &self.source {
            ChoiceSource::Captured { source, .. } => Ok(source),
            ChoiceSource::Deferred(_) => Err(FileError::Conflict),
        }
    }
}
pub(super) fn same_route(a: &ConnectedRoot, b: &ConnectedRoot) -> bool {
    a.path == b.path && a.source == b.source && a.network == b.network
}

#[cfg(test)]
pub(super) fn issue(
    registry: &mut BTreeMap<String, RootChoice>, actor: &str, drives: &[LogicalDrive], now: u64,
    token: impl FnMut() -> Result<String, FileError>,
) -> Result<Vec<LocalFileRootView>, FileError> {
    issue_scoped(registry, actor, drives, now, None, token)
}
pub(super) fn issue_scoped(
    registry: &mut BTreeMap<String, RootChoice>, actor: &str, drives: &[LogicalDrive], now: u64,
    scope: Option<&super::browse_views::BrowseScope>, mut token: impl FnMut() -> Result<String, FileError>,
) -> Result<Vec<LocalFileRootView>, FileError> {
    let retained = registry.values().filter(|choice| choice.expires > now).count();
    if retained.saturating_add(drives.len()) > ROOT_CHOICE_LIMIT { return Err(FileError::LimitExceeded); }
    let mut issued = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut views = Vec::with_capacity(drives.len());
    for drive in drives {
        if !seen.insert(*drive) { return Err(FileError::InvalidRequest); }
        let id = token()?;
        if registry.contains_key(&id) || issued.contains_key(&id) { return Err(FileError::Conflict); }
        views.push(LocalFileRootView {
            root_id: id.clone(), label: drive.label(), kind: LocalFileRootKind::LogicalDrive,
            security_generation: 0, availability: LocalFileAvailability::Unchecked,
            entry_ref: None, supported_actions: Vec::new(),
        });
        issued.insert(id, RootChoice { actor: actor.into(), expires: now.saturating_add(REF_TTL_MS),
            source: ChoiceSource::Deferred(*drive), bound_root_id: None, scope: scope.cloned() });
    }
    registry.retain(|_, choice| choice.expires > now);
    registry.extend(issued);
    Ok(views)
}
pub(super) fn get(registry: &BTreeMap<String, RootChoice>, id: &str, actor: &str, now: u64) -> Result<RootChoice, FileError> {
    let choice = registry.get(id).ok_or(FileError::StaleReference)?;
    choice.check(actor, now)?;
    Ok(choice.clone())
}
pub(super) fn capture(
    registry: &mut BTreeMap<String, RootChoice>, id: &str, actor: &str, now: u64,
    observed: &RootChoice, resolved: ConnectedRoot,
) -> Result<RootChoice, FileError> {
    let current = registry.get_mut(id).ok_or(FileError::StaleReference)?;
    current.check(actor, now)?;
    if observed.actor != current.actor || observed.expires != current.expires { return Err(FileError::StaleReference); }
    let drive = match &observed.source { ChoiceSource::Deferred(drive) => *drive, _ => return Err(FileError::Conflict) };
    match &current.source {
        ChoiceSource::Deferred(expected) if *expected == drive => {
            current.source = ChoiceSource::Captured { drive, source: resolved };
        }
        ChoiceSource::Captured { drive: expected, source } if *expected == drive && same_route(source, &resolved) => {}
        _ => return Err(FileError::Conflict),
    }
    Ok(current.clone())
}
pub(super) fn bind(
    registry: &mut BTreeMap<String, RootChoice>, id: &str, actor: &str, now: u64,
    observed: &RootChoice, root_id: &str,
) -> Result<(), FileError> {
    let current = registry.get_mut(id).ok_or(FileError::StaleReference)?;
    current.check(actor, now)?;
    if current.expires != observed.expires || !same_route(current.captured_source()?, observed.captured_source()?) {
        return Err(FileError::StaleReference);
    }
    if current.bound_root_id.as_ref().is_some_and(|bound| bound != root_id) { return Err(FileError::Conflict); }
    current.bound_root_id = Some(root_id.into());
    Ok(())
}

#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "read-diagnostics"))]
mod synthetic_windows;
