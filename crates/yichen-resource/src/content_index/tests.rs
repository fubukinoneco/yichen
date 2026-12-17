use super::*;
use crate::manager::directory_root_package;
use crate::resource_boundary_index::scan_resource_boundary;
use crate::temporary_index_commit::{
    TEMPORARY_INDEX_EXTENSION_NAMESPACE, TEMPORARY_INDEX_EXTENSION_REF,
};
use crate::{encode_resource_index_document, replace_package, write_new_package};
use serde_json::json;
use yichen_contracts::{
    RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
    ResourceBoundaryKind, ResourceIndexDocument, ResourceIndexDocumentProvenance,
    ResourceIndexSourceSnapshot, ResourceManagerFactCompleteness, ResourceManagerItemScriptFacts,
    ResourceManagerPackageScriptFacts, ResourceManagerResourceItem, ResourceManagerSourceRef,
};

struct Fixture {
    _root: tempfile::TempDir,
    package: PathBuf,
    credential: PathBuf,
    state: PathBuf,
    store: ContentIndexStore,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("Demo");
        fs::create_dir(&package).unwrap();
        let items = [("item-a", "a.txt"), ("item-b", "b.txt")]
            .into_iter()
            .map(|(id, name)| {
                fs::write(package.join(name), b"resource").unwrap();
                ResourceManagerResourceItem {
                    item_id: id.into(),
                    source_labels: vec![name.into()],
                    boundary_kind: Some(ResourceBoundaryKind::SingleFile),
                    containing_group: None,
                    indexing_note: String::new(),
                    source_refs: vec![ResourceManagerSourceRef {
                        relative_ref: name.into(),
                        role: "resource_boundary".into(),
                    }],
                    script_facts: ResourceManagerItemScriptFacts {
                        total_size_bytes: 8,
                        modified_at_unix_ms: None,
                        inspected_at_unix_ms: 2,
                        detected_formats: vec![],
                        facets: vec![],
                        completeness: ResourceManagerFactCompleteness::Partial,
                        lightweight_technical: None,
                    },
                    llm_semantics: Default::default(),
                    knowledge_indexed: false,
                    information_indexed: false,
                }
            })
            .collect();
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Demo".into(),
                credential_revision: 1,
                total_size_bytes: None,
                folder_modified_at_unix_ms: None,
                captured_at_unix_ms: 2,
            },
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".into(),
                folder_modified_at_unix_ms: None,
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: None,
                observed_at_unix_ms: 2,
                extractor_id: "test".into(),
                extractor_version: "1".into(),
                completeness: ResourceManagerFactCompleteness::Partial,
            },
            package_semantics: Default::default(),
            items,
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "test-run".into(),
                pipeline_id: "resource.index_pipeline.test".into(),
                pipeline_version: 1,
                script_producers: vec!["test.script".into()],
                semantic_producers: vec!["test.semantic".into()],
                committed_at_unix_ms: 3,
            },
        };
        let index = encode_resource_index_document(&document).unwrap();
        let mut archive = directory_root_package(17, "Demo".into(), 1);
        archive.credential.extensions.insert(
            TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
            ResourceExtensionDeclaration {
                metadata_ref: TEMPORARY_INDEX_EXTENSION_REF.to_owned(),
                schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
                size_bytes: index.len() as u64,
            },
        );
        archive
            .extension_metadata
            .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), index);
        let credential = package.join("17.ycr");
        write_new_package(&credential, &archive).unwrap();
        let state = root.path().join("state");
        let store = ContentIndexStore::new(state.clone());
        Self {
            _root: root,
            package,
            credential,
            state,
            store,
        }
    }

    fn receive(&self, item: &str, task: &str, output: Value) -> Result<ContentIndexView> {
        self.store
            .receive(&self.credential, 17, item, 1, task, &output.to_string())
    }

    fn approve(&self, item: &str, task: &str) -> Result<ContentIndexView> {
        self.store
            .approve(&self.credential, 17, item, task, None, 10)
    }

    fn load(&self, item: &str) -> ContentIndexView {
        self.store.load(&self.credential, 17, item).unwrap()
    }

    fn open(&self, item: &str, reference: &str) -> Result<ContentSourceDocument> {
        self.store.open(&self.credential, 17, item, reference)
    }
}

