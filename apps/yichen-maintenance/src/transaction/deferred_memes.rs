use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::manifest::{A07_BUILD_ID, A07_MANIFEST_SHA256, DEFERRED_EMPTY_MEME_SCOPE, ProgramOnlyTransition, RELEASE_MANIFEST, ReleaseFile, lower_hex};
use crate::{MaintenanceResult, tree};

use super::BackupInventory;

const MAX_CATALOG_BYTES: u64 = 1024 * 1024;
const MAX_DATABASE_BYTES: u64 = yichen_sqlite_native::MAX_IMAGE_BYTES as u64;
const LEGACY_COLUMNS: &[(&str, &[&str])] = &[
    ("meta", &["singleton", "revision", "profile"]),
    ("categories", &["id", "name", "normalized_name", "enabled"]),
    ("tags", &["id", "name", "normalized_name", "enabled"]),
    ("items", &["id", "name", "category_id", "original_hash", "original_metadata", "small_hash", "small_metadata", "small_error", "enabled", "deleted"]),
    ("item_tags", &["item_id", "tag_id"]),
    ("selections", &["selection_key", "selector_json", "attachment_json", "tool_execution_id", "snapshot_request_id", "producer_run_id"]),
];
const LEGACY_INDEXES: &[&str] = &["item_category", "item_original", "item_tag_lookup", "selection_snapshot_request"];

