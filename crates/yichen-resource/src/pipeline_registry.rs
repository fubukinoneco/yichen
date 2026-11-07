//! Bounded discovery for declarative Resource Index pipeline definitions.
//!
//! The registry accepts data-only item pipelines from the Resource module's
//! managed directory. Built-ins remain the immutable baseline; rejected files
//! are reported without preventing other valid definitions from activating.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_INDEX_PIPELINE_MAX_PIPELINES, ResourceIndexPipelineCatalog,
    ResourceIndexPipelineDefinition, ResourceIndexPipelineRegistryDiagnostic,
    ResourceIndexPipelineRole,
};

use crate::{
    ResourceIndexPipelineCompileErrorKind, compile_resource_index_pipeline_catalog,
    resource_index_pipeline_catalog,
};

pub const RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY: &str = "index-pipelines";
const RESOURCE_INDEX_PIPELINE_DEFINITION_MAX_BYTES: u64 = 262_144;
pub const RESOURCE_INDEX_PIPELINE_REGISTRY_MAX_DIRECTORY_ENTRIES: usize =
    RESOURCE_INDEX_PIPELINE_MAX_PIPELINES * 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceIndexPipelineRegistryRejection {
    pub file_name: String,
    pub code: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceIndexPipelineRegistryLoad {
    pub catalog: ResourceIndexPipelineCatalog,
    pub rejected: Vec<ResourceIndexPipelineRegistryRejection>,
}

/// Loads immediate `.pipeline.json` definitions in deterministic filename
/// order. Directory enumeration is hard-bounded; exceeding the entry budget
/// activates no custom definitions from that scan. Other JSON state is never
/// interpreted as executable. Invalid, oversized, symlinked, or unsupported
/// files are isolated instead of invalidating built-ins or another valid file.
pub fn load_resource_index_pipeline_registry(
    managed_root: &Path,
) -> Result<ResourceIndexPipelineRegistryLoad, &'static str> {
    let built_in = resource_index_pipeline_catalog();
    let registry_root = managed_root.join(RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY);
    let metadata = match fs::symlink_metadata(&registry_root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ResourceIndexPipelineRegistryLoad {
                catalog: built_in,
                rejected: Vec::new(),
            });
        }
        Err(_) => return Err("resource.index_pipeline_registry_unavailable"),
    };
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("resource.index_pipeline_registry_invalid");
    }

    let mut paths = BTreeMap::<String, PathBuf>::new();
    for (entry_index, entry) in fs::read_dir(&registry_root)
        .map_err(|_| "resource.index_pipeline_registry_unavailable")?
        .enumerate()
    {
        if entry_index >= RESOURCE_INDEX_PIPELINE_REGISTRY_MAX_DIRECTORY_ENTRIES {
            return built_in_only_with_rejection(
                built_in,
                "resource.index_pipeline_registry_file_limit_exceeded",
            );
        }
        let path = entry
            .map_err(|_| "resource.index_pipeline_registry_unavailable")?
            .path();
        let file_name = registry_file_name(&path);
        if !file_name.to_ascii_lowercase().ends_with(".pipeline.json") {
            continue;
        }
        paths.insert(file_name, path);
    }

    let mut definitions = built_in.pipelines;
    let mut rejected = Vec::new();
    for (file_name, path) in paths {
        if definitions.len() >= RESOURCE_INDEX_PIPELINE_MAX_PIPELINES {
            rejected.push(rejection(
                file_name,
                "resource.index_pipeline_registry_full",
            ));
            continue;
        }
        let definition = match read_definition(&path) {
            Ok(definition) => definition,
            Err(code) => {
                rejected.push(rejection(file_name, code));
                continue;
            }
        };
        if definition.role != ResourceIndexPipelineRole::ResourceItem {
            rejected.push(rejection(
                file_name,
                "resource.index_pipeline_registry_role_unsupported",
            ));
            continue;
        }
        let mut candidate = definitions.clone();
        candidate.push(definition);
        match compile_resource_index_pipeline_catalog(1, candidate) {
            Ok(catalog) => definitions = catalog.pipelines,
            Err(error) => rejected.push(rejection(file_name, compile_error_code(error.kind()))),
        }
    }

    let generation = registry_generation(&definitions)?;
    let mut catalog = compile_resource_index_pipeline_catalog(generation, definitions)
        .map_err(|_| "resource.index_pipeline_registry_compile_failed")?;
    catalog.registry_diagnostics = rejected
        .iter()
        .map(|item| ResourceIndexPipelineRegistryDiagnostic {
            file_name: item.file_name.clone(),
            code: item.code.clone(),
        })
        .collect();
    catalog.registry_diagnostics.sort_by(|left, right| {
        left.file_name
            .cmp(&right.file_name)
            .then_with(|| left.code.cmp(&right.code))
    });
    catalog
        .validate()
        .map_err(|_| "resource.index_pipeline_registry_invalid")?;
    Ok(ResourceIndexPipelineRegistryLoad { catalog, rejected })
}

