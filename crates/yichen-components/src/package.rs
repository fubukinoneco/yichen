use std::collections::BTreeSet;

use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    COMPONENT_PACKAGE_CONTRACT_VERSION, ComponentAuthorManifest, ComponentManifest,
    ComponentPackageDraft, ComponentPackageFile, ComponentPackageKind, ComponentPackageTarget,
    ComponentPackageUploadDraft, ComponentViewStylePackage,
};

#[derive(Default)]
pub struct ComponentPackageBuilder;

/// The only supported roles for caller-provided files in an author component
/// package. Business records, drafts, caches, and other user data are not
/// package source files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentAuthorPackageFileRole {
    ComponentDocumentation,
    JsonSchema,
    FrontendSource,
    UserData,
}

/// A caller-provided, in-memory author package file.
///
/// The builder validates the role against the path and never reads a directory
/// or creates an archive implicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentAuthorPackageFile {
    pub path: String,
    pub content: String,
    pub role: ComponentAuthorPackageFileRole,
}

impl ComponentPackageBuilder {
    /// Validates separately prebuilt runtime leaves without weakening source
    /// draft limits or compiling caller code inside the application.
    pub fn validate_runtime_component_package(
        &self,
        members: impl IntoIterator<Item = crate::ComponentRuntimePackageMember>,
    ) -> Result<crate::VerifiedComponentRuntimePackage, crate::ComponentRuntimePackageError> {
        crate::validate_component_runtime_package(members)
    }

