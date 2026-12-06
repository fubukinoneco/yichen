use super::*;
use std::{path::PathBuf, sync::{Arc, Barrier, Mutex}};

fn source(name: &str) -> ConnectedRoot {
    ConnectedRoot { path: PathBuf::from(format!("I:\\synthetic-only\\{name}")), source: format!("synthetic-source-{name}").into(),
        label: "Synthetic resolver, not a Windows mapping".into(), network: false }
}
fn deferred(registry: &mut BTreeMap<String, RootChoice>, actor: &str, id: &str) {
    issue(registry, actor, &[LogicalDrive::new(b'I').unwrap()], 100, || Ok(id.into())).unwrap();
}

#[test]
fn choices_are_unknown_actor_bound_and_expire_without_native_grants() {
    let mut registry = BTreeMap::new();
    deferred(&mut registry, "owner", "choice");
    let before = get(&registry, "choice", "owner", 101).unwrap();
    assert!(matches!(before.source, ChoiceSource::Deferred(_)));
    assert!(matches!(get(&registry, "choice", "remote", 101), Err(FileError::Denied)));
    assert!(matches!(get(&registry, "choice", "owner", before.expires), Err(FileError::StaleReference)));
    assert!(matches!(capture(&mut registry, "choice", "owner", before.expires, &before, source("A")), Err(FileError::StaleReference)));
    assert!(matches!(registry["choice"].source, ChoiceSource::Deferred(_)));
}

#[test]
fn choice_issue_prechecks_quota_tokens_and_duplicate_letters_without_prefix_or_eviction() {
    let mut registry = BTreeMap::new();
    deferred(&mut registry, "owner", "keep");
    assert_eq!(issue(&mut registry, "owner", &[LogicalDrive::new(b'I').unwrap()], 101, || Ok("keep".into())), Err(FileError::Conflict));
    assert_eq!(registry.len(), 1);
    let mut next = 0;
    assert_eq!(issue(&mut registry, "owner", &[LogicalDrive::new(b'I').unwrap(), LogicalDrive::new(b'I').unwrap()], 101,
        || { next += 1; Ok(format!("new-{next}")) }), Err(FileError::InvalidRequest));
    assert!(registry.contains_key("keep"));
    assert_eq!(registry.len(), 1);
    for i in 1..ROOT_CHOICE_LIMIT {
        registry.insert(format!("other-{i}"), RootChoice { actor: "other".into(), expires: u64::MAX,
            source: ChoiceSource::Deferred(LogicalDrive::new(b'I').unwrap()), bound_root_id: None, scope: None });
    }
    assert_eq!(issue(&mut registry, "new-owner", &[LogicalDrive::new(b'I').unwrap()], 101, || Ok("overflow".into())), Err(FileError::LimitExceeded));
    assert_eq!(registry.len(), ROOT_CHOICE_LIMIT);
    assert!(!registry.contains_key("overflow"));
    assert_eq!(issue(&mut registry, "owner", &[LogicalDrive::new(b'I').unwrap()], 101,
        || Ok("replace-own".into())), Err(FileError::LimitExceeded));
    assert!(registry.contains_key("keep") && !registry.contains_key("replace-own"));
    registry.get_mut("other-1").unwrap().expires = 101;
    let views = issue(&mut registry, "owner", &[LogicalDrive::new(b'I').unwrap()], 101, || Ok("another-view".into())).unwrap();
    assert_eq!(registry.len(), ROOT_CHOICE_LIMIT);
    assert!(registry.contains_key("keep") && !registry.contains_key("other-1"));
    assert_eq!(views[0].kind, LocalFileRootKind::LogicalDrive);
    assert_eq!(views[0].security_generation, 0);
    assert!(views[0].entry_ref.is_none() && views[0].supported_actions.is_empty());
}

