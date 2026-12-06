use super::*;

fn registry() -> Registry {
    Registry::default()
}

fn lease(actor: &str, expires: u64, generation: u64) -> EntryLease {
    let identity = StoredIdentity::WindowsFileId128 {
        volume: 1,
        file_id: [1; 16],
    };
    EntryLease {
        actor: actor.into(),
        expires,
        scope: None,
        entry: BoundEntry {
            root_id: "same-physical-root".into(),
            generation,
            path: vec![BoundComponent {
                name: "synthetic.bin".encode_utf16().collect(),
                identity,
                creation_time: Some(11),
            }],
            snapshot: StoredSnapshot {
                identity,
                directory: false,
                length: 17,
                creation_time: 11,
                last_write_time: 12,
                change_time: 13,
                attributes: 0,
            },
            directory_bindings: BTreeMap::new(),
            root_publication: None,
        },
    }
}

fn cursor(actor: &str, expires: u64) -> Cursor {
    Cursor {
        actor: actor.into(),
        directory_ref: "original-directory-ref".into(),
        revision: "original-revision".into(),
        stamp: FileAuthorizationStamp { member_revision: 9 },
        offset: 256,
        expires,
        scope: None,
        member_names: None,
    }
}

#[test]
fn page_batch_preserves_actor_generation_entity_and_expiry_boundaries() {
    let mut registry = registry();
    registry
        .entries
        .insert("expired".into(), lease("other", 20, 1));
    registry
        .entries
        .insert("live-other".into(), lease("other", 21, 2));
    registry
        .cursors
        .insert("expired-cursor".into(), cursor("other", 20));
    registry
        .cursors
        .insert("live-cursor".into(), cursor("other", 21));
    registry
        .issue_batch(
            vec![
                ("first".into(), lease("source", 20 + REF_TTL_MS, 3)),
                ("second".into(), lease("source", u64::MAX, 4)),
            ],
            Some(("next".into(), cursor("source", 20 + REF_TTL_MS))),
            20,
        )
        .unwrap();
    assert_eq!(registry.entries.len(), 3);
    assert!(!registry.entries.contains_key("expired"));
    assert_eq!(registry.entries["live-other"].actor, "other");
    assert_eq!(registry.entries["live-other"].expires, 21);
    let first = &registry.entries["first"];
    assert_eq!(first.actor, "source");
    assert_eq!(first.expires, 20 + REF_TTL_MS);
    assert_eq!(first.entry.root_id, "same-physical-root");
    assert_eq!(first.entry.generation, 3);
    assert_eq!(first.entry.path[0].creation_time, Some(11));
    assert_eq!(first.entry.path[0].identity, first.entry.snapshot.identity);
    assert_eq!(registry.entries["second"].entry.generation, 4);
    assert_eq!(registry.entries["second"].expires, u64::MAX);
    assert_eq!(registry.cursors.len(), 2);
    let next = &registry.cursors["next"];
    assert_eq!(next.actor, "source");
    assert_eq!(next.directory_ref, "original-directory-ref");
    assert_eq!(next.revision, "original-revision");
    assert_eq!(next.stamp.member_revision, 9);
    assert_eq!(next.offset, 256);
    assert_eq!(next.expires, 20 + REF_TTL_MS);
}

#[test]
fn page_batch_ref_quota_failure_never_installs_prefix_or_evicts_live_refs() {
    let mut registry = registry();
    for index in 0..REF_LIMIT - 1 {
        registry
            .entries
            .insert(format!("other-{index}"), lease("other", 99, 1));
    }
    registry
        .entries
        .insert("expired".into(), lease("source", 10, 2));
    let entries = vec![
        ("first".into(), lease("source", 99, 3)),
        ("second".into(), lease("source", 99, 3)),
    ];
    assert_eq!(
        registry.issue_batch(entries, Some(("next".into(), cursor("source", 99))), 10),
        Err(FileError::LimitExceeded)
    );
    assert_eq!(registry.entries.len(), REF_LIMIT - 1);
    assert!(
        registry
            .entries
            .values()
            .all(|lease| lease.actor == "other" && lease.expires == 99)
    );
    assert!(!registry.entries.contains_key("first"));
    assert!(!registry.entries.contains_key("second"));
    assert!(registry.cursors.is_empty());
    registry
        .issue_batch(vec![("one-slot".into(), lease("source", 99, 3))], None, 10)
        .unwrap();
    assert_eq!(registry.entries.len(), REF_LIMIT);
    assert_eq!(
        registry.issue_batch(vec![("extra".into(), lease("source", 99, 3))], None, 10),
        Err(FileError::LimitExceeded)
    );
    assert_eq!(registry.entries.len(), REF_LIMIT);
}

