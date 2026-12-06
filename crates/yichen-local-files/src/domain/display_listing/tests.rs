use super::*;

fn scope(value: char) -> BrowseScope { BrowseScope { view_ref: value.to_string().repeat(64), page_generation: 1 } }
fn parent() -> StoredSnapshot {
    StoredSnapshot { identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] },
        directory: true, length: 0, creation_time: 1, last_write_time: 2, change_time: 3, attributes: 0x10 }
}

#[test]
fn child_metadata_isolates_denied_missing_and_busy_without_weakening_unknown_or_unsafe_errors() {
    use yichen_file_native::NativeError;
    let actual = parent();
    let mixed = [Ok(actual.into()), Err(NativeError::AccessDenied),
        Err(NativeError::NotFound), Err(NativeError::Conflict), Ok(actual.into())]
        .into_iter().map(child_metadata_outcome).collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(mixed, vec![ChildMetadataOutcome::Current(actual), ChildMetadataOutcome::Denied,
        ChildMetadataOutcome::Changed, ChildMetadataOutcome::Changed, ChildMetadataOutcome::Current(actual)]);
    for error in [NativeError::InvalidName, NativeError::Unavailable, NativeError::SourceUnsupported,
        NativeError::SourceUnavailable,
        NativeError::EffectUncertain, NativeError::UnsafeObject, NativeError::UnsupportedIdentityProfile,
        NativeError::VersionConflict, NativeError::LimitExceeded] {
        let batch = [Ok(actual.into()), Err(NativeError::AccessDenied), Err(error)]
            .into_iter().map(child_metadata_outcome).collect::<Result<Vec<_>, _>>();
        assert_eq!(batch, Err(FileError::from(error)), "{error:?} must fail the whole batch");
    }
}
fn entry() -> BoundEntry {
    BoundEntry { root_id: "root".into(), generation: 1, path: vec![], snapshot: parent(),
        directory_bindings: BTreeMap::new(), root_publication: None }
}
fn selector(scope: &BrowseScope, name: Option<Vec<u16>>) -> DisplaySelector {
    DisplaySelector { view_ref: scope.view_ref.clone(), page_generation: scope.page_generation,
        directory_ref: "d".repeat(64), parent: parent(), name, observed: parent() }
}
fn lease(scope: &BrowseScope, expires: u64) -> EntryLease {
    EntryLease { actor: "owner".into(), expires, entry: entry(), scope: Some(scope.clone()) }
}

#[test]
fn only_directory_display_eof_differs_from_qualified_handle_version() {
    let observed = parent();
    let mut actual = observed;
    actual.length = 98_304;
    assert!(matches_display_qualification(observed, actual));
    assert_ne!(object_revision(observed), object_revision(actual),
        "a successful qualification may have a different real directory version");
    for field in 0..7 {
        let mut changed = actual;
        match field {
            0 => changed.identity = StoredIdentity::WindowsFileId128 { volume: 1, file_id: [2; 16] },
            1 => changed.creation_time += 1,
            2 => changed.directory = false,
            3 => changed.attributes ^= 1,
            4 => changed.attributes |= 0x400,
            5 => changed.last_write_time += 1,
            _ => changed.change_time += 1,
        }
        assert!(!matches_display_qualification(observed, changed), "field={field}");
    }
    let mut file = observed;
    file.directory = false;
    file.attributes = 0x20;
    file.length = 17;
    assert!(matches_display_qualification(file, file));
    let mut changed = file;
    changed.length += 1;
    assert!(!matches_display_qualification(file, changed));
    changed = file;
    changed.last_write_time += 1;
    assert!(!matches_display_qualification(file, changed));
    changed = file;
    changed.change_time += 1;
    assert!(!matches_display_qualification(file, changed));

    // Actual readonly-I fixture a01: enumeration still had the creation-time
    // directory entry while the handle already had newer mtime/change values.
    // This is a comparator regression, not an executed domain selector claim.
    let stale = StoredSnapshot {
        identity: StoredIdentity::WindowsFileId128 { volume: 9_407_588_851_632_317_879,
            file_id: [41, 35, 56, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0] },
        directory: true, length: 0, creation_time: 134_363_826_159_461_540,
        last_write_time: 134_363_826_159_461_540, change_time: 134_363_826_159_461_540, attributes: 16,
    };
    let mut current = stale;
    current.length = 98_304;
    current.last_write_time = 134_363_826_160_288_543;
    current.change_time = 134_363_826_160_288_543;
    assert!(!matches_display_qualification(stale, current));
}