#[test]
fn ordered_package_delivery_never_exposes_a_partial_or_cross_bound_group() {
    let f = Fixture::new();
    let a = r#"{"values":{"title":"A"}}"#;
    let b = r#"{"values":{"title":"B"}}"#;
    let rows = [
        PendingDelivery {
            item_id: "item-a",
            execution_ref: "a1",
            raw: a,
        },
        PendingDelivery {
            item_id: "item-b",
            execution_ref: "b1",
            raw: "bad",
        },
    ];
    assert_eq!(
        f.store.receive_group(&f.credential, 17, 1, &rows),
        Err(ContentIndexError::InvalidTable)
    );
    assert!(f.load("item-a").candidate.is_none());
    assert!(f.load("item-b").candidate.is_none());

    let rows = [
        PendingDelivery {
            item_id: "item-a",
            execution_ref: "a1",
            raw: a,
        },
        PendingDelivery {
            item_id: "item-b",
            execution_ref: "b1",
            raw: b,
        },
    ];
    f.store.receive_group(&f.credential, 17, 1, &rows).unwrap();
    f.store.receive_group(&f.credential, 17, 1, &rows).unwrap();
    let changed = [
        PendingReplacement {
            item_id: "item-a",
            previous_execution_ref: "a1",
            execution_ref: "a2",
            raw: b,
        },
        PendingReplacement {
            item_id: "item-b",
            previous_execution_ref: "a1",
            execution_ref: "b2",
            raw: a,
        },
    ];
    assert_eq!(
        f.store
            .replace_pending_group(&f.credential, 17, 1, &changed),
        Err(ContentIndexError::CandidateChanged)
    );
    assert_eq!(f.load("item-a").candidate.unwrap().values["title"], "A");
    assert_eq!(f.load("item-b").candidate.unwrap().values["title"], "B");
    assert!(!f.load("item-a").published && !f.load("item-b").published);
}

#[test]
fn package_snapshot_shares_a_file_not_the_item_fields_or_original_section() {
    let f = Fixture::new();
    let record = |title: &str, section: &str, body: &str| {
        json!({"values":{
            "title":title,"aliases":[format!("Alias {title}")],
            "infoSources":[{"kind":"wiki","url":format!("https://example.net/page#{section}")}]
        },"sources":[{"kind":"wiki","text":body,
            "snapshot_source":format!("https://example.net/page#{section}"),
            "snapshot_url":"https://example.net/page"
        }]})
        .to_string()
    };
    let body = "Recorded source body, shared by both item references.";
    let a = record("A", "one", body);
    let b = record("B", "two", "");
    f.receive("item-a", "a", serde_json::from_str(&a).unwrap())
        .unwrap();
    let reference = f
        .load("item-a")
        .candidate
        .unwrap()
        .references
        .remove(0)
        .relative_ref;
    assert!(f.open("item-b", &reference).is_err());
    f.receive("item-b", "b", serde_json::from_str(&b).unwrap())
        .unwrap();
    let ca = f.load("item-a").candidate.unwrap();
    let cb = f.load("item-b").candidate.unwrap();
    assert_eq!(ca.references[0].relative_ref, cb.references[0].relative_ref);
    assert_eq!(ca.references[0].source_fragment.as_deref(), Some("one"));
    assert_eq!(cb.references[0].source_fragment.as_deref(), Some("two"));
    assert_eq!(f.open("item-b", &reference).unwrap().text, body);
    assert_eq!(ca.values["title"], "A");
    assert_eq!(cb.values["title"], "B");
    f.approve("item-a", "a").unwrap();
    assert!(!f.load("item-b").published);
    assert_eq!(
        f.load("item-a").references[0].source_fragment.as_deref(),
        Some("one")
    );
}

#[test]
fn retrieval_cache_does_not_resurrect_a_snapshot_without_a_registered_item() {
    let f = Fixture::new();
    let source = "https://example.net/page";
    let delivery = |body: &str| {
        json!({"values":{},"sources":[{"kind":"wiki","text":body,
        "snapshot_source":source,"snapshot_url":source}]})
    };
    f.receive("item-a", "a", delivery("A text that was never approved."))
        .unwrap();
    let reference = f
        .load("item-a")
        .candidate
        .unwrap()
        .references
        .remove(0)
        .relative_ref;
    f.store.discard(&f.credential, 17, "item-a", "a").unwrap();
    assert!(f.package.join(&reference).is_file());
    f.receive("item-b", "b", delivery("")).unwrap();
    let b = f.load("item-b").candidate.unwrap();
    assert!(b.references.is_empty());
    assert_eq!(b.values["infoSources"][0]["url"], source);
    assert!(f.open("item-b", &reference).is_err());
}