#[test]
fn page_batch_cursor_quota_failure_never_installs_entry_or_cursor_prefix() {
    let mut registry = registry();
    registry
        .entries
        .insert("live-other".into(), lease("other", 99, 1));
    for index in 0..CURSOR_LIMIT {
        registry
            .cursors
            .insert(format!("other-{index}"), cursor("other", 99));
    }
    assert_eq!(
        registry.issue_batch(
            vec![
                ("first".into(), lease("source", 99, 2)),
                ("second".into(), lease("source", 99, 2))
            ],
            Some(("next".into(), cursor("source", 99))),
            10,
        ),
        Err(FileError::LimitExceeded)
    );
    assert_eq!(registry.entries.len(), 1);
    assert_eq!(registry.entries["live-other"].actor, "other");
    assert_eq!(registry.cursors.len(), CURSOR_LIMIT);
    assert!(!registry.cursors.contains_key("next"));
    registry.cursors.get_mut("other-0").unwrap().expires = 10;
    registry
        .issue_batch(
            vec![("first".into(), lease("source", 99, 2))],
            Some(("next".into(), cursor("source", 99))),
            10,
        )
        .unwrap();
    assert_eq!(registry.entries.len(), 2);
    assert_eq!(registry.cursors.len(), CURSOR_LIMIT);
    assert!(!registry.cursors.contains_key("other-0"));
}

#[test]
fn page_batch_bounds_and_token_collisions_fail_without_installing_prefix() {
    let mut registry = registry();
    registry
        .entries
        .insert("live-other".into(), lease("other", 99, 1));
    let oversized = (0..=LOCAL_FILE_LIST_PAGE_MAX)
        .map(|index| (format!("new-{index}"), lease("source", 99, 2)))
        .collect();
    assert_eq!(
        registry.issue_batch(oversized, None, 10),
        Err(FileError::LimitExceeded)
    );
    assert_eq!(registry.entries.len(), 1);
    assert_eq!(
        registry.issue_batch(
            vec![
                ("first".into(), lease("source", 99, 2)),
                ("live-other".into(), lease("source", 99, 2))
            ],
            None,
            10
        ),
        Err(FileError::Unavailable)
    );
    assert_eq!(registry.entries.len(), 1);
    assert_eq!(registry.entries["live-other"].actor, "other");
    assert_eq!(
        registry.issue_batch(
            vec![
                ("duplicate".into(), lease("source", 99, 2)),
                ("duplicate".into(), lease("source", 99, 2))
            ],
            None,
            10
        ),
        Err(FileError::Unavailable)
    );
    assert!(!registry.entries.contains_key("duplicate"));
    registry
        .cursors
        .insert("cursor-other".into(), cursor("other", 99));
    assert_eq!(
        registry.issue_batch(
            vec![("first".into(), lease("source", 99, 2))],
            Some(("cursor-other".into(), cursor("source", 99))),
            10
        ),
        Err(FileError::Unavailable)
    );
    assert!(!registry.entries.contains_key("first"));
    assert_eq!(registry.cursors["cursor-other"].actor, "other");
    registry.issue_batch(Vec::new(), None, 99).unwrap();
    assert!(
        registry.entries.is_empty(),
        "empty successful pages also expire refs once"
    );
}

#[cfg(feature = "read-diagnostics")]
#[test]
fn page_batch_expiry_work_is_independent_of_issued_row_count() {
    let mut traces = Vec::new();
    for batch_size in [128, 256] {
        let mut registry = registry();
        for index in 0..4096 {
            registry
                .entries
                .insert(format!("existing-{index}"), lease("other", 99, 1));
        }
        let entries = (0..batch_size)
            .map(|index| (format!("new-{index}"), lease("source", 99, 2)))
            .collect();
        let (result, trace) = crate::read_diagnostics::observe_local_file_reads(|| {
            registry.issue_batch(entries, Some(("next".into(), cursor("source", 99))), 10)
        });
        result.unwrap();
        assert_eq!(trace.entry_expiry_sweeps, 1);
        assert_eq!(trace.entry_expiry_visits, 4096);
        assert_eq!(trace.entry_leases_issued, batch_size as u64);
        assert_eq!(trace.cursor_expiry_sweeps, 1);
        assert_eq!(registry.entries.len(), 4096 + batch_size);
        traces.push(trace);
    }
    assert_eq!(traces[0].entry_expiry_visits, traces[1].entry_expiry_visits);
    assert_eq!(
        traces[0].entry_leases_issued * 2,
        traces[1].entry_leases_issued
    );
}
