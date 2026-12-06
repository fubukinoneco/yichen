use super::*;
use std::path::Path;

const WORKSPACE: &str = "blank-qa-workspace";
const REQUEST: &str = "02100210-1111-4444-8888-000000000022";
const OTHER_REQUEST: &str = "02100210-1111-4444-8888-000000000023";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "yichen-blank-qa-{}",
            crate::ipc::random_hex(12).unwrap()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn owners(
        &self,
    ) -> (
        ComponentInstanceMetadataStore,
        DesktopComponentUserDataState,
    ) {
        (
            ComponentInstanceMetadataStore::new(self.0.clone()).unwrap(),
            DesktopComponentUserDataState::new(self.0.clone()).unwrap(),
        )
    }

    fn data(&self, person: &str, id: &str) -> PathBuf {
        self.0.join(person).join("component-user-data").join(id)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn blank_creation_does_not_adopt_an_unowned_nonempty_data_directory() {
    let fixture = Fixture::new();
    let (store, data) = fixture.owners();
    let person = "a".repeat(64);
    let id = id_for(&person, WORKSPACE, REQUEST).unwrap();
    let prior = fixture.data(&person, &id);
    fs::create_dir_all(&prior).unwrap();
    let marker = prior.join("prior-data.txt");
    fs::write(&marker, b"preserve previous component data").unwrap();

    let mut declarations = Declarations::read(&store, &person, WORKSPACE).unwrap();
    let error = declarations
        .create(
            &store,
            &data,
            &person,
            WORKSPACE,
            REQUEST,
            "Blank QA",
            |candidate, id| {
                assert_eq!(candidate.name(id).map(String::as_str), Some("Blank QA"));
                Ok(())
            },
        )
        .unwrap_err();
    assert_eq!(error, "component.blank_data_conflict");
    assert_eq!(
        fs::read(&marker).unwrap(),
        b"preserve previous component data"
    );
    assert!(
        Declarations::read(&store, &person, WORKSPACE)
            .unwrap()
            .name(&id)
            .is_none()
    );
}

#[test]
fn blank_cold_read_uses_committed_scope_and_not_staging() {
    let fixture = Fixture::new();
    let (store, data) = fixture.owners();
    let person = "a".repeat(64);
    let other_person = "b".repeat(64);
    let committed_id = id_for(&person, WORKSPACE, REQUEST).unwrap();
    let pending_id = id_for(&person, WORKSPACE, OTHER_REQUEST).unwrap();
    let root = fixture.data(&person, &committed_id);
    fs::create_dir_all(&root).unwrap();

    let records_dir = store.activation_directory(&person, true).unwrap().unwrap();
    let legacy = records_dir.join("prior-metadata.opaque");
    let stage = records_dir.join(".blank-0123456789abcdef0123456789abcdef.tmp");
    let pending = serde_json::to_vec(&Declarations {
        entries: BTreeMap::from([(pending_id.clone(), "Pending QA".into())]),
    })
    .unwrap();
    fs::write(&legacy, b"old component metadata").unwrap();
    fs::write(&stage, &pending).unwrap();

    let mut declarations = Declarations::read(&store, &person, WORKSPACE).unwrap();
    assert!(declarations.declarations().next().is_none());
    assert!(!records_dir.join(file_name(WORKSPACE)).exists());
    let receipt = declarations
        .create(
            &store,
            &data,
            &person,
            WORKSPACE,
            REQUEST,
            "Committed QA",
            |candidate, id| {
                assert_eq!(candidate.name(id).map(String::as_str), Some("Committed QA"));
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(receipt.component_id, committed_id);
    assert_eq!(
        Path::new(&receipt.data_path).canonicalize().unwrap(),
        root.canonicalize().unwrap()
    );
    let content = root.join("committed-data.txt");
    fs::write(&content, b"owned data after publication").unwrap();
    let declaration_file = records_dir.join(file_name(WORKSPACE));
    let committed = fs::read(&declaration_file).unwrap();
    drop((store, data, declarations));

    let (store, data) = fixture.owners();
    let mut cold = Declarations::read(&store, &person, WORKSPACE).unwrap();
    assert_eq!(
        cold.name(&committed_id).map(String::as_str),
        Some("Committed QA")
    );
    assert!(cold.name(&pending_id).is_none());
    assert!(
        Declarations::read(&store, &person, "different-workspace")
            .unwrap()
            .declarations()
            .next()
            .is_none()
    );
    assert!(
        Declarations::read(&store, &other_person, WORKSPACE)
            .unwrap()
            .declarations()
            .next()
            .is_none()
    );
    assert!(!fixture.0.join(&other_person).exists());
    let repeated = cold
        .create(
            &store,
            &data,
            &person,
            WORKSPACE,
            REQUEST,
            "Committed QA",
            |_, _| panic!("committed retry must not publish"),
        )
        .unwrap();
    assert_eq!(receipt.component_id, repeated.component_id);
    assert_eq!(receipt.data_path, repeated.data_path);
    assert_eq!(fs::read(&declaration_file).unwrap(), committed);
    assert_eq!(fs::read(&content).unwrap(), b"owned data after publication");
    assert_eq!(fs::read(&legacy).unwrap(), b"old component metadata");
    assert_eq!(fs::read(&stage).unwrap(), pending);
}