#[test]
fn approval_keeps_original_articles_outside_rows_and_prior_archive_sections_intact() {
    let fixture = Fixture::new();
    let before = read_package(&fixture.credential).unwrap();
    let original = format!("  明示原文。\r\n\r\n  {}\n ", "長文".repeat(25_000));
    let delivered = json!({"values":{"intro":"暂无","notes":"","known_json":{"new":[1]}}, "sources":[
        {"kind":"评论","title":"报道","url":"https://example.test/story","text":original},
        {"kind":"文稿","title":"纸本"}
    ]});
    let draft = fixture.receive("item-a", "task-a", delivered).unwrap();
    assert!(!draft.published);
    assert!(draft.values.is_empty() && draft.references.is_empty());
    let candidate = draft.candidate.as_ref().unwrap();
    let reference = &candidate.references[0].relative_ref;
    assert!(reference.ends_with("/1.md"));
    assert!(
        !serde_json::to_string(&draft)
            .unwrap()
            .contains("https://example.test")
    );
    let doc = fixture.open("item-a", reference).unwrap();
    assert_eq!(doc.text, original);
    assert_eq!(doc.metadata["url"], "https://example.test/story");
    assert_eq!(
        fixture
            .open("item-a", &candidate.references[1].relative_ref)
            .unwrap()
            .text,
        ""
    );
    assert_eq!(
        fixture.open("item-b", reference).unwrap_err(),
        ContentIndexError::MaterialUnavailable,
    );
    assert!(
        fixture
            .store
            .refresh_package(&fixture.credential, 17)
            .unwrap()["item-a"]
            .references
            .is_empty()
    );

    let approved = fixture.approve("item-a", "task-a").unwrap();
    assert!(approved.published && approved.candidate.is_none());
    assert_eq!(approved.values["intro"], "暂无");
    assert_eq!(approved.values["notes"], "");
    assert!(!approved.values.contains_key("title"));
    assert_eq!(approved.references, candidate.references);
    assert_eq!(approved.credential_revision, draft.credential_revision);
    let after = read_package(&fixture.credential).unwrap();
    assert_eq!(before.manifest, after.manifest);
    assert_eq!(
        before.extension_metadata[TEMPORARY_INDEX_EXTENSION_NAMESPACE],
        after.extension_metadata[TEMPORARY_INDEX_EXTENSION_NAMESPACE]
    );
    assert!(!String::from_utf8_lossy(&after.extension_metadata[EXTENSION]).contains("明示原文"));
    assert_eq!(fixture.open("item-a", reference).unwrap().text, original);

    // Fresh owner state can recover the published row and its source addresses,
    // but neither state browsing nor opening requires a fresh folder census.
    let portable = ContentIndexStore::new(fixture.state.join("another-owner"));
    assert_eq!(
        portable.load(&fixture.credential, 17, "item-a").unwrap(),
        approved
    );
    assert_eq!(
        fixture
            .store
            .load_package(&fixture.credential, 17)
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["item-a", "item-b"],
    );
    let scan = scan_resource_boundary(&fixture.package, Path::new(".")).unwrap();
    assert_eq!(
        scan.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["a.txt", "b.txt"]
    );
}

