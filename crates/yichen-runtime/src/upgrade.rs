use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const RELEASE_MANIFEST_SCHEMA: u32 = 1;
const RELEASE_MANIFEST_FILE: &str = "release-manifest.json";
const DATA_ROOT_DESCRIPTOR_SCHEMA: u32 = 1;
const DATA_ROOT_DESCRIPTOR_FILE: &str = "data-root.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFileEntry {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleSchemaSupport {
    pub module: String,
    pub minimum_readable: u32,
    pub maximum_readable: u32,
    pub target_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub schema_version: u32,
    pub product: String,
    pub application_version: String,
    pub platform: String,
    pub postgres_major_version: u32,
    pub files: Vec<ReleaseFileEntry>,
    pub module_schemas: Vec<ModuleSchemaSupport>,
}

impl ReleaseManifest {
    pub fn validate(&self) -> Result<(), UpgradeBlockReason> {
        if self.schema_version != RELEASE_MANIFEST_SCHEMA
            || self.product != "yichen"
            || Version::parse(&self.application_version).is_err()
            || self.platform != "windows-x86_64"
            || self.postgres_major_version == 0
            || self.files.is_empty()
            || self.module_schemas.is_empty()
        {
            return Err(UpgradeBlockReason::InvalidReleaseManifest);
        }

        let mut file_paths = BTreeSet::new();
        for file in &self.files {
            if !valid_release_relative_path(&file.path)
                || !is_lower_hex(&file.sha256, 64)
                || !file_paths.insert(file.path.as_str())
            {
                return Err(UpgradeBlockReason::InvalidReleaseManifest);
            }
        }
        if !file_paths.contains("yichen.exe") {
            return Err(UpgradeBlockReason::InvalidReleaseManifest);
        }

        let mut modules = BTreeSet::new();
        for support in &self.module_schemas {
            let valid = valid_namespace(&support.module)
                && support.minimum_readable <= support.maximum_readable
                && support.target_version >= support.minimum_readable
                && support.target_version <= support.maximum_readable
                && modules.insert(support.module.as_str());
            if !valid {
                return Err(UpgradeBlockReason::InvalidReleaseManifest);
            }
        }
        Ok(())
    }

    pub fn verify_files(&self, program_root: &Path) -> Result<(), UpgradeBlockReason> {
        self.validate()?;
        let root = program_root
            .canonicalize()
            .map_err(|_| UpgradeBlockReason::ReleaseFilesInvalid)?;
        for entry in &self.files {
            let path = root
                .join(entry.path.replace('/', std::path::MAIN_SEPARATOR_STR))
                .canonicalize()
                .map_err(|_| UpgradeBlockReason::ReleaseFilesInvalid)?;
            let metadata = path
                .metadata()
                .map_err(|_| UpgradeBlockReason::ReleaseFilesInvalid)?;
            if !path.starts_with(&root)
                || !metadata.is_file()
                || metadata.len() != entry.size_bytes
                || sha256_file(&path).map_err(|_| UpgradeBlockReason::ReleaseFilesInvalid)?
                    != entry.sha256
            {
                return Err(UpgradeBlockReason::ReleaseFilesInvalid);
            }
        }
        Ok(())
    }

    pub fn write_atomic(&self, program_root: &Path) -> Result<(), UpgradeBlockReason> {
        self.validate()?;
        let root = canonical_program_root(program_root)?;
        write_json_atomic(
            &root,
            RELEASE_MANIFEST_FILE,
            self,
            UpgradeBlockReason::InvalidReleaseManifest,
        )
    }

