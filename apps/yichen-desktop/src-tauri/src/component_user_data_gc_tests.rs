use super::*;

use serde::Deserialize;

#[derive(Deserialize)]
struct SharedFixture {
    fixture_version: u16,
    generated_by: String,
    files: Vec<FixtureFile>,
}
#[derive(Deserialize)]
struct FixtureFile {
    path: String,
    bytes: Vec<u8>,
}

struct Fixture {
    root: PathBuf,
    identities: PathBuf,
    component: PathBuf,
    store: PathBuf,
}
fn fixture_base() -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.validation/cu-gc");
    fs::create_dir_all(&base).unwrap();
    base.canonicalize().unwrap()
}
impl Fixture {
    fn new() -> Self {
        let fixture: SharedFixture = serde_json::from_str(include_str!(
            "../../../yichen-desktop-ui/tests/fixtures/user-data-document-v1-native-interop.json"
        ))
        .unwrap();
        assert_eq!(fixture.fixture_version, 1);
        assert!(
            fixture
                .generated_by
                .starts_with("createUserDataDocumentStore:")
        );
        let root = fixture_base().join(crate::ipc::random_hex(12).unwrap());
        let identities = root.join("identities");
        let component = identities
            .join("a".repeat(64))
            .join("component-user-data/yichen.research_reader");
        let store = component.join("document");
        fs::create_dir_all(store.join("chunks")).unwrap();
        for file in fixture.files {
            let segments = relative_segments(&file.path, false).unwrap();
            let path = segments.iter().fold(store.clone(), |mut path, segment| {
                path.push(segment);
                path
            });
            fs::write(path, file.bytes).unwrap();
        }
        Self {
            root,
            identities,
            component,
            store,
        }
    }
    fn unused(&self) -> (String, PathBuf) {
        let bytes = b"real old unreferenced component data";
        let digest = format!("{:x}", Sha256::digest(bytes));
        let relative = format!("document/chunks/{digest}.bin");
        let path = self.store.join("chunks").join(format!("{digest}.bin"));
        fs::write(&path, bytes).unwrap();
        (relative, path)
    }
    fn delete(&self, relative: &str) -> Result<ComponentUserDataMutationResult, &'static str> {
        delete_confirmed_chunk(&self.identities, &self.component, relative, |_| Ok(()))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let root = self.root.canonicalize().unwrap();
        let base = fixture_base();
        assert!(root.starts_with(&base) && root != base);
        fs::remove_dir_all(root).unwrap();
    }
}

fn signed_mutation(mut value: serde_json::Value) -> Vec<u8> {
    value.as_object_mut().unwrap().remove("checksum");
    let unsigned: UnsignedHead =
        serde_json::from_slice(&serde_json::to_vec(&value).unwrap()).unwrap();
    value["checksum"] = serde_json::json!(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&unsigned).unwrap())
    ));
    serde_json::to_vec(&value).unwrap()
}

#[test]
fn native_gc_reads_actual_typescript_heads_and_preserves_both_referenced_versions() {
    let fixture = Fixture::new();
    for slot in 0..2 {
        let bytes = fs::read(fixture.store.join(format!("head-{slot}.json"))).unwrap();
        let head = decode_head(&bytes).unwrap();
        assert_eq!(head.revision, slot + 1);
        let candidate = format!("document/chunks/{}.bin", head.chunks[0].sha256);
        assert!(matches!(fixture.delete(&candidate), Err(REFUSED)));
        assert!(
            fixture
                .store
                .join("chunks")
                .join(format!("{}.bin", head.chunks[0].sha256))
                .exists()
        );
    }
    let (relative, old) = fixture.unused();
    assert!(fixture.delete(&relative).unwrap().applied);
    assert!(!old.exists());
    assert!(
        !fixture.delete(&relative).unwrap().applied,
        "absence is not a new deletion effect"
    );
    assert!(fixture.store.join("head-0.json").exists());
    assert!(fixture.store.join("head-1.json").exists());
}