fn invalid() -> String { "maintenance.empty_meme_inspection_invalid".into() }
fn changed() -> String { "maintenance.empty_meme_data_changed_since_inspection".into() }

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogEvidence {
    path: String,
    size_bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum LibraryEvidence {
    Absent { person_id: String, path: String },
    EmptyUnversioned {
        person_id: String, path: String, schema_version: u32,
        item_count: u64, item_tag_count: u64, size_bytes: u64, sha256: String,
    },
}

impl LibraryEvidence {
    fn identity(&self) -> (&str, &str) {
        match self {
            Self::Absent { person_id, path } | Self::EmptyUnversioned { person_id, path, .. } => (person_id, path),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeferredEmptyMemeEvidence {
    schema_version: u32,
    scope: String,
    source_build_id: String,
    source_schema_version: u32,
    target_schema_version: u32,
    identity_catalog: CatalogEvidence,
    libraries: Vec<LibraryEvidence>,
    supported: bool,
    block_reasons: Vec<String>,
}

fn person_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !matches!(value, "." | "..")
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

impl DeferredEmptyMemeEvidence {
    pub(super) fn from_value(value: &serde_json::Value) -> MaintenanceResult<Self> {
        let evidence: Self = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
        if evidence.schema_version != 1 || evidence.scope != DEFERRED_EMPTY_MEME_SCOPE
            || evidence.source_build_id != A07_BUILD_ID || evidence.source_schema_version != 0
            || evidence.target_schema_version != 1 || !evidence.supported || !evidence.block_reasons.is_empty()
            || evidence.identity_catalog.path != "identities/catalog.json"
            || evidence.identity_catalog.size_bytes == 0 || evidence.identity_catalog.size_bytes > MAX_CATALOG_BYTES
            || !lower_hex(&evidence.identity_catalog.sha256, 64) || evidence.libraries.len() > 1024 {
            return Err(invalid());
        }
        let people = evidence.libraries.iter().map(|library| library.identity().0).collect::<Vec<_>>();
        if people.windows(2).any(|pair| pair[0] >= pair[1])
            || people.iter().map(|person| person.to_ascii_lowercase()).collect::<BTreeSet<_>>().len() != people.len() {
            return Err(invalid());
        }
        for library in &evidence.libraries {
            let (person, path) = library.identity();
            if !person_id(person) || path != format!("sidecars/beichen/{person}/meme_library/catalog.sqlite3") {
                return Err(invalid());
            }
            if let LibraryEvidence::EmptyUnversioned { schema_version, item_count, item_tag_count, size_bytes, sha256, .. } = library {
                if *schema_version != 0 || *item_count != 0 || *item_tag_count != 0
                    || *size_bytes < 100 || *size_bytes > MAX_DATABASE_BYTES || !lower_hex(sha256, 64) {
                    return Err(invalid());
                }
            }
        }
        Ok(evidence)
    }

    pub(super) fn verify_backup(&self, data: &Path, inventory: &BackupInventory) -> MaintenanceResult<()> {
        if inventory.program.iter().find(|file| file.path == RELEASE_MANIFEST)
            .is_none_or(|file| file.sha256 != A07_MANIFEST_SHA256) { return Err(changed()); }
        let files = inventory.data.iter().map(|file| (file.path.as_str(), file)).collect::<BTreeMap<_, _>>();
        let catalog = read_bound_file(data, &self.identity_catalog.path, &files, self.identity_catalog.size_bytes,
            &self.identity_catalog.sha256, MAX_CATALOG_BYTES)?;
        let catalog: serde_json::Value = serde_json::from_slice(&catalog).map_err(|_| invalid())?;
        let entries = catalog.get("identities").and_then(serde_json::Value::as_array).ok_or_else(invalid)?;
        if entries.len() > 1024 { return Err(invalid()); }
        let mut people = BTreeSet::new();
        let mut aliases = BTreeSet::new();
        for entry in entries {
            let person = entry.get("person_id").and_then(serde_json::Value::as_str).ok_or_else(invalid)?;
            if !person_id(person) || !people.insert(person) || !aliases.insert(person.to_ascii_lowercase()) { return Err(invalid()); }
        }
        if people.iter().copied().collect::<Vec<_>>() != self.libraries.iter().map(|library| library.identity().0).collect::<Vec<_>>() {
            return Err(changed());
        }
        let prefixes = people.iter().map(|person| format!("sidecars/beichen/{person}/meme_library")).collect::<BTreeSet<_>>();
        for path in inventory.data.iter().map(|file| &file.path).chain(&inventory.data_directories) {
            let parts = path.split('/').collect::<Vec<_>>();
            let index = if parts[0].eq_ignore_ascii_case("meme_library") { Some(0) }
                else if parts.len() >= 3 && parts[0].eq_ignore_ascii_case("sidecars") && parts[1].eq_ignore_ascii_case("beichen") {
                    if parts[2].eq_ignore_ascii_case("meme_library") { Some(2) }
                    else if parts.get(3).is_some_and(|part| part.eq_ignore_ascii_case("meme_library")) { Some(3) }
                    else { None }
                } else { None };
            if let Some(index) = index {
                let prefix = path.split('/').take(index + 1).collect::<Vec<_>>().join("/");
                if !prefixes.contains(&prefix) { return Err("maintenance.meme_unknown_owner_library".into()); }
            }
        }
        for library in &self.libraries {
            let (_, path) = library.identity();
            if ["-wal", "-shm", "-journal"].iter().any(|suffix| files.contains_key(format!("{path}{suffix}").as_str())) {
                return Err("maintenance.meme_sqlite_recovery_required".into());
            }
            match library {
                LibraryEvidence::Absent { .. } => if files.contains_key(path) { return Err(changed()); },
                LibraryEvidence::EmptyUnversioned { size_bytes, sha256, .. } => {
                    let bytes = read_bound_file(data, path, &files, *size_bytes, sha256, MAX_DATABASE_BYTES)?;
                    verify_empty_database(&bytes)?;
                }
            }
        }
        Ok(())
    }
}

fn read_bound_file(root: &Path, path: &str, files: &BTreeMap<&str, &ReleaseFile>, size: u64,
    digest: &str, maximum: u64) -> MaintenanceResult<Vec<u8>> {
    let expected = files.get(path).ok_or_else(changed)?;
    if size == 0 || size > maximum || expected.size_bytes != size || expected.sha256 != digest { return Err(changed()); }
    let source = root.join(path);
    tree::safe_file(&source)?;
    if fs::metadata(&source).map_err(|_| changed())?.len() != size { return Err(changed()); }
    let mut bytes = Vec::new();
    fs::File::open(&source).map_err(|_| changed())?.take(maximum + 1)
        .read_to_end(&mut bytes).map_err(|_| changed())?;
    if bytes.len() as u64 != size || format!("{:x}", Sha256::digest(&bytes)) != digest { return Err(changed()); }
    Ok(bytes)
}

fn verify_empty_database(bytes: &[u8]) -> MaintenanceResult<()> {
    if bytes.len() < 100 || &bytes[..16] != b"SQLite format 3\0" || bytes[18..20] != [1, 1] { return Err(invalid()); }
    let database = yichen_sqlite_native::open_readonly_image(bytes, MAX_DATABASE_BYTES as usize).map_err(|_| invalid())?;
    database.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;").map_err(|_| invalid())?;
    let version: u32 = database.query_row("PRAGMA user_version", [], |row| row.get(0)).map_err(|_| invalid())?;
    if version != 0 { return Err("maintenance.meme_legacy_schema_required".into()); }
    let mut statement = database.prepare("SELECT name,type FROM sqlite_master WHERE name NOT GLOB 'sqlite_*'").map_err(|_| invalid())?;
    let objects = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|_| invalid())?.collect::<Result<Vec<_>, _>>().map_err(|_| invalid())?;
    let tables = objects.iter().filter(|(_, kind)| kind == "table").map(|(name, _)| name.as_str()).collect::<BTreeSet<_>>();
    if tables != LEGACY_COLUMNS.iter().map(|(name, _)| *name).collect::<BTreeSet<_>>()
        || objects.iter().any(|(name, kind)| !matches!(kind.as_str(), "table" | "index")
            || (kind == "index" && !LEGACY_INDEXES.contains(&name.as_str()))) { return Err(invalid()); }
    for (table, expected) in LEGACY_COLUMNS {
        let mut statement = database.prepare(&format!("PRAGMA table_info({table})")).map_err(|_| invalid())?;
        let columns = statement.query_map([], |row| row.get::<_, String>(1)).map_err(|_| invalid())?
            .collect::<Result<Vec<_>, _>>().map_err(|_| invalid())?;
        if columns.iter().map(String::as_str).collect::<Vec<_>>().as_slice() != *expected { return Err(invalid()); }
    }
    let items: u64 = database.query_row("SELECT count(*) FROM items", [], |row| row.get(0)).map_err(|_| invalid())?;
    let tags: u64 = database.query_row("SELECT count(*) FROM item_tags", [], |row| row.get(0)).map_err(|_| invalid())?;
    if items != 0 || tags != 0 { return Err("maintenance.meme_legacy_library_not_empty".into()); }
    let quick_check: String = database.query_row("PRAGMA quick_check(1)", [], |row| row.get(0)).map_err(|_| invalid())?;
    if quick_check != "ok" { return Err(invalid()); }
    Ok(())
}

pub(super) fn inspect_evidence(inspection: &serde_json::Value, transition: ProgramOnlyTransition) -> MaintenanceResult<Option<DeferredEmptyMemeEvidence>> {
    if transition != ProgramOnlyTransition::DeferredEmptyMemeInitialization { return Ok(None); }
    if inspection["schema_version"] != 1 || inspection["read_only"] != true || inspection["supported"] != true
        || !inspection["block_reasons"].as_array().is_some_and(Vec::is_empty) {
        return Err(invalid());
    }
    DeferredEmptyMemeEvidence::from_value(inspection.get("deferred_empty_meme_initialization").ok_or_else(invalid)?).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: &[u8] = include_bytes!("../../tests/fixtures/memes/empty.sqlite3");
    const NONEMPTY: &[u8] = include_bytes!("../../tests/fixtures/memes/nonempty.sqlite3");
    const ORPHAN_TAGS: &[u8] = include_bytes!("../../tests/fixtures/memes/orphan-tags.sqlite3");
    const FUTURE: &[u8] = include_bytes!("../../tests/fixtures/memes/future.sqlite3");
    const LOOKALIKE: &[u8] = include_bytes!("../../tests/fixtures/memes/lookalike.sqlite3");
    const DATABASE: &str = "sidecars/beichen/test_person/meme_library/catalog.sqlite3";

    struct Fixture { root: std::path::PathBuf, evidence: serde_json::Value }

    impl Fixture {
        fn new(bytes: Option<&[u8]>) -> Self {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(".deferred-memes-{}-{}", std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            fs::create_dir(&root).unwrap();
            fs::create_dir(root.join("identities")).unwrap();
            let catalog = serde_json::to_vec(&serde_json::json!({"identities":[{"person_id":"test_person"}]})).unwrap();
            fs::write(root.join("identities/catalog.json"), &catalog).unwrap();
            let library = if let Some(bytes) = bytes {
                let database = root.join(DATABASE);
                fs::create_dir_all(database.parent().unwrap()).unwrap();
                fs::write(database, bytes).unwrap();
                // Deliberately claimed zero counts: the independent reader must reject a forged nonempty image.
                serde_json::json!({"status":"empty_unversioned","person_id":"test_person","path":DATABASE,
                    "schema_version":0,"item_count":0,"item_tag_count":0,"size_bytes":bytes.len(),
                    "sha256":format!("{:x}",Sha256::digest(bytes))})
            } else { serde_json::json!({"status":"absent","person_id":"test_person","path":DATABASE}) };
            let evidence = serde_json::json!({"schema_version":1,"scope":DEFERRED_EMPTY_MEME_SCOPE,
                "source_build_id":A07_BUILD_ID,"source_schema_version":0,"target_schema_version":1,
                "identity_catalog":{"path":"identities/catalog.json","size_bytes":catalog.len(),
                    "sha256":format!("{:x}",Sha256::digest(&catalog))},"libraries":[library],"supported":true,"block_reasons":[]});
            Self { root, evidence }
        }

        fn inventory(&self) -> BackupInventory {
            BackupInventory {
                // This unit supplies the pinned manifest inventory entry, not executable provenance or a package upgrade.
                program: vec![ReleaseFile { path: RELEASE_MANIFEST.into(), size_bytes: 10_271_992, sha256: A07_MANIFEST_SHA256.into() }],
                program_directories: Vec::new(), data: super::super::hash_snapshot(&self.root, true).unwrap(),
                data_directories: tree::inventory(&self.root, true).unwrap().directories,
            }
        }

        fn verify(&self) -> MaintenanceResult<()> {
            DeferredEmptyMemeEvidence::from_value(&self.evidence)?.verify_backup(&self.root, &self.inventory())
        }

        fn report(&self) -> serde_json::Value {
            serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"block_reasons":[],
                "deferred_empty_meme_initialization":self.evidence})
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            assert!(self.root.starts_with(Path::new(env!("CARGO_MANIFEST_DIR"))));
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn empty_or_absent_libraries_are_verified_from_the_bound_backup_without_writes() {
        for bytes in [None, Some(EMPTY)] {
            let fixture = Fixture::new(bytes);
            let before = tree::inventory(&fixture.root, true).unwrap();
            let catalog = fs::read(fixture.root.join("identities/catalog.json")).unwrap();
            fixture.verify().unwrap();
            let after = tree::inventory(&fixture.root, true).unwrap();
            assert_eq!(before.files.iter().map(|file| (&file.path,file.size_bytes)).collect::<Vec<_>>(),
                after.files.iter().map(|file| (&file.path,file.size_bytes)).collect::<Vec<_>>());
            assert_eq!(before.directories, after.directories);
            assert_eq!(fs::read(fixture.root.join("identities/catalog.json")).unwrap(), catalog);
            if let Some(bytes) = bytes { assert_eq!(fs::read(fixture.root.join(DATABASE)).unwrap(), bytes); }
        }
    }

    #[test]
    fn forged_zero_counts_unknown_schema_and_lookalike_objects_are_independently_rejected() {
        for bytes in [NONEMPTY, ORPHAN_TAGS, FUTURE, LOOKALIKE] {
            let fixture = Fixture::new(Some(bytes));
            assert!(fixture.verify().is_err());
            assert_eq!(fs::read(fixture.root.join(DATABASE)).unwrap(), bytes);
        }
    }

    #[test]
    fn special_transition_requires_strict_evidence_but_same_contract_does_not() {
        let fixture = Fixture::new(Some(EMPTY));
        let generic = serde_json::json!({"schema_version":1,"read_only":true,"supported":true});
        assert!(inspect_evidence(&generic, ProgramOnlyTransition::DeferredEmptyMemeInitialization).is_err());
        assert!(inspect_evidence(&generic, ProgramOnlyTransition::SameContract).unwrap().is_none());
        assert!(inspect_evidence(&fixture.report(), ProgramOnlyTransition::DeferredEmptyMemeInitialization).unwrap().is_some());
        for (field, value) in [("item_count", serde_json::json!(1)), ("item_count", serde_json::json!("0")),
            ("item_count", serde_json::json!(false)), ("schema_version", serde_json::json!(1)),
            ("unexpected", serde_json::json!(0))] {
            let mut report = fixture.report();
            report["deferred_empty_meme_initialization"]["libraries"][0][field] = value;
            assert!(inspect_evidence(&report, ProgramOnlyTransition::DeferredEmptyMemeInitialization).is_err());
        }
    }

    #[test]
    fn a_new_database_or_changed_identity_catalog_cannot_reuse_the_earlier_inspection() {
        let fixture = Fixture::new(None);
        let database = fixture.root.join(DATABASE);
        fs::create_dir_all(database.parent().unwrap()).unwrap();
        fs::write(database, EMPTY).unwrap();
        assert_eq!(fixture.verify().unwrap_err(), changed());
        let fixture = Fixture::new(Some(EMPTY));
        fs::write(fixture.root.join("identities/catalog.json"), br#"{"identities":[]}"#).unwrap();
        assert_eq!(fixture.verify().unwrap_err(), changed());
    }

    #[test]
    fn changed_database_or_new_sqlite_sidecars_are_refused_before_activation() {
        let fixture = Fixture::new(Some(EMPTY));
        fs::write(fixture.root.join(DATABASE), NONEMPTY).unwrap();
        assert_eq!(fixture.verify().unwrap_err(), changed());
        for suffix in ["-wal", "-shm", "-journal"] {
            let fixture = Fixture::new(Some(EMPTY));
            fs::write(fixture.root.join(format!("{DATABASE}{suffix}")), b"").unwrap();
            assert_eq!(fixture.verify().unwrap_err(), "maintenance.meme_sqlite_recovery_required");
        }
    }

    #[test]
    fn unknown_beichen_library_is_rejected_but_unrelated_same_named_document_directories_are_preserved() {
        let fixture = Fixture::new(Some(EMPTY));
        let document = fixture.root.join("documents/meme_library/notes.txt");
        fs::create_dir_all(document.parent().unwrap()).unwrap();
        fs::write(&document, b"unrelated user document").unwrap();
        fixture.verify().unwrap();
        assert_eq!(fs::read(&document).unwrap(), b"unrelated user document");
        let orphan = fixture.root.join("sidecars/beichen/orphan/meme_library/catalog.sqlite3");
        fs::create_dir_all(orphan.parent().unwrap()).unwrap();
        fs::write(orphan, EMPTY).unwrap();
        assert_eq!(fixture.verify().unwrap_err(), "maintenance.meme_unknown_owner_library");
    }
}