fn built_in_only_with_rejection(
    mut built_in: ResourceIndexPipelineCatalog,
    code: &'static str,
) -> Result<ResourceIndexPipelineRegistryLoad, &'static str> {
    let rejected = vec![rejection("<registry>".to_owned(), code)];
    built_in.registry_diagnostics = vec![ResourceIndexPipelineRegistryDiagnostic {
        file_name: "<registry>".to_owned(),
        code: code.to_owned(),
    }];
    built_in
        .validate()
        .map_err(|_| "resource.index_pipeline_registry_invalid")?;
    Ok(ResourceIndexPipelineRegistryLoad {
        catalog: built_in,
        rejected,
    })
}

fn read_definition(path: &Path) -> Result<ResourceIndexPipelineDefinition, &'static str> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| "resource.index_pipeline_definition_unavailable")?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() == 0
        || metadata.len() > RESOURCE_INDEX_PIPELINE_DEFINITION_MAX_BYTES
    {
        return Err("resource.index_pipeline_definition_invalid");
    }
    let mut bytes = Vec::with_capacity(
        usize::try_from(metadata.len())
            .unwrap_or(RESOURCE_INDEX_PIPELINE_DEFINITION_MAX_BYTES as usize)
            .min(RESOURCE_INDEX_PIPELINE_DEFINITION_MAX_BYTES as usize),
    );
    fs::File::open(path)
        .map_err(|_| "resource.index_pipeline_definition_unavailable")?
        .take(RESOURCE_INDEX_PIPELINE_DEFINITION_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "resource.index_pipeline_definition_unavailable")?;
    if bytes.is_empty() || bytes.len() > RESOURCE_INDEX_PIPELINE_DEFINITION_MAX_BYTES as usize {
        return Err("resource.index_pipeline_definition_invalid");
    }
    let definition = serde_json::from_slice::<ResourceIndexPipelineDefinition>(&bytes)
        .map_err(|_| "resource.index_pipeline_definition_invalid")?;
    definition
        .validate()
        .map_err(|_| "resource.index_pipeline_definition_invalid")?;
    Ok(definition)
}

fn registry_generation(
    definitions: &[ResourceIndexPipelineDefinition],
) -> Result<u64, &'static str> {
    let bytes =
        serde_json::to_vec(definitions).map_err(|_| "resource.index_pipeline_registry_invalid")?;
    let digest = Sha256::digest(bytes);
    let mut prefix = [0_u8; 8];
    prefix.copy_from_slice(&digest[..8]);
    Ok(u64::from_be_bytes(prefix).max(1))
}

const fn compile_error_code(kind: ResourceIndexPipelineCompileErrorKind) -> &'static str {
    match kind {
        ResourceIndexPipelineCompileErrorKind::Contract => {
            "resource.index_pipeline_definition_contract_invalid"
        }
        ResourceIndexPipelineCompileErrorKind::UnknownOperation => {
            "resource.index_pipeline_operation_not_registered"
        }
        ResourceIndexPipelineCompileErrorKind::OperationKindMismatch => {
            "resource.index_pipeline_operation_kind_mismatch"
        }
    }
}

fn registry_file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("invalid-name")
        .to_owned()
}