#[test]
fn production_single_step_head_replacement_leaves_real_readback_and_gc_unblocked() {
    let fixture = Fixture::new();
    let bytes = fs::read(fixture.store.join("head-1.json")).unwrap();
    let expected = format!("{:x}", Sha256::digest(b"DEF"));
    for _ in 0..3 {
        crate::component_user_data::atomic_replace_in_root(&fixture.store, "head-1.json", &bytes)
            .unwrap();
        let readback = read_verified_document(
            &fixture.identities,
            &fixture.component,
            "document",
            2,
            &expected,
        )
        .unwrap();
        assert_eq!(readback.bytes, b"DEF");
        assert!(!fs::read_dir(&fixture.store).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_str()
                .unwrap()
                .starts_with("__yichen_")
        }));
    }
    let (relative, old) = fixture.unused();
    assert!(fixture.delete(&relative).unwrap().applied);
    assert!(!old.exists());
}

#[test]
fn native_readback_reconstructs_the_actual_store_and_never_echoes_expected_claims() {
    let fixture = Fixture::new();
    let expected = format!("{:x}", Sha256::digest(b"DEF"));
    let actual = read_verified_document(
        &fixture.identities,
        &fixture.component,
        "document",
        2,
        &expected,
    )
    .unwrap();
    assert_eq!(actual.revision, 2);
    assert_eq!(actual.bytes, b"DEF");
    assert_eq!(actual.size_bytes, 3);
    assert_eq!(actual.body_sha256, expected);
    assert_eq!(actual.verified_chunk_sha256s, vec![expected.clone()]);
    assert_eq!(actual.head_slot, 1);
    assert_eq!(
        actual.head_sha256,
        format!(
            "{:x}",
            Sha256::digest(fs::read(fixture.store.join("head-1.json")).unwrap())
        )
    );
    assert_eq!(
        actual.head_pair_sha256[1].as_deref(),
        Some(actual.head_sha256.as_str())
    );
    assert!(
        read_verified_document(
            &fixture.identities,
            &fixture.component,
            "document",
            1,
            &expected
        )
        .is_err()
    );
    assert!(
        read_verified_document(
            &fixture.identities,
            &fixture.component,
            "document",
            2,
            &"0".repeat(64)
        )
        .is_err()
    );
    assert!(
        read_verified_document(
            &fixture.identities,
            &fixture.component,
            "../document",
            2,
            &expected
        )
        .is_err()
    );
}

#[test]
fn native_readback_refuses_missing_changed_and_unresolved_document_materials() {
    for case in ["missing", "changed", "pending"] {
        let fixture = Fixture::new();
        let expected = format!("{:x}", Sha256::digest(b"DEF"));
        let chunk = fixture.store.join("chunks").join(format!("{expected}.bin"));
        match case {
            "missing" => fs::remove_file(&chunk).unwrap(),
            "changed" => fs::write(&chunk, b"not the original bytes").unwrap(),
            "pending" => fs::write(
                fixture.store.join("__yichen_backup_unresolved.tmp"),
                b"pending",
            )
            .unwrap(),
            _ => unreachable!(),
        }
        assert!(
            read_verified_document(
                &fixture.identities,
                &fixture.component,
                "document",
                2,
                &expected
            )
            .is_err(),
            "{case}"
        );
    }
}

#[test]
fn native_head_observation_uses_only_the_selected_committed_head_and_complete_body() {
    let fixture = Fixture::new();
    let (unknown, old) = fixture.unused();
    let digest = format!("{:x}", Sha256::digest(b"ABC"));
    fs::write(fixture.store.join("head-1.json"), b"bad unrelated slot").unwrap();
    let head = read_verified_document_head(&fixture.identities, &fixture.component, "document", 0)
        .unwrap()
        .unwrap();
    assert_eq!(head.revision, 1);
    assert_eq!(head.size_bytes, 3);
    assert_eq!(head.body_sha256, digest);
    assert_eq!(head.verified_chunk_sha256s, vec![digest]);
    assert_eq!(head.head_slot, 0);
    assert_eq!(
        head.head_sha256,
        format!(
            "{:x}",
            Sha256::digest(fs::read(fixture.store.join("head-0.json")).unwrap())
        )
    );
    assert!(
        !head
            .verified_chunk_sha256s
            .iter()
            .any(|sha| unknown.ends_with(&format!("/{sha}.bin")))
    );
    assert!(old.exists());
    fs::remove_file(fixture.store.join("head-0.json")).unwrap();
    assert!(
        read_verified_document_head(&fixture.identities, &fixture.component, "document", 0)
            .unwrap()
            .is_none()
    );
    assert!(
        read_verified_document_head(&fixture.identities, &fixture.component, "not-created", 0)
            .unwrap()
            .is_none()
    );
    assert!(
        read_verified_document_head(&fixture.identities, &fixture.component, "document", 2)
            .is_err()
    );
}