#[test]
fn explicit_refresh_reconciles_presence_without_recreating_files_or_mutating_the_archive() {
    let fixture = Fixture::new();
    fixture
        .receive(
            "item-a",
            "task-a",
            json!({"values":{},"sources":[{"text":"删除前内容"}]}),
        )
        .unwrap();
    let published = fixture.approve("item-a", "task-a").unwrap();
    let attachment = &published.references[0].relative_ref;
    let path = fixture.package.join(attachment);
    let manual_ref = format!(
        "{}/手工贴文.txt",
        published.source_directory.as_ref().unwrap()
    );
    fs::write(fixture.package.join(&manual_ref), "手工内容\n").unwrap();
    fs::remove_file(&path).unwrap();
    assert_eq!(fixture.load("item-a").references, published.references);
    assert_eq!(
        fixture.open("item-a", attachment).unwrap_err(),
        ContentIndexError::MaterialUnavailable
    );
    assert_eq!(
        fixture.open("item-a", &manual_ref).unwrap_err(),
        ContentIndexError::MaterialUnavailable
    );
    let restarted = ContentIndexStore::new(fixture.state.clone());
    assert_eq!(
        restarted
            .load(&fixture.credential, 17, "item-a")
            .unwrap()
            .references,
        published.references
    );

    let pin = fs::read(&fixture.credential).unwrap();
    let refreshed = fixture
        .store
        .refresh_package(&fixture.credential, 17)
        .unwrap();
    assert_eq!(
        refreshed["item-a"]
            .references
            .iter()
            .map(|r| r.relative_ref.as_str())
            .collect::<Vec<_>>(),
        [&manual_ref]
    );
    assert!(refreshed["item-b"].references.is_empty());
    assert_eq!(
        fixture.open("item-a", &manual_ref).unwrap().text,
        "手工内容\n"
    );
    assert_eq!(pin, fs::read(&fixture.credential).unwrap());
    assert_eq!(
        restarted.load(&fixture.credential, 17, "item-a").unwrap(),
        refreshed["item-a"]
    );

    // The original task's report can be pulled again, but it never repairs a
    // user deletion or commits a second delivery.
    let duplicated = fixture
        .receive(
            "item-a",
            "task-a",
            json!({"values":{},"sources":[{"text":"不应复活"}]}),
        )
        .unwrap();
    assert_eq!(duplicated, refreshed["item-a"]);
    assert!(!path.exists());
    assert_eq!(
        fixture
            .receive("item-b", "task-a", json!({"values":{}}))
            .unwrap_err(),
        ContentIndexError::CandidateChanged
    );
}

#[test]
fn first_candidate_refresh_includes_its_bucket_and_user_files_but_not_other_buckets() {
    let fixture = Fixture::new();
    let draft = fixture
        .receive(
            "item-a",
            "task-a",
            json!({"values":{"title":"title"},"sources":[
                {"kind":"removed","text":"old"}, {"kind":"article","text":"retained"}
            ]}),
        )
        .unwrap();
    let initial = draft.candidate.as_ref().unwrap();
    let removed = &initial.references[0].relative_ref;
    let retained = &initial.references[1];
    let bucket = removed.rsplit_once('/').unwrap().0;
    let slot = draft.source_directory.as_ref().unwrap();
    let added_at_root = format!("{slot}/handwritten.txt");
    let added_in_bucket = format!("{bucket}/added.md");
    let detached = format!("{slot}/.r99");
    fs::remove_file(fixture.package.join(removed)).unwrap();
    fs::write(fixture.package.join(&added_at_root), "user material").unwrap();
    fs::write(fixture.package.join(&added_in_bucket), "user addition").unwrap();
    fs::write(
        fixture.package.join(format!("{slot}/excluded.pdf")),
        "ignored",
    )
    .unwrap();
    fs::create_dir(fixture.package.join(&detached)).unwrap();
    fs::write(fixture.package.join(detached).join("1.md"), "unbound").unwrap();

    assert_eq!(fixture.load("item-a"), draft);
    assert_eq!(
        fixture.open("item-a", &added_at_root).unwrap_err(),
        ContentIndexError::MaterialUnavailable,
    );
    let pin = fs::read(&fixture.credential).unwrap();
    let refreshed = &fixture
        .store
        .refresh_package(&fixture.credential, 17)
        .unwrap()["item-a"];
    assert!(refreshed.references.is_empty() && !refreshed.published);
    let candidate = refreshed.candidate.as_ref().unwrap();
    assert_eq!(candidate.values, initial.values);
    assert_eq!(
        candidate
            .references
            .iter()
            .map(|r| &r.relative_ref)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([&retained.relative_ref, &added_at_root, &added_in_bucket]),
    );
    assert!(candidate.references.contains(retained));
    assert_eq!(
        fixture.open("item-a", &added_at_root).unwrap().text,
        "user material"
    );
    assert_eq!(pin, fs::read(&fixture.credential).unwrap());
    assert_eq!(
        ContentIndexStore::new(fixture.state.clone())
            .load(&fixture.credential, 17, "item-a")
            .unwrap(),
        *refreshed
    );
    assert_eq!(
        fixture
            .receive(
                "item-a",
                "task-a",
                json!({"values":{},"sources":[{"text":"not restored"}]})
            )
            .unwrap(),
        *refreshed,
    );
    assert_eq!(
        fixture.approve("item-a", "task-a").unwrap().references,
        candidate.references
    );
    assert!(!fixture.package.join(removed).exists());
}