    /// Builds the canonical v2 author package from one author manifest and a
    /// bounded set of explicitly classified in-memory source files.
    ///
    /// Every schema referenced by the manifest must be present as a
    /// `JsonSchema` input. This prevents a valid-looking package with dangling
    /// content-tool or status-summary contracts.
    pub fn author_component_package(
        &self,
        manifest: &ComponentAuthorManifest,
        additional_files: impl IntoIterator<Item = ComponentAuthorPackageFile>,
    ) -> Result<ComponentPackageDraft, ComponentPackageError> {
        manifest
            .validate()
            .map_err(|_| ComponentPackageError::InvalidAuthorManifest)?;

        let package_id = package_id(
            "component",
            &manifest.component_id,
            &manifest.component_version,
        );
        let target = ComponentPackageTarget {
            component_id: manifest.component_id.clone(),
            component_version_requirement: format!("={}", manifest.component_version),
            view_id: None,
        };
        let mut files = vec![
            ComponentPackageFile {
                path: "README.md".to_owned(),
                content: format!("# {}\n\n{}\n", manifest.display_name, manifest.summary),
            },
            ComponentPackageFile {
                path: "component.json".to_owned(),
                content: json_pretty(manifest)?,
            },
            ComponentPackageFile {
                path: "manifest.json".to_owned(),
                content: json_pretty(&json!({
                    "package_id": package_id,
                    "package_kind": "component",
                    "author_manifest_file": "component.json",
                    "author_manifest_version": manifest.manifest_version,
                    "component_id": manifest.component_id,
                    "component_version": manifest.component_version,
                    "trust_level": manifest.trust_level,
                    "instance_scope": manifest.instance_rules.scope,
                    "service_mode": manifest.instance_rules.service_mode,
                    "contains_user_data": false,
                }))?,
            },
        ];
        let mut package_paths = files
            .iter()
            .map(|file| file.path.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        let mut supplied_schema_paths = BTreeSet::new();
        for source_file in additional_files {
            validate_author_package_file(&source_file)?;
            let canonical_path = source_file.path.to_ascii_lowercase();
            if !package_paths.insert(canonical_path) {
                return Err(ComponentPackageError::DuplicatePackagePath);
            }
            if source_file.role == ComponentAuthorPackageFileRole::JsonSchema {
                supplied_schema_paths.insert(source_file.path.clone());
            }
            files.push(ComponentPackageFile {
                path: source_file.path,
                content: source_file.content,
            });
        }
        if !referenced_schema_paths(manifest).is_subset(&supplied_schema_paths) {
            return Err(ComponentPackageError::MissingReferencedSchema);
        }

        build_draft(
            package_id,
            ComponentPackageKind::Component,
            target,
            sorted_files(files),
        )
    }

    pub fn view_style_package(
        &self,
        component: &ComponentManifest,
        style: &ComponentViewStylePackage,
    ) -> Result<ComponentPackageDraft, ComponentPackageError> {
        style
            .validate_against_component(component)
            .map_err(|_| ComponentPackageError::InvalidViewStyle)?;
        let files = sorted_files(vec![
            ComponentPackageFile {
                path: "README.md".to_owned(),
                content: format!(
                    "# {}\n\nA view style package for `{}`.\n",
                    style.display_name, style.target.component_id
                ),
            },
            ComponentPackageFile {
                path: "manifest.json".to_owned(),
                content: json_pretty(&json!({
                    "package_kind": "component_view_style",
                    "component_id": style.target.component_id,
                    "view_id": style.target.view_id,
                    "contains_user_data": false,
                    "permission_expansion": "not_present_in_package_shape",
                }))?,
            },
            ComponentPackageFile {
                path: "view_style.json".to_owned(),
                content: json_pretty(style)?,
            },
        ]);
        build_draft(
            style.package_id.clone(),
            ComponentPackageKind::ComponentViewStyle,
            style.target.clone(),
            files,
        )
    }

    pub fn upload_draft(
        &self,
        draft: &ComponentPackageDraft,
        repository_id: String,
        zip_sha256: String,
        zip_size_bytes: u64,
    ) -> Result<ComponentPackageUploadDraft, ComponentPackageError> {
        draft
            .validate()
            .map_err(|_| ComponentPackageError::InvalidPackage)?;
        let upload = ComponentPackageUploadDraft {
            contract_version: COMPONENT_PACKAGE_CONTRACT_VERSION,
            package_id: draft.package_id.clone(),
            repository_id,
            package_kind: draft.package_kind,
            target: draft.target.clone(),
            zip_sha256,
            zip_size_bytes,
            requires_llm_review: true,
            requires_user_confirmation: true,
        };
        upload
            .validate()
            .map_err(|_| ComponentPackageError::InvalidPackage)?;
        Ok(upload)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentPackageError {
    InvalidAuthorManifest,
    InvalidViewStyle,
    InvalidPackage,
    InvalidAdditionalFile,
    MissingReferencedSchema,
    ReservedPackagePath,
    DuplicatePackagePath,
    UserDataForbidden,
    SerializationFailed,
}

fn validate_author_package_file(
    file: &ComponentAuthorPackageFile,
) -> Result<(), ComponentPackageError> {
    if matches!(file.role, ComponentAuthorPackageFileRole::UserData) {
        return Err(ComponentPackageError::UserDataForbidden);
    }
    let package_file = ComponentPackageFile {
        path: file.path.clone(),
        content: file.content.clone(),
    };
    package_file
        .validate()
        .map_err(|_| ComponentPackageError::InvalidAdditionalFile)?;

    let path = file.path.as_str();
    let segments = path.split('/').collect::<Vec<_>>();
    if segments.iter().any(|segment| {
        *segment == "."
            || segment.starts_with('.')
            || segment.contains(':')
            || segment.contains('\0')
    }) {
        return Err(ComponentPackageError::InvalidAdditionalFile);
    }
    if matches!(
        path.to_ascii_lowercase().as_str(),
        "component.json" | "manifest.json" | "readme.md"
    ) {
        return Err(ComponentPackageError::ReservedPackagePath);
    }

    let valid_role_path = match file.role {
        ComponentAuthorPackageFileRole::ComponentDocumentation => path == "COMPONENT.md",
        ComponentAuthorPackageFileRole::JsonSchema => {
            segments.len() >= 2 && segments[0] == "schemas" && path.ends_with(".json")
        }
        ComponentAuthorPackageFileRole::FrontendSource => {
            segments.len() >= 2
                && segments[0] == "frontend"
                && matches!(
                    path.rsplit_once('.').map(|(_, extension)| extension),
                    Some(
                        "css"
                            | "html"
                            | "js"
                            | "json"
                            | "jsx"
                            | "mjs"
                            | "cjs"
                            | "svg"
                            | "ts"
                            | "tsx"
                    )
                )
        }
        ComponentAuthorPackageFileRole::UserData => false,
    };
    if !valid_role_path {
        return Err(ComponentPackageError::InvalidAdditionalFile);
    }
    if file.role == ComponentAuthorPackageFileRole::JsonSchema
        && serde_json::from_str::<serde_json::Value>(&file.content).is_err()
    {
        return Err(ComponentPackageError::InvalidAdditionalFile);
    }
    Ok(())
}

fn referenced_schema_paths(manifest: &ComponentAuthorManifest) -> BTreeSet<String> {
    manifest
        .content
        .content_tools
        .iter()
        .flat_map(|tool| [&tool.input_schema_ref, &tool.output_schema_ref])
        .chain([&manifest.instance_rules.status_summary.schema_ref])
        .cloned()
        .collect()
}

fn build_draft(
    package_id: String,
    package_kind: ComponentPackageKind,
    target: ComponentPackageTarget,
    files: Vec<ComponentPackageFile>,
) -> Result<ComponentPackageDraft, ComponentPackageError> {
    let package_hash = hash_json(&json!({
        "package_id": package_id,
        "package_kind": package_kind,
        "target": target,
        "files": files,
    }))?;
    let draft = ComponentPackageDraft {
        contract_version: COMPONENT_PACKAGE_CONTRACT_VERSION,
        package_id,
        package_kind,
        target,
        files,
        package_hash,
    };
    draft
        .validate()
        .map_err(|_| ComponentPackageError::InvalidPackage)?;
    Ok(draft)
}

fn sorted_files(mut files: Vec<ComponentPackageFile>) -> Vec<ComponentPackageFile> {
    files.sort_by(|left, right| left.path.cmp(&right.path));
    files
}

fn package_id(kind: &str, component_id: &str, version: &str) -> String {
    let safe_version = version
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect::<String>();
    format!("{kind}.{component_id}.{safe_version}")
}

fn json_pretty<T: serde::Serialize>(value: &T) -> Result<String, ComponentPackageError> {
    serde_json::to_string_pretty(value)
        .map(|text| format!("{text}\n"))
        .map_err(|_| ComponentPackageError::SerializationFailed)
}

fn hash_json<T: serde::Serialize>(value: &T) -> Result<String, ComponentPackageError> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| ComponentPackageError::SerializationFailed)?;
    Ok(sha256_hex(&bytes))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{system_journal_author_manifest, system_journal_manifest};
    use yichen_contracts::{
        COMPONENT_PACKAGE_CONTRACT_VERSION, ComponentBackgroundPolicy, ComponentPackageKind,
        ComponentPackageTarget, ComponentViewStylePackage,
    };

    fn required_schema_files(
        manifest: &ComponentAuthorManifest,
    ) -> Vec<ComponentAuthorPackageFile> {
        referenced_schema_paths(manifest)
            .into_iter()
            .map(|path| ComponentAuthorPackageFile {
                path,
                content: "{}\n".to_owned(),
                role: ComponentAuthorPackageFileRole::JsonSchema,
            })
            .collect()
    }

    #[test]
    fn author_component_package_keeps_the_v2_three_section_manifest() {
        let author_manifest = system_journal_author_manifest();
        let builder = ComponentPackageBuilder;
        let package = builder
            .author_component_package(&author_manifest, required_schema_files(&author_manifest))
            .expect("component package");

        assert_eq!(package.package_kind, ComponentPackageKind::Component);
        assert_eq!(package.target.component_id, author_manifest.component_id);
        assert_eq!(
            package.target.component_version_requirement,
            format!("={}", author_manifest.component_version)
        );
        let source = package
            .files
            .iter()
            .find(|file| file.path == "component.json")
            .expect("canonical author manifest");
        let value: serde_json::Value = serde_json::from_str(&source.content).expect("valid JSON");
        let object = value.as_object().expect("manifest object");
        assert_eq!(value["manifest_version"], 2);
        assert!(object.contains_key("content"));
        assert!(object.contains_key("instance_rules"));
        assert!(object.contains_key("viewport_styles"));
        assert!(!object.contains_key("views"));
        assert!(!object.contains_key("dependencies"));
        assert_eq!(
            serde_json::from_str::<ComponentAuthorManifest>(&source.content)
                .expect("round-trip author manifest"),
            author_manifest
        );

        let metadata = package
            .files
            .iter()
            .find(|file| file.path == "manifest.json")
            .expect("package metadata");
        let metadata: serde_json::Value =
            serde_json::from_str(&metadata.content).expect("valid metadata");
        assert_eq!(metadata["author_manifest_file"], "component.json");
        assert_eq!(metadata["author_manifest_version"], 2);
        assert_eq!(metadata["contains_user_data"], false);
    }

    #[test]
    fn author_files_are_classified_preserved_and_sorted_deterministically() {
        let author_manifest = system_journal_author_manifest();
        let mut files = required_schema_files(&author_manifest);
        files.extend([
            ComponentAuthorPackageFile {
                path: "frontend/index.tsx".to_owned(),
                content: "export const componentRenderers = {};\n".to_owned(),
                role: ComponentAuthorPackageFileRole::FrontendSource,
            },
            ComponentAuthorPackageFile {
                path: "COMPONENT.md".to_owned(),
                content: "# Journal\n".to_owned(),
                role: ComponentAuthorPackageFileRole::ComponentDocumentation,
            },
        ]);
        let builder = ComponentPackageBuilder;
        let package = builder
            .author_component_package(&author_manifest, files.clone())
            .expect("package with author files");
        let reversed = builder
            .author_component_package(&author_manifest, files.into_iter().rev())
            .expect("package with reversed author files");

        assert!(
            package
                .files
                .windows(2)
                .all(|pair| pair[0].path < pair[1].path)
        );
        assert_eq!(package.files, reversed.files);
        assert_eq!(package.package_hash, reversed.package_hash);
        assert_eq!(
            package
                .files
                .iter()
                .find(|file| file.path == "schemas/instance-status.schema.json")
                .expect("schema retained")
                .content,
            "{}\n"
        );
    }

    #[test]
    fn author_files_reject_reserved_paths_escape_duplicates_and_user_data() {
        let author_manifest = system_journal_author_manifest();
        let builder = ComponentPackageBuilder;
        for path in ["component.json", "manifest.json", "README.md"] {
            let error = builder
                .author_component_package(
                    &author_manifest,
                    [ComponentAuthorPackageFile {
                        path: path.to_owned(),
                        content: "{}".to_owned(),
                        role: ComponentAuthorPackageFileRole::JsonSchema,
                    }],
                )
                .expect_err("reserved path must fail");
            assert_eq!(error, ComponentPackageError::ReservedPackagePath);
        }

        let escaped = builder
            .author_component_package(
                &author_manifest,
                [ComponentAuthorPackageFile {
                    path: "schemas/../private.json".to_owned(),
                    content: "{}".to_owned(),
                    role: ComponentAuthorPackageFileRole::JsonSchema,
                }],
            )
            .expect_err("path escape must fail");
        assert_eq!(escaped, ComponentPackageError::InvalidAdditionalFile);

        let duplicate = ComponentAuthorPackageFile {
            path: "schemas/status.json".to_owned(),
            content: "{}".to_owned(),
            role: ComponentAuthorPackageFileRole::JsonSchema,
        };
        let error = builder
            .author_component_package(&author_manifest, [duplicate.clone(), duplicate])
            .expect_err("duplicate must fail");
        assert_eq!(error, ComponentPackageError::DuplicatePackagePath);

        let error = builder
            .author_component_package(
                &author_manifest,
                [ComponentAuthorPackageFile {
                    path: "drafts/journal.txt".to_owned(),
                    content: "private draft".to_owned(),
                    role: ComponentAuthorPackageFileRole::UserData,
                }],
            )
            .expect_err("user data must fail");
        assert_eq!(error, ComponentPackageError::UserDataForbidden);

        let error = builder
            .author_component_package(&author_manifest, Vec::new())
            .expect_err("referenced schemas must be present");
        assert_eq!(error, ComponentPackageError::MissingReferencedSchema);

        let mut invalid_schema = required_schema_files(&author_manifest);
        invalid_schema[0].content = "not JSON".to_owned();
        let error = builder
            .author_component_package(&author_manifest, invalid_schema)
            .expect_err("invalid schema JSON must fail");
        assert_eq!(error, ComponentPackageError::InvalidAdditionalFile);
    }

    #[test]
    fn view_style_package_targets_existing_view_without_permission_fields() {
        let component = system_journal_manifest();
        let style = ComponentViewStylePackage {
            contract_version: COMPONENT_PACKAGE_CONTRACT_VERSION,
            package_id: "pkg.yichen_journal_compact".to_owned(),
            target: ComponentPackageTarget {
                component_id: component.component_id.clone(),
                component_version_requirement: "^0.1".to_owned(),
                view_id: Some(component.views[0].view_id.clone()),
            },
            display_name: "Compact Journal".to_owned(),
            geometry: component.views[0].geometry.clone(),
            style_profile_ref: "style.compact_journal".to_owned(),
            background_policy: ComponentBackgroundPolicy::UserImageAllowed,
            effect_ids: vec!["effect.fade_in".to_owned()],
        };
        let builder = ComponentPackageBuilder;
        let package = builder
            .view_style_package(&component, &style)
            .expect("view style package");
        let payload = package
            .files
            .iter()
            .map(|file| file.content.as_str())
            .collect::<String>();

        assert!(!payload.contains("tool_feature_slices"));
        assert!(!payload.contains("submit_commands"));
        assert!(!payload.contains("render_target"));
    }
}