    pub fn read(program_root: &Path) -> Result<Self, UpgradeBlockReason> {
        let root = canonical_program_root(program_root)?;
        let file = File::open(root.join(RELEASE_MANIFEST_FILE))
            .map_err(|_| UpgradeBlockReason::InvalidReleaseManifest)?;
        let manifest: Self = serde_json::from_reader(file)
            .map_err(|_| UpgradeBlockReason::InvalidReleaseManifest)?;
        manifest.validate()?;
        Ok(manifest)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DataRootLocationDescriptor {
    Portable { relative_path: String },
    External { absolute_path: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataRootDescriptor {
    pub schema_version: u32,
    pub installation_id: String,
    pub created_by_version: String,
    pub postgres_major_version: u32,
    pub location: DataRootLocationDescriptor,
}

impl DataRootDescriptor {
    pub fn portable(
        installation_id: impl Into<String>,
        created_by_version: impl Into<String>,
        postgres_major_version: u32,
    ) -> Result<Self, UpgradeBlockReason> {
        let descriptor = Self {
            schema_version: DATA_ROOT_DESCRIPTOR_SCHEMA,
            installation_id: installation_id.into(),
            created_by_version: created_by_version.into(),
            postgres_major_version,
            location: DataRootLocationDescriptor::Portable {
                relative_path: "data".to_owned(),
            },
        };
        descriptor.validate()?;
        Ok(descriptor)
    }

    pub fn external(
        installation_id: impl Into<String>,
        created_by_version: impl Into<String>,
        postgres_major_version: u32,
        absolute_path: PathBuf,
    ) -> Result<Self, UpgradeBlockReason> {
        let descriptor = Self {
            schema_version: DATA_ROOT_DESCRIPTOR_SCHEMA,
            installation_id: installation_id.into(),
            created_by_version: created_by_version.into(),
            postgres_major_version,
            location: DataRootLocationDescriptor::External { absolute_path },
        };
        descriptor.validate()?;
        Ok(descriptor)
    }

    pub fn validate(&self) -> Result<(), UpgradeBlockReason> {
        let location_valid = match &self.location {
            DataRootLocationDescriptor::Portable { relative_path } => relative_path == "data",
            DataRootLocationDescriptor::External { absolute_path } => {
                absolute_path.is_absolute()
                    && !absolute_path
                        .components()
                        .any(|component| component == Component::ParentDir)
            }
        };
        if self.schema_version != DATA_ROOT_DESCRIPTOR_SCHEMA
            || !is_lower_hex(&self.installation_id, 32)
            || Version::parse(&self.created_by_version).is_err()
            || self.postgres_major_version == 0
            || !location_valid
        {
            return Err(UpgradeBlockReason::InvalidDataRootDescriptor);
        }
        Ok(())
    }

    pub fn resolve_data_root(&self, program_root: &Path) -> Result<PathBuf, UpgradeBlockReason> {
        self.validate()?;
        let program_root = canonical_program_root(program_root)?;
        let path = match &self.location {
            DataRootLocationDescriptor::Portable { relative_path } => {
                program_root.join(relative_path)
            }
            DataRootLocationDescriptor::External { absolute_path } => absolute_path.clone(),
        };
        path.canonicalize()
            .map_err(|_| UpgradeBlockReason::DataRootUnavailable)
    }

    pub fn write_atomic(&self, program_root: &Path) -> Result<(), UpgradeBlockReason> {
        self.validate()?;
        let program_root = canonical_program_root(program_root)?;
        write_json_atomic(
            &program_root,
            DATA_ROOT_DESCRIPTOR_FILE,
            self,
            UpgradeBlockReason::DataRootDescriptorWriteFailed,
        )
    }

    pub fn read(program_root: &Path) -> Result<Self, UpgradeBlockReason> {
        let program_root = canonical_program_root(program_root)?;
        let file = File::open(program_root.join(DATA_ROOT_DESCRIPTOR_FILE))
            .map_err(|_| UpgradeBlockReason::InvalidDataRootDescriptor)?;
        let descriptor: Self = serde_json::from_reader(file)
            .map_err(|_| UpgradeBlockReason::InvalidDataRootDescriptor)?;
        descriptor.validate()?;
        Ok(descriptor)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleSchemaState {
    pub database_scope: String,
    pub module: String,
    pub current_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleMigrationStep {
    pub database_scope: String,
    pub module: String,
    pub from_version: u32,
    pub to_version: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradeMode {
    ParallelDirectory,
    ControlledOverlay,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpgradePlan {
    pub plan_id: String,
    pub mode: UpgradeMode,
    pub from_version: String,
    pub to_version: String,
    pub replace_files: Vec<String>,
    pub remove_files: Vec<String>,
    pub module_migrations: Vec<ModuleMigrationStep>,
    pub required_backup_scopes: Vec<String>,
    pub requires_backup: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpgradeAssessment {
    Ready(UpgradePlan),
    BackupRequired(UpgradePlan),
    Blocked(Vec<UpgradeBlockReason>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum UpgradeBlockReason {
    InvalidReleaseManifest,
    ReleaseFilesInvalid,
    InvalidDataRootDescriptor,
    DataRootUnavailable,
    DataRootDescriptorWriteFailed,
    ApplicationDowngrade,
    PostgresMajorMismatch,
    MissingModuleSchemaSupport,
    InvalidSchemaState,
    SchemaTooOld,
    SchemaTooNew,
    SchemaDowngradeRequired,
    BackupEvidenceInvalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupEvidence {
    pub plan_id: String,
    pub backups: Vec<BackupScopeEvidence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupScopeEvidence {
    pub database_scope: String,
    pub backup_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpgradeWriteAuthorization {
    plan_id: String,
}

impl UpgradeWriteAuthorization {
    #[must_use]
    pub fn plan_id(&self) -> &str {
        &self.plan_id
    }
}

impl UpgradePlan {
    pub fn assess(
        current: &ReleaseManifest,
        next: &ReleaseManifest,
        descriptor: &DataRootDescriptor,
        schema_states: &[ModuleSchemaState],
        mode: UpgradeMode,
    ) -> UpgradeAssessment {
        let mut blocked = BTreeSet::new();
        if let Err(reason) = current.validate() {
            blocked.insert(reason);
        }
        if let Err(reason) = next.validate() {
            blocked.insert(reason);
        }
        if let Err(reason) = descriptor.validate() {
            blocked.insert(reason);
        }
        let current_version = Version::parse(&current.application_version);
        let next_version = Version::parse(&next.application_version);
        if matches!((&current_version, &next_version), (Ok(current), Ok(next)) if next < current) {
            blocked.insert(UpgradeBlockReason::ApplicationDowngrade);
        }
        if current.postgres_major_version != next.postgres_major_version
            || descriptor.postgres_major_version != next.postgres_major_version
        {
            blocked.insert(UpgradeBlockReason::PostgresMajorMismatch);
        }

        let support: BTreeMap<&str, &ModuleSchemaSupport> = next
            .module_schemas
            .iter()
            .map(|item| (item.module.as_str(), item))
            .collect();
        let mut migrations = Vec::new();
        let mut seen_states = BTreeSet::new();
        for state in schema_states {
            if !valid_database_scope(&state.database_scope)
                || !valid_namespace(&state.module)
                || !seen_states.insert((state.database_scope.as_str(), state.module.as_str()))
            {
                blocked.insert(UpgradeBlockReason::InvalidSchemaState);
                continue;
            }
            let Some(module_support) = support.get(state.module.as_str()) else {
                blocked.insert(UpgradeBlockReason::MissingModuleSchemaSupport);
                continue;
            };
            if state.current_version < module_support.minimum_readable {
                blocked.insert(UpgradeBlockReason::SchemaTooOld);
            } else if state.current_version > module_support.maximum_readable {
                blocked.insert(UpgradeBlockReason::SchemaTooNew);
            } else if state.current_version > module_support.target_version {
                blocked.insert(UpgradeBlockReason::SchemaDowngradeRequired);
            } else if state.current_version < module_support.target_version {
                migrations.push(ModuleMigrationStep {
                    database_scope: state.database_scope.clone(),
                    module: state.module.clone(),
                    from_version: state.current_version,
                    to_version: module_support.target_version,
                });
            }
        }
        migrations.sort_by(|left, right| {
            (&left.database_scope, &left.module).cmp(&(&right.database_scope, &right.module))
        });
        if !blocked.is_empty() {
            return UpgradeAssessment::Blocked(blocked.into_iter().collect());
        }

        let next_paths: BTreeSet<&str> = next.files.iter().map(|file| file.path.as_str()).collect();
        let replace_files = next_paths.iter().map(|path| (*path).to_owned()).collect();
        let remove_files = if mode == UpgradeMode::ControlledOverlay {
            current
                .files
                .iter()
                .filter(|file| !next_paths.contains(file.path.as_str()))
                .map(|file| file.path.clone())
                .collect()
        } else {
            Vec::new()
        };
        let plan_id = plan_id(
            &current.application_version,
            &next.application_version,
            mode,
            &migrations,
            &next.files,
        );
        let required_backup_scopes: Vec<String> = migrations
            .iter()
            .map(|migration| migration.database_scope.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let plan = Self {
            plan_id,
            mode,
            from_version: current.application_version.clone(),
            to_version: next.application_version.clone(),
            replace_files,
            remove_files,
            requires_backup: !migrations.is_empty(),
            module_migrations: migrations,
            required_backup_scopes,
        };
        if plan.requires_backup {
            UpgradeAssessment::BackupRequired(plan)
        } else {
            UpgradeAssessment::Ready(plan)
        }
    }

    pub fn authorize_write(
        &self,
        evidence: Option<&BackupEvidence>,
    ) -> Result<UpgradeWriteAuthorization, UpgradeBlockReason> {
        if self.requires_backup {
            let Some(evidence) = evidence else {
                return Err(UpgradeBlockReason::BackupEvidenceInvalid);
            };
            let verified_scopes: BTreeSet<&str> = evidence
                .backups
                .iter()
                .filter(|backup| {
                    valid_database_scope(&backup.database_scope)
                        && is_lower_hex(&backup.backup_id, 32)
                })
                .map(|backup| backup.database_scope.as_str())
                .collect();
            if evidence.plan_id != self.plan_id
                || evidence.backups.len() != verified_scopes.len()
                || self
                    .required_backup_scopes
                    .iter()
                    .any(|scope| !verified_scopes.contains(scope.as_str()))
            {
                return Err(UpgradeBlockReason::BackupEvidenceInvalid);
            }
        }
        Ok(UpgradeWriteAuthorization {
            plan_id: self.plan_id.clone(),
        })
    }
}

fn valid_release_relative_path(value: &str) -> bool {
    if value.is_empty() || value.contains('\\') || value.contains("//") || value.ends_with('/') {
        return false;
    }
    let path = Path::new(value);
    if path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return false;
    }
    let segments: Vec<&str> = value.split('/').collect();
    let first = segments.first().copied().unwrap_or_default();
    !matches!(first, "data" | "var" | "runtime_state")
        && value != DATA_ROOT_DESCRIPTOR_FILE
        && segments.into_iter().all(valid_windows_segment)
}

fn valid_windows_segment(segment: &str) -> bool {
    if segment.is_empty()
        || segment.ends_with(['.', ' '])
        || !segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return false;
    }
    let stem = segment
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

fn valid_namespace(value: &str) -> bool {
    value.contains('.')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.')
        && value.split('.').all(|segment| !segment.is_empty())
}

fn valid_database_scope(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        && !value.bytes().any(|byte| byte.is_ascii_uppercase())
}

fn plan_id(
    from: &str,
    to: &str,
    mode: UpgradeMode,
    migrations: &[ModuleMigrationStep],
    files: &[ReleaseFileEntry],
) -> String {
    let mut digest = Sha256::new();
    digest.update(from.as_bytes());
    digest.update([0]);
    digest.update(to.as_bytes());
    digest.update([match mode {
        UpgradeMode::ParallelDirectory => 0,
        UpgradeMode::ControlledOverlay => 1,
    }]);
    for migration in migrations {
        digest.update(migration.database_scope.as_bytes());
        digest.update(migration.module.as_bytes());
        digest.update(migration.from_version.to_le_bytes());
        digest.update(migration.to_version.to_le_bytes());
    }
    let mut files: Vec<&ReleaseFileEntry> = files.iter().collect();
    files.sort_by(|left, right| left.path.cmp(&right.path));
    for file in files {
        digest.update(file.path.as_bytes());
        digest.update(file.sha256.as_bytes());
    }
    format!("{:x}", digest.finalize())
}

fn canonical_program_root(program_root: &Path) -> Result<PathBuf, UpgradeBlockReason> {
    if !program_root.is_absolute()
        || program_root
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(UpgradeBlockReason::InvalidDataRootDescriptor);
    }
    let root = program_root
        .canonicalize()
        .map_err(|_| UpgradeBlockReason::InvalidDataRootDescriptor)?;
    if root.is_dir() {
        Ok(root)
    } else {
        Err(UpgradeBlockReason::InvalidDataRootDescriptor)
    }
}

fn write_json_atomic<T: Serialize>(
    root: &Path,
    file_name: &str,
    value: &T,
    error: UpgradeBlockReason,
) -> Result<(), UpgradeBlockReason> {
    let destination = root.join(file_name);
    let staging_path = root.join(format!("{file_name}.tmp"));
    let previous_path = root.join(format!("{file_name}.previous"));
    if staging_path.exists() || previous_path.exists() {
        return Err(error);
    }
    let mut staging = File::create(&staging_path).map_err(|_| error)?;
    let write_result = serde_json::to_writer_pretty(&mut staging, value)
        .map_err(|_| error)
        .and_then(|()| {
            staging
                .write_all(b"\n")
                .and_then(|()| staging.sync_all())
                .map_err(|_| error)
        });
    drop(staging);
    if let Err(write_error) = write_result {
        let _ = fs::remove_file(&staging_path);
        return Err(write_error);
    }
    let had_previous = destination.exists();
    if had_previous && fs::rename(&destination, &previous_path).is_err() {
        let _ = fs::remove_file(&staging_path);
        return Err(error);
    }
    if fs::rename(&staging_path, &destination).is_err() {
        if had_previous {
            let _ = fs::rename(&previous_path, &destination);
        }
        let _ = fs::remove_file(&staging_path);
        return Err(error);
    }
    if had_previous {
        fs::remove_file(&previous_path).map_err(|_| error)?;
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, std::io::Error> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-upgrade-test-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create upgrade test directory");
            Self(path.canonicalize().expect("canonical test directory"))
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove upgrade test directory");
        }
    }

    fn manifest(version: &str, postgres_major: u32, target_schema: u32) -> ReleaseManifest {
        ReleaseManifest {
            schema_version: 1,
            product: "yichen".to_owned(),
            application_version: version.to_owned(),
            platform: "windows-x86_64".to_owned(),
            postgres_major_version: postgres_major,
            files: vec![ReleaseFileEntry {
                path: "yichen.exe".to_owned(),
                size_bytes: 1,
                sha256: "a".repeat(64),
            }],
            module_schemas: vec![ModuleSchemaSupport {
                module: "example.notes".to_owned(),
                minimum_readable: 1,
                maximum_readable: target_schema,
                target_version: target_schema,
            }],
        }
    }

    fn descriptor() -> DataRootDescriptor {
        DataRootDescriptor::portable("a".repeat(32), "0.1.0", 17).expect("descriptor")
    }

    #[test]
    fn release_manifest_rejects_data_and_descriptor_files() {
        for path in ["data/private.db", "../yichen.exe", "data-root.json"] {
            let mut release = manifest("0.1.0", 17, 1);
            release.files[0].path = path.to_owned();
            assert_eq!(
                release.validate(),
                Err(UpgradeBlockReason::InvalidReleaseManifest)
            );
        }
    }

    #[test]
    fn release_manifest_requires_a_schema_matrix() {
        let mut release = manifest("0.1.0", 17, 1);
        release.module_schemas.clear();
        assert_eq!(
            release.validate(),
            Err(UpgradeBlockReason::InvalidReleaseManifest)
        );
    }

    #[test]
    fn postgres_major_change_blocks_normal_upgrade() {
        let assessment = UpgradePlan::assess(
            &manifest("0.1.0", 17, 1),
            &manifest("0.2.0", 18, 1),
            &descriptor(),
            &[ModuleSchemaState {
                database_scope: "workspace_a".to_owned(),
                module: "example.notes".to_owned(),
                current_version: 1,
            }],
            UpgradeMode::ParallelDirectory,
        );
        assert!(matches!(
            assessment,
            UpgradeAssessment::Blocked(reasons)
                if reasons.contains(&UpgradeBlockReason::PostgresMajorMismatch)
        ));
    }

    #[test]
    fn schema_migration_requires_matching_backup_evidence() {
        let assessment = UpgradePlan::assess(
            &manifest("0.1.0", 17, 1),
            &manifest("0.2.0", 17, 2),
            &descriptor(),
            &[ModuleSchemaState {
                database_scope: "workspace_a".to_owned(),
                module: "example.notes".to_owned(),
                current_version: 1,
            }],
            UpgradeMode::ParallelDirectory,
        );
        let UpgradeAssessment::BackupRequired(plan) = assessment else {
            panic!("migration must require backup");
        };
        assert_eq!(
            plan.authorize_write(None),
            Err(UpgradeBlockReason::BackupEvidenceInvalid)
        );
        let wrong = BackupEvidence {
            plan_id: "wrong".to_owned(),
            backups: vec![BackupScopeEvidence {
                database_scope: "workspace_a".to_owned(),
                backup_id: "b".repeat(32),
            }],
        };
        assert_eq!(
            plan.authorize_write(Some(&wrong)),
            Err(UpgradeBlockReason::BackupEvidenceInvalid)
        );
        let evidence = BackupEvidence {
            plan_id: plan.plan_id.clone(),
            backups: vec![BackupScopeEvidence {
                database_scope: "workspace_a".to_owned(),
                backup_id: "b".repeat(32),
            }],
        };
        assert_eq!(
            plan.authorize_write(Some(&evidence))
                .expect("authorization")
                .plan_id(),
            plan.plan_id
        );
    }

    #[test]
    fn overlay_only_removes_files_managed_by_old_manifest() {
        let mut current = manifest("0.1.0", 17, 1);
        current.files.push(ReleaseFileEntry {
            path: "runtime/old-sidecar.exe".to_owned(),
            size_bytes: 1,
            sha256: "b".repeat(64),
        });
        let next = manifest("0.2.0", 17, 1);
        let UpgradeAssessment::Ready(plan) = UpgradePlan::assess(
            &current,
            &next,
            &descriptor(),
            &[ModuleSchemaState {
                database_scope: "workspace_a".to_owned(),
                module: "example.notes".to_owned(),
                current_version: 1,
            }],
            UpgradeMode::ControlledOverlay,
        ) else {
            panic!("compatible overlay must be ready");
        };
        assert_eq!(plan.remove_files, ["runtime/old-sidecar.exe"]);
        assert!(
            !plan
                .remove_files
                .iter()
                .any(|path| path.starts_with("data/"))
        );
    }

    #[test]
    fn every_migrating_database_scope_requires_its_own_backup() {
        let states = [
            ModuleSchemaState {
                database_scope: "workspace_a".to_owned(),
                module: "example.notes".to_owned(),
                current_version: 1,
            },
            ModuleSchemaState {
                database_scope: "workspace_b".to_owned(),
                module: "example.notes".to_owned(),
                current_version: 1,
            },
        ];
        let UpgradeAssessment::BackupRequired(plan) = UpgradePlan::assess(
            &manifest("0.1.0", 17, 1),
            &manifest("0.2.0", 17, 2),
            &descriptor(),
            &states,
            UpgradeMode::ParallelDirectory,
        ) else {
            panic!("two databases must require backups");
        };
        let partial = BackupEvidence {
            plan_id: plan.plan_id.clone(),
            backups: vec![BackupScopeEvidence {
                database_scope: "workspace_a".to_owned(),
                backup_id: "c".repeat(32),
            }],
        };
        assert_eq!(
            plan.authorize_write(Some(&partial)),
            Err(UpgradeBlockReason::BackupEvidenceInvalid)
        );
        let complete = BackupEvidence {
            plan_id: plan.plan_id.clone(),
            backups: vec![
                BackupScopeEvidence {
                    database_scope: "workspace_a".to_owned(),
                    backup_id: "c".repeat(32),
                },
                BackupScopeEvidence {
                    database_scope: "workspace_b".to_owned(),
                    backup_id: "d".repeat(32),
                },
            ],
        };
        assert!(plan.authorize_write(Some(&complete)).is_ok());
    }

    #[test]
    fn descriptor_round_trip_and_release_hash_verification_are_real() {
        let fixture = TestDirectory::new();
        let data = fixture.0.join("data");
        fs::create_dir(&data).expect("create data root");
        fs::write(fixture.0.join("yichen.exe"), b"x").expect("write release fixture");
        let mut release = manifest("0.1.0", 17, 1);
        release.files[0].sha256 =
            sha256_file(&fixture.0.join("yichen.exe")).expect("hash release fixture");
        release
            .verify_files(&fixture.0)
            .expect("verify release files");
        release
            .write_atomic(&fixture.0)
            .expect("write release manifest");
        assert_eq!(
            ReleaseManifest::read(&fixture.0).expect("read release manifest"),
            release
        );

        let descriptor = descriptor();
        descriptor
            .write_atomic(&fixture.0)
            .expect("write descriptor");
        let loaded = DataRootDescriptor::read(&fixture.0).expect("read descriptor");
        assert_eq!(loaded, descriptor);
        assert_eq!(
            loaded
                .resolve_data_root(&fixture.0)
                .expect("resolve data root"),
            data.canonicalize().expect("canonical data root")
        );
    }
}