#[test]
fn refresh_keeps_delivery_buckets_separate_and_approval_merges_shared_user_files_once() {
    let fixture = Fixture::new();
    fixture
        .receive(
            "item-a",
            "old",
            json!({"values":{},"sources":[{"text":"first report"}]}),
        )
        .unwrap();
    let published = fixture.approve("item-a", "old").unwrap();
    let draft = fixture
        .receive(
            "item-a",
            "new",
            json!({"values":{},"sources":[{"text":"second report"}]}),
        )
        .unwrap();
    let prior = &published.references[0].relative_ref;
    let pending = &draft.candidate.as_ref().unwrap().references[0].relative_ref;
    let slot = published.source_directory.as_ref().unwrap();
    let shared = format!("{slot}/shared.txt");
    let removed = format!("{slot}/temporary.md");
    fs::write(fixture.package.join(&shared), "shared user file").unwrap();
    fs::write(fixture.package.join(&removed), "user will remove this").unwrap();
    let refresh = || {
        fixture
            .store
            .refresh(&fixture.credential, 17, "item-a")
            .unwrap()
    };
    let refreshed = refresh();
    assert_eq!(
        refreshed
            .references
            .iter()
            .map(|r| &r.relative_ref)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([prior, &shared, &removed])
    );
    assert_eq!(
        refreshed
            .candidate
            .unwrap()
            .references
            .iter()
            .map(|r| &r.relative_ref)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([pending, &shared, &removed])
    );
    fs::remove_file(fixture.package.join(&removed)).unwrap();
    let refreshed = refresh();
    assert_eq!(refreshed.references.len(), 2);
    assert_eq!(refreshed.candidate.as_ref().unwrap().references.len(), 2);

    let accepted = fixture.approve("item-a", "new").unwrap();
    assert!(accepted.published && accepted.candidate.is_none());
    assert_eq!(accepted.references.len(), 3);
    assert_eq!(
        accepted
            .references
            .iter()
            .map(|r| &r.relative_ref)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([prior, pending, &shared])
    );
    assert!(!fixture.package.join(&removed).exists());
}

#[test]
fn new_report_without_sources_still_provides_the_existing_items_manual_directory() {
    let fixture = Fixture::new();
    let initial = fixture
        .receive("item-a", "first", json!({"values":{}}))
        .unwrap();
    let slot = initial.source_directory.as_ref().unwrap();
    let directory = fixture.package.join(slot);
    assert!(directory.is_dir());
    fixture.approve("item-a", "first").unwrap();
    fs::remove_dir(&directory).unwrap();
    fixture
        .store
        .refresh(&fixture.credential, 17, "item-a")
        .unwrap();
    assert!(!directory.exists());

    let draft = fixture
        .receive("item-a", "second", json!({"values":{},"sources":[]}))
        .unwrap();
    assert_eq!(draft.source_directory.as_ref(), Some(slot));
    assert!(directory.is_dir());
    fs::write(directory.join("manual.md"), "added manually").unwrap();
    assert!(
        fixture
            .load("item-a")
            .candidate
            .unwrap()
            .references
            .is_empty()
    );
    let refreshed = fixture
        .store
        .refresh(&fixture.credential, 17, "item-a")
        .unwrap();
    assert_eq!(refreshed.references.len(), 1);
    assert_eq!(
        refreshed.candidate.unwrap().references,
        refreshed.references
    );
}