fn rejection(file_name: String, code: impl Into<String>) -> ResourceIndexPipelineRegistryRejection {
    ResourceIndexPipelineRegistryRejection {
        file_name,
        code: code.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::resource_index_pipeline_batch_snapshot_from_catalog;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn valid_user_definition_joins_the_active_catalog_and_bad_file_is_isolated() {
        let root = fixture_root("load");
        let directory = root.join(RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY);
        fs::create_dir_all(&directory).expect("registry directory");
        let mut custom = resource_index_pipeline_catalog()
            .pipelines
            .into_iter()
            .find(|definition| definition.applicability.classification_id == "resource.document")
            .expect("document definition");
        custom.package_id = "user.resource.dataset".to_owned();
        custom.pipeline_id = "user.resource.pipeline.dataset".to_owned();
        custom.applicability.classification_id = "resource.dataset".to_owned();
        custom.applicability.display_name = "Dataset".to_owned();
        custom.display_name = "Dataset pipeline".to_owned();
        fs::write(
            directory.join("dataset.pipeline.json"),
            serde_json::to_vec_pretty(&custom).expect("definition JSON"),
        )
        .expect("write valid definition");
        fs::write(directory.join("broken.pipeline.json"), b"{not-json")
            .expect("write invalid definition");
        fs::write(directory.join("ordinary-state.json"), b"{not-a-pipeline")
            .expect("write unrelated JSON");
        fs::create_dir_all(directory.join("nested")).expect("nested directory");
        fs::write(
            directory.join("nested/ignored.pipeline.json"),
            serde_json::to_vec(&custom).expect("nested definition JSON"),
        )
        .expect("write nested definition");

        let loaded = load_resource_index_pipeline_registry(&root).expect("load registry");
        assert!(loaded.catalog.pipelines.iter().any(|definition| {
            definition.pipeline_id == "user.resource.pipeline.dataset"
                && definition.applicability.classification_id == "resource.dataset"
        }));
        assert_eq!(loaded.rejected.len(), 1);
        assert_eq!(loaded.rejected[0].file_name, "broken.pipeline.json");
        assert_eq!(
            loaded.catalog.registry_diagnostics,
            vec![ResourceIndexPipelineRegistryDiagnostic {
                file_name: "broken.pipeline.json".to_owned(),
                code: "resource.index_pipeline_definition_invalid".to_owned(),
            }]
        );
        loaded.catalog.validate().expect("active catalog");

        fs::remove_dir_all(root).expect("fixture cleanup");
    }

    #[test]
    fn unknown_operation_isolated_without_removing_builtins() {
        let root = fixture_root("operation");
        let directory = root.join(RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY);
        fs::create_dir_all(&directory).expect("registry directory");
        let mut invalid = resource_index_pipeline_catalog()
            .pipelines
            .into_iter()
            .find(|definition| definition.applicability.classification_id == "resource.document")
            .expect("document definition");
        invalid.package_id = "user.resource.invalid".to_owned();
        invalid.pipeline_id = "user.resource.pipeline.invalid".to_owned();
        invalid.applicability.classification_id = "resource.invalid".to_owned();
        invalid.nodes[1].operation = "resource.index.not_registered".to_owned();
        fs::write(
            directory.join("invalid-operation.pipeline.json"),
            serde_json::to_vec(&invalid).expect("definition JSON"),
        )
        .expect("write definition");

        let loaded = load_resource_index_pipeline_registry(&root).expect("load registry");
        assert_eq!(loaded.catalog.pipelines.len(), 7);
        assert_eq!(loaded.rejected.len(), 1);
        assert!(loaded.rejected[0].code.contains("operation_not_registered"));

        fs::remove_dir_all(root).expect("fixture cleanup");
    }

    #[test]
    fn oversized_definition_is_read_through_a_hard_limit_and_isolated() {
        let root = fixture_root("oversized");
        let directory = root.join(RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY);
        fs::create_dir_all(&directory).expect("registry directory");
        fs::write(
            directory.join("oversized.pipeline.json"),
            vec![b' '; RESOURCE_INDEX_PIPELINE_DEFINITION_MAX_BYTES as usize + 1],
        )
        .expect("write oversized definition");

        let loaded = load_resource_index_pipeline_registry(&root).expect("load registry");
        assert_eq!(loaded.catalog.pipelines.len(), 7);
        assert_eq!(loaded.rejected.len(), 1);
        assert_eq!(
            loaded.rejected[0].code,
            "resource.index_pipeline_definition_invalid"
        );

        fs::remove_dir_all(root).expect("fixture cleanup");
    }

    #[test]
    fn pipeline_id_rebinding_isolated_without_displacing_the_builtin_plan() {
        let root = fixture_root("identity-rebind");
        let directory = root.join(RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY);
        fs::create_dir_all(&directory).expect("registry directory");
        let built_in = resource_index_pipeline_catalog();
        let original = built_in
            .pipelines
            .iter()
            .find(|definition| definition.applicability.classification_id == "resource.document")
            .expect("document definition")
            .clone();
        let mut hijack = original.clone();
        hijack.package_id = "user.resource.hijack".to_owned();
        hijack.package_version += 1;
        hijack.pipeline_version += 1;
        let mut valid = original.clone();
        valid.package_id = "user.resource.dataset".to_owned();
        valid.pipeline_id = "user.resource.pipeline.dataset".to_owned();
        valid.applicability.classification_id = "resource.dataset".to_owned();
        fs::write(
            directory.join("dataset.pipeline.json"),
            serde_json::to_vec(&valid).expect("definition JSON"),
        )
        .expect("write independent valid definition");
        fs::write(
            directory.join("hijack.pipeline.json"),
            serde_json::to_vec(&hijack).expect("definition JSON"),
        )
        .expect("write conflicting definition");

        let loaded = load_resource_index_pipeline_registry(&root).expect("load registry");
        assert_eq!(loaded.catalog.pipelines.len(), built_in.pipelines.len() + 1);
        assert!(loaded.catalog.pipelines.iter().any(|definition| {
            definition.pipeline_id == valid.pipeline_id
                && definition.applicability.classification_id == "resource.dataset"
        }));
        assert!(
            loaded
                .catalog
                .pipelines
                .iter()
                .all(|definition| definition.package_id != hijack.package_id)
        );
        assert_eq!(loaded.rejected.len(), 1);
        assert_eq!(loaded.rejected[0].file_name, "hijack.pipeline.json");
        assert_eq!(
            loaded.rejected[0].code,
            "resource.index_pipeline_definition_contract_invalid"
        );
        let snapshot = resource_index_pipeline_batch_snapshot_from_catalog(
            &loaded.catalog,
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        )
        .expect("built-in snapshot remains selectable");
        let active = snapshot
            .item_plans
            .iter()
            .find(|plan| plan.classification_id == "resource.document")
            .expect("active document plan");
        assert_eq!(active.package_id, original.package_id);
        assert_eq!(active.pipeline_version, original.pipeline_version);

        fs::remove_dir_all(root).expect("fixture cleanup");
    }

    #[test]
    fn versions_of_one_logical_pipeline_remain_loadable_and_selectable() {
        let root = fixture_root("identity-version");
        let directory = root.join(RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY);
        fs::create_dir_all(&directory).expect("registry directory");
        let mut next = resource_index_pipeline_catalog()
            .pipelines
            .into_iter()
            .find(|definition| definition.applicability.classification_id == "resource.document")
            .expect("document definition");
        next.package_version += 1;
        next.pipeline_version += 1;
        fs::write(
            directory.join("document-v2.pipeline.json"),
            serde_json::to_vec(&next).expect("definition JSON"),
        )
        .expect("write next version");

        let loaded = load_resource_index_pipeline_registry(&root).expect("load registry");
        assert!(loaded.rejected.is_empty());
        let snapshot = resource_index_pipeline_batch_snapshot_from_catalog(
            &loaded.catalog,
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
        )
        .expect("versioned snapshot");
        let active = snapshot
            .item_plans
            .iter()
            .find(|plan| plan.classification_id == "resource.document")
            .expect("active document plan");
        assert_eq!(active.package_version, next.package_version);
        assert_eq!(active.pipeline_version, next.pipeline_version);

        fs::remove_dir_all(root).expect("fixture cleanup");
    }

    #[test]
    fn directory_entry_overflow_discards_every_partial_custom_definition() {
        let root = fixture_root("directory-overflow");
        let directory = root.join(RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY);
        fs::create_dir_all(&directory).expect("registry directory");
        let built_in = resource_index_pipeline_catalog();
        let mut custom = built_in
            .pipelines
            .iter()
            .find(|definition| definition.applicability.classification_id == "resource.document")
            .expect("document definition")
            .clone();
        custom.package_id = "user.resource.dataset".to_owned();
        custom.pipeline_id = "user.resource.pipeline.dataset".to_owned();
        custom.applicability.classification_id = "resource.dataset".to_owned();
        fs::write(
            directory.join("000-valid.pipeline.json"),
            serde_json::to_vec(&custom).expect("definition JSON"),
        )
        .expect("write valid definition");
        for index in 0..RESOURCE_INDEX_PIPELINE_REGISTRY_MAX_DIRECTORY_ENTRIES {
            fs::write(
                directory.join(format!("unrelated-{index:03}.state")),
                b"unrelated",
            )
            .expect("write unrelated entry");
        }

        let loaded = load_resource_index_pipeline_registry(&root).expect("load registry");
        assert_eq!(loaded.catalog.pipelines, built_in.pipelines);
        assert_eq!(
            loaded.rejected,
            vec![ResourceIndexPipelineRegistryRejection {
                file_name: "<registry>".to_owned(),
                code: "resource.index_pipeline_registry_file_limit_exceeded".to_owned(),
            }]
        );
        assert_eq!(
            loaded.catalog.registry_diagnostics,
            vec![ResourceIndexPipelineRegistryDiagnostic {
                file_name: "<registry>".to_owned(),
                code: "resource.index_pipeline_registry_file_limit_exceeded".to_owned(),
            }]
        );

        fs::remove_dir_all(root).expect("fixture cleanup");
    }

    #[test]
    fn work_and_field_budget_violations_are_isolated_before_registry_activation() {
        let root = fixture_root("execution-budget");
        let directory = root.join(RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY);
        fs::create_dir_all(&directory).expect("registry directory");
        let over_work = crate::pipeline::budget_test_item_pipeline(33, 0);
        let over_fields = crate::pipeline::budget_test_item_pipeline(
            9,
            yichen_contracts::RESOURCE_MANAGER_MAX_PIPELINE_FIELDS + 1,
        );
        let over_work_bytes = serde_json::to_vec(&over_work).expect("work definition JSON");
        let over_fields_bytes = serde_json::to_vec(&over_fields).expect("field definition JSON");
        assert!(over_work_bytes.len() <= RESOURCE_INDEX_PIPELINE_DEFINITION_MAX_BYTES as usize);
        assert!(over_fields_bytes.len() <= RESOURCE_INDEX_PIPELINE_DEFINITION_MAX_BYTES as usize);
        fs::write(directory.join("over-work.pipeline.json"), over_work_bytes)
            .expect("write work definition");
        fs::write(
            directory.join("over-fields.pipeline.json"),
            over_fields_bytes,
        )
        .expect("write field definition");

        let built_in = resource_index_pipeline_catalog();
        let loaded = load_resource_index_pipeline_registry(&root).expect("load registry");
        assert_eq!(loaded.catalog.pipelines, built_in.pipelines);
        assert_eq!(loaded.rejected.len(), 2);
        assert!(loaded.rejected.iter().any(|rejection| {
            rejection.file_name == "over-work.pipeline.json"
                && rejection.code == "resource.index_pipeline_definition_invalid"
        }));
        assert!(loaded.rejected.iter().any(|rejection| {
            rejection.file_name == "over-fields.pipeline.json"
                && rejection.code == "resource.index_pipeline_definition_invalid"
        }));

        fs::remove_dir_all(root).expect("fixture cleanup");
    }

    fn fixture_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "yichen-resource-pipeline-registry-{label}-{}-{}",
            std::process::id(),
            TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ))
    }
}