#[test]
fn same_actor_refresh_preserves_other_views_deferred_and_fixed_captured_choices_without_extending_ttl() {
    let mut registry = BTreeMap::new();
    deferred(&mut registry, "owner", "captured-view");
    let observed = get(&registry, "captured-view", "owner", 101).unwrap();
    let captured = capture(&mut registry, "captured-view", "owner", 101, &observed, source("A")).unwrap();
    bind(&mut registry, "captured-view", "owner", 101, &captured, "original-root").unwrap();
    issue(&mut registry, "owner", &[LogicalDrive::new(b'I').unwrap()], 102, || Ok("deferred-view".into())).unwrap();
    issue(&mut registry, "owner", &[LogicalDrive::new(b'I').unwrap()], 103, || Ok("refreshed-view".into())).unwrap();
    assert_eq!(registry.len(), 3);
    let still_captured = get(&registry, "captured-view", "owner", 104).unwrap();
    assert_eq!(still_captured.expires, observed.expires);
    assert_eq!(still_captured.bound_root_id.as_deref(), Some("original-root"));
    assert!(same_route(still_captured.captured_source().unwrap(), &source("A")));
    assert!(matches!(get(&registry, "deferred-view", "owner", 104).unwrap().source, ChoiceSource::Deferred(_)));
    assert_eq!(registry["deferred-view"].expires, 102 + REF_TTL_MS);
    issue(&mut registry, "owner", &[LogicalDrive::new(b'I').unwrap()], observed.expires, || Ok("after-expiry".into())).unwrap();
    assert!(!registry.contains_key("captured-view"));
    assert!(registry.contains_key("deferred-view") && registry.contains_key("refreshed-view"));
}

#[test]
fn capture_competition_fixes_one_route_and_original_binding() {
    let mut map = BTreeMap::new();
    deferred(&mut map, "owner", "choice");
    let observed = get(&map, "choice", "owner", 101).unwrap();
    let registry = Arc::new(Mutex::new(map));
    let barrier = Arc::new(Barrier::new(3));
    let threads: Vec<_> = ["A", "B"].into_iter().map(|name| {
        let registry = registry.clone(); let barrier = barrier.clone(); let observed = observed.clone();
        std::thread::spawn(move || {
            let resolved = source(name);
            barrier.wait();
            capture(&mut registry.lock().unwrap(), "choice", "owner", 102, &observed, resolved).map(|_| name)
        })
    }).collect();
    barrier.wait();
    let results: Vec<_> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(results.iter().filter(|result| matches!(result, Err(FileError::Conflict))).count(), 1);
    let winner = *results.iter().find_map(|result| result.as_ref().ok()).unwrap();
    let mut registry = registry.lock().unwrap();
    let captured = get(&registry, "choice", "owner", 103).unwrap();
    assert!(same_route(captured.captured_source().unwrap(), &source(winner)));
    capture(&mut registry, "choice", "owner", 103, &observed, source(winner)).unwrap();
    bind(&mut registry, "choice", "owner", 103, &captured, "original-root").unwrap();
    assert_eq!(bind(&mut registry, "choice", "owner", 104, &captured, "new-entity-grants"), Err(FileError::Conflict));
    assert_eq!(registry["choice"].bound_root_id.as_deref(), Some("original-root"));
}

#[test]
fn expired_or_removed_choice_cannot_publish_a_late_resolution() {
    let mut registry = BTreeMap::new();
    deferred(&mut registry, "owner", "old");
    let observed = get(&registry, "old", "owner", 101).unwrap();
    issue(&mut registry, "owner", &[LogicalDrive::new(b'I').unwrap()], observed.expires, || Ok("new".into())).unwrap();
    assert!(matches!(capture(&mut registry, "old", "owner", observed.expires + 1, &observed, source("A")), Err(FileError::StaleReference)));
    assert!(matches!(registry["new"].source, ChoiceSource::Deferred(_)));
    let observed = get(&registry, "new", "owner", registry["new"].expires - 1).unwrap();
    registry.remove("new");
    assert!(matches!(capture(&mut registry, "new", "owner", observed.expires - 1, &observed, source("B")), Err(FileError::StaleReference)));
}