#[test]
fn compare_and_swap_is_item_local_and_approval_only_applies_supplied_cells() {
    let fixture = Fixture::new();
    fixture
        .receive("item-a", "task-a", json!({"values":{"title":"a"}}))
        .unwrap();
    fixture
        .receive("item-b", "task-b", json!({"values":{},"sources":[]}))
        .unwrap();
    assert_eq!(
        fixture
            .receive("item-a", "later", json!({"values":{}}))
            .unwrap_err(),
        ContentIndexError::PendingCandidate,
    );
    assert_eq!(
        fixture.approve("item-a", "wrong").unwrap_err(),
        ContentIndexError::CandidateChanged
    );
    fixture.approve("item-a", "task-a").unwrap();
    let empty = fixture.approve("item-b", "task-b").unwrap();
    assert!(empty.published && empty.values.is_empty() && empty.references.is_empty());
    fixture
        .receive(
            "item-a",
            "later",
            json!({"values":{"intro":"暂无","unknown":null}}),
        )
        .unwrap();
    let corrected = fixture
        .store
        .approve(
            &fixture.credential,
            17,
            "item-a",
            "later",
            Some(BTreeMap::from([("intro".into(), json!("不用长介绍"))])),
            12,
        )
        .unwrap();
    assert_eq!(corrected.values["intro"], "不用长介绍");
    assert_eq!(corrected.values["title"], "a");
    assert_eq!(corrected.values["unknown"], Value::Null);
    let repeated = fixture
        .store
        .approve(
            &fixture.credential,
            17,
            "item-a",
            "later",
            Some(BTreeMap::from([("intro".into(), json!("不能覆盖"))])),
            13,
        )
        .unwrap();
    assert_eq!(repeated.values["intro"], "不用长介绍");
}

#[test]
fn discarded_and_stale_tasks_are_not_published_or_discovered_as_manual_material() {
    let fixture = Fixture::new();
    fixture
        .receive("item-a", "a", json!({"values":{"kind":"other"}}))
        .unwrap();
    fixture.approve("item-a", "a").unwrap();
    let to_discard = fixture
        .receive(
            "item-a",
            "b",
            json!({"values":{},"sources":[{"text":"待弃"}]}),
        )
        .unwrap();
    let reference = &to_discard.candidate.as_ref().unwrap().references[0].relative_ref;
    assert!(fixture.package.join(reference).is_file());
    let discarded = fixture
        .store
        .discard(&fixture.credential, 17, "item-a", "b")
        .unwrap();
    assert!(discarded.candidate.is_none() && discarded.published);
    assert!(fixture.package.join(reference).is_file());
    assert!(
        fixture
            .store
            .refresh(&fixture.credential, 17, "item-a")
            .unwrap()
            .references
            .is_empty()
    );
    assert!(
        fixture
            .receive("item-a", "b", json!({"values":{}}))
            .unwrap()
            .candidate
            .is_none()
    );

    fixture
        .receive("item-a", "c", json!({"values":{}}))
        .unwrap();
    let mut archive = read_package(&fixture.credential).unwrap();
    archive.credential.credential_revision = 2;
    archive.manifest.credential_revision = 2;
    replace_package(&fixture.credential, &archive).unwrap();
    assert!(fixture.load("item-a").candidate.as_ref().unwrap().stale);
    assert_eq!(
        fixture.approve("item-a", "c").unwrap_err(),
        ContentIndexError::CredentialChanged
    );
    assert_eq!(
        fixture
            .receive("item-b", "c2", json!({"values":{}}))
            .unwrap_err(),
        ContentIndexError::CredentialChanged
    );
}

#[test]
fn malformed_table_or_unknown_target_cannot_create_a_candidate() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture
            .store
            .receive(
                &fixture.credential,
                17,
                "item-a",
                1,
                "invalid",
                r#"{"values":[]}"#
            )
            .unwrap_err(),
        ContentIndexError::InvalidTable,
    );
    assert_eq!(
        fixture
            .receive(
                "item-a",
                "invalid-source",
                json!({"values":{},"sources":[{"text":13}]})
            )
            .unwrap_err(),
        ContentIndexError::InvalidTable,
    );
    assert_eq!(
        fixture
            .receive("missing", "mistarget", json!({"values":{}}))
            .unwrap_err(),
        ContentIndexError::ItemUnavailable
    );
    assert!(fixture.load("item-a").candidate.is_none());
    assert!(
        !fixture
            .package
            .join(RESOURCE_DATABASE_MANAGED_ROOT)
            .exists()
    );
    assert_eq!(
        fixture.open("item-a", "../elsewhere.txt").unwrap_err(),
        ContentIndexError::MaterialUnavailable
    );
}