#[test]
fn native_head_observation_never_promotes_bad_or_unresolved_material_to_provenance() {
    for case in [
        "missing-chunk",
        "changed-chunk",
        "wrong-body",
        "pending",
        "future",
    ] {
        let fixture = Fixture::new();
        let chunk = fixture
            .store
            .join("chunks")
            .join(format!("{:x}.bin", Sha256::digest(b"ABC")));
        match case {
            "missing-chunk" => fs::remove_file(chunk).unwrap(),
            "changed-chunk" => fs::write(chunk, b"not original").unwrap(),
            "pending" => fs::write(
                fixture.store.join("__yichen_write_pending.tmp"),
                b"uncertain",
            )
            .unwrap(),
            "wrong-body" | "future" => {
                let path = fixture.store.join("head-0.json");
                let mut value: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                if case == "wrong-body" {
                    value["sha256"] = serde_json::json!("0".repeat(64));
                } else {
                    value["version"] = serde_json::json!(2);
                }
                fs::write(path, signed_mutation(value)).unwrap();
            }
            _ => unreachable!(),
        }
        assert!(
            read_verified_document_head(&fixture.identities, &fixture.component, "document", 0)
                .is_err(),
            "{case}"
        );
    }
}

#[test]
fn gc_refuses_corrupt_future_duplicate_and_unconfirmed_heads_without_deleting_bytes() {
    for case in ["future", "checksum", "invalid", "duplicate", "no-heads"] {
        let fixture = Fixture::new();
        let (relative, old) = fixture.unused();
        let path = fixture.store.join("head-0.json");
        match case {
            "future" => {
                let mut head: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                head["version"] = serde_json::json!(2);
                fs::write(&path, signed_mutation(head)).unwrap();
            }
            "checksum" => {
                let mut head: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                head["checksum"] = serde_json::json!("0".repeat(64));
                fs::write(&path, serde_json::to_vec(&head).unwrap()).unwrap();
            }
            "invalid" => fs::write(&path, b"not JSON").unwrap(),
            "duplicate" => {
                let bytes = fs::read_to_string(&path).unwrap();
                fs::write(&path, bytes.replacen('{', "{\"version\":1,", 1)).unwrap();
            }
            "no-heads" => {
                fs::remove_file(&path).unwrap();
                fs::remove_file(fixture.store.join("head-1.json")).unwrap();
            }
            _ => unreachable!(),
        }
        assert!(matches!(fixture.delete(&relative), Err(REFUSED)), "{case}");
        assert_eq!(
            fs::read(&old).unwrap(),
            b"real old unreferenced component data"
        );
    }
}

#[test]
fn gc_refuses_unknown_temporary_responsibility_in_store_or_chunk_directory() {
    for (directory, name) in [
        ("", "__yichen_backup_previous.tmp"),
        ("chunks", "__yichen_write_pending.tmp"),
    ] {
        let fixture = Fixture::new();
        let (relative, old) = fixture.unused();
        let pending = fixture.store.join(directory).join(name);
        fs::write(&pending, b"unresolved original bytes").unwrap();
        assert!(matches!(fixture.delete(&relative), Err(REFUSED)));
        assert!(old.exists());
        assert_eq!(fs::read(pending).unwrap(), b"unresolved original bytes");
    }
}