#[test]
fn signed_display_selectors_bind_actor_key_view_generation_and_parent_without_time_authority() {
    let page = scope('a');
    let value = sign_selector(&[7; 32], "owner", &selector(&page, Some(vec![0xd800, 97]))).unwrap();
    let decoded = verify_selector(&[7; 32], "owner", &value).unwrap();
    assert_eq!(decoded.name, Some(vec![0xd800, 97]));
    assert!(verify_selector(&[8; 32], "owner", &value).is_err());
    assert!(verify_selector(&[7; 32], "foreign", &value).is_err());
    assert!(verify_selector(&[7; 32], "owner", &(value.clone() + "0")).is_err());
    assert_eq!(check_selector_context(&decoded, &page, &"d".repeat(64), parent()), Ok(()));
    assert!(check_selector_context(&decoded, &scope('b'), &"d".repeat(64), parent()).is_err());
    let mut next = page; next.page_generation += 1;
    assert!(check_selector_context(&decoded, &next, &"d".repeat(64), parent()).is_err());
    let mut replacement = parent(); replacement.creation_time += 1;
    assert!(check_selector_context(&decoded, &scope('a'), &"d".repeat(64), replacement).is_err());
    // No TTL is embedded in display facts. A live view must still authorize
    // every qualification; operational leases below retain the original TTL.
    assert!(decode_hex("abc").is_err());
}

#[test]
fn twenty_thousand_display_rows_issue_no_operational_refs_or_directory_cache() {
    let page = scope('a');
    let registry = Registry::default();
    let mut keys = BTreeSet::new();
    for index in 0..20_000 {
        let value = sign_selector(&[7; 32], "owner", &selector(&page,
            Some(format!("file-{index:05}.bin").encode_utf16().collect()))).unwrap();
        assert!(keys.insert(display_key(&value)));
    }
    assert_eq!(keys.len(), 20_000);
    assert!(registry.entries.is_empty() && registry.display_qualified.is_empty()
        && registry.display_cursors.is_empty() && registry.display_directories.is_empty());
}

#[test]
fn fast_scrolling_bounds_display_refs_and_preserves_other_views_and_ordinary_leases() {
    let page = scope('a'); let other = scope('b');
    let mut registry = Registry::default();
    registry.install_display_test_view("owner", &page, entry());
    registry.install_display_test_view("owner", &other, entry());
    registry.entries.insert("ordinary".into(), lease(&page, 1_000_000));
    registry.issue_display_batch(vec![("other".into(), lease(&other, 1_000_000), "other-key".into())], &other, 10).unwrap();
    for index in 0..20_000 {
        registry.issue_display_batch(vec![(format!("ref-{index}"), lease(&page, 10 + REF_TTL_MS),
            format!("key-{index}"))], &page, 10).unwrap();
        assert!(registry.entries.len() <= DISPLAY_QUALIFIED_LIMIT + 2);
    }
    assert!(registry.entries.contains_key("ordinary") && registry.entries.contains_key("other"));
    assert_eq!(registry.display_qualified.values().filter(|row| row.scope == page).count(), DISPLAY_QUALIFIED_LIMIT);
    registry.issue_display_batch(vec![("renewed".into(), lease(&page, 11 + REF_TTL_MS), "key-19999".into())], &page, 11).unwrap();
    assert!(!registry.entries.contains_key("ref-19999"));
    assert_eq!(registry.entries["renewed"].expires, 11 + REF_TTL_MS);
    registry.remove_display_view(&page.view_ref);
    assert!(registry.display_qualified.values().all(|row| row.scope != page));
    assert!(registry.entries.contains_key("other"));
}

#[test]
fn failed_display_qualification_is_atomic_and_does_not_evict_foreign_authority() {
    let page = scope('a'); let mut registry = Registry::default();
    registry.install_display_test_view("owner", &page, entry());
    for index in 0..REF_LIMIT { registry.entries.insert(format!("ordinary-{index}"), lease(&page, 1_000_000)); }
    let result = registry.issue_display_batch(vec![("new".into(), lease(&page, 1_000_000), "new-key".into())], &page, 10);
    assert_eq!(result, Err(FileError::LimitExceeded));
    assert_eq!(registry.entries.len(), REF_LIMIT);
    assert!(registry.display_qualified.is_empty());
    let mut foreign = lease(&page, 1_000_000); foreign.actor = "foreign".into();
    assert_eq!(registry.issue_display_batch(vec![("new".into(), foreign, "key".into())], &page, 10), Err(FileError::Denied));
    assert_eq!(registry.entries.len(), REF_LIMIT);
}

#[test]
fn denied_results_retire_only_their_exact_scope_without_issuing_any_authority() {
    let page = scope('a'); let other = scope('b');
    let mut registry = Registry::default();
    registry.install_display_test_view("owner", &page, entry());
    registry.install_display_test_view("owner", &other, entry());
    registry.entries.insert("ordinary".into(), lease(&page, 1_000_000));
    for (id, scope, key) in [("old-denied", &page, "denied"), ("healthy", &page, "healthy"), ("foreign", &other, "denied")] {
        registry.issue_display_batch(vec![(id.into(), lease(scope, 1_000_000), key.into())], scope, 10).unwrap();
    }
    let denied = BTreeSet::from(["denied".into()]);
    assert_eq!(registry.issue_display_results("foreign-actor", &page, vec![], &denied, 11), Err(FileError::Denied));
    assert!(registry.entries.contains_key("old-denied"));
    registry.issue_display_results("owner", &page, vec![], &denied, 11).unwrap();
    assert!(!registry.entries.contains_key("old-denied"));
    assert!(registry.entries.contains_key("healthy") && registry.entries.contains_key("foreign") && registry.entries.contains_key("ordinary"));
    assert_eq!(registry.entries.len(), 3);
    assert_eq!(registry.display_qualified.len(), 2);
}