#[test]
fn gc_refuses_hash_mismatch_arbitrary_names_directories_and_traversal() {
    let fixture = Fixture::new();
    let (relative, old) = fixture.unused();
    fs::write(&old, b"different unknown bytes").unwrap();
    assert!(matches!(fixture.delete(&relative), Err(REFUSED)));
    for path in [
        "",
        "document",
        "document/chunks",
        "document/head-0.json",
        "document/chunks/unknown.bin",
        "../document/chunks/file.bin",
        "/document/chunks/file.bin",
    ] {
        assert!(matches!(fixture.delete(path), Err(REFUSED)), "{path}");
    }
    assert_eq!(fs::read(&old).unwrap(), b"different unknown bytes");
    assert!(reject_existing_reparse_chain(&fixture.identities, &old).is_ok());
    assert!(
        reject_existing_reparse_chain(
            &fixture.identities,
            &fixture.store.join("not-created/chunk.bin")
        )
        .is_ok()
    );
    assert!(
        reject_existing_reparse_chain(&fixture.identities, &old.join("file-cannot-be-an-ancestor"))
            .is_err()
    );
    assert!(reject_existing_reparse_chain(&fixture.identities, &fixture.root).is_err());
}

#[test]
fn gc_rechecks_head_and_candidate_facts_at_the_actual_effect_boundary() {
    let fixture = Fixture::new();
    let (relative, old) = fixture.unused();
    let result = delete_confirmed_chunk(&fixture.identities, &fixture.component, &relative, |_| {
        fs::write(
            fixture.store.join("head-0.json"),
            b"changed after preparation",
        )
        .unwrap();
        Ok(())
    });
    assert!(matches!(result, Err(REFUSED)));
    assert!(old.exists());

    let fixture = Fixture::new();
    let (relative, old) = fixture.unused();
    let result = delete_confirmed_chunk(&fixture.identities, &fixture.component, &relative, |_| {
        Err::<(), _>("synthetic.owner_changed")
    });
    assert!(matches!(result, Err("synthetic.owner_changed")));
    assert!(old.exists());

    let expected_pair: [Option<String>; 2] = std::array::from_fn(|slot| {
        Some(format!(
            "{:x}",
            Sha256::digest(fs::read(fixture.store.join(format!("head-{slot}.json"))).unwrap())
        ))
    });
    let result =
        delete_confirmed_chunk(&fixture.identities, &fixture.component, &relative, |pair| {
            assert_eq!(
                pair, &expected_pair,
                "the effect guard receives actual raw head digests"
            );
            Err::<(), _>("synthetic.stale_confirmed_head_pair")
        });
    assert!(matches!(result, Err("synthetic.stale_confirmed_head_pair")));
    assert!(old.exists());
}

#[test]
fn gc_budgets_head_bytes_and_typed_tree_before_allowing_a_deletion() {
    let fixture = Fixture::new();
    let (relative, old) = fixture.unused();
    fs::write(
        fixture.store.join("head-0.json"),
        vec![b' '; HEAD_BYTES + 1],
    )
    .unwrap();
    assert!(matches!(fixture.delete(&relative), Err(REFUSED)));
    assert!(old.exists());
    assert!(decode_head(format!("{}0{}", "[".repeat(40), "]".repeat(40)).as_bytes()).is_err());
}

#[cfg(windows)]
#[test]
fn gc_rejects_a_real_junction_without_reading_or_deleting_its_target() {
    use std::os::windows::process::CommandExt;
    let fixture = Fixture::new();
    let (relative, old) = fixture.unused();
    let chunks = fixture.store.join("chunks");
    let unrelated = fixture.root.join("unrelated-chunks");
    fs::rename(&chunks, &unrelated).unwrap();
    let output = std::process::Command::new("cmd.exe")
        .args(["/c", "mklink", "/J"])
        .arg(chunks.components().collect::<PathBuf>())
        .arg(unrelated.components().collect::<PathBuf>())
        .creation_flags(0x0800_0000)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let deleted = fixture.delete(&relative);
    let guarded =
        reject_existing_reparse_chain(&fixture.identities, &fixture.component.join(&relative));
    let readback = read_verified_document(
        &fixture.identities,
        &fixture.component,
        "document",
        2,
        &format!("{:x}", Sha256::digest(b"DEF")),
    );
    fs::remove_dir(&chunks).unwrap();
    assert!(matches!(deleted, Err(REFUSED)));
    assert!(matches!(guarded, Err("component.user_data_path_unsafe")));
    assert!(matches!(readback, Err(REFUSED)));
    assert_eq!(
        fs::read(unrelated.join(old.file_name().unwrap())).unwrap(),
        b"real old unreferenced component data"
    );
}
