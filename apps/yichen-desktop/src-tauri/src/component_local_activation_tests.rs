use super::*;

use sha2::{Digest, Sha256};
use yichen_components::{ComponentRuntimePackageMember, validate_component_runtime_package};
use yichen_contracts::{
    COMPONENT_RUNTIME_CONTRACT_VERSION, COMPONENT_RUNTIME_DESCRIPTOR_PATH,
    COMPONENT_RUNTIME_RENDERER_VERSION, COMPONENT_RUNTIME_SDK_VERSION,
    COMPONENT_RUNTIME_WORKER_CSP_PROFILE, COMPONENT_RUNTIME_WORKER_VERSION,
    ComponentAuthorRenderTarget, ComponentPackageKind, ComponentRuntimeArtifactDescriptor,
    ComponentRuntimeAssetDeclaration, ComponentRuntimeAssetRole, ComponentRuntimePackageMetadata,
    ComponentRuntimePrivateTools, ComponentRuntimeRenderer, ComponentRuntimeSourceFile,
    ComponentRuntimeWorkerExport, ComponentRuntimeWorkerModule, ComponentTrustLevel,
    StandardTaskTypeDeclaration,
};
use yichen_mod_store::{
    RuntimeActivationExpectation, RuntimeActivationHead, RuntimeAdmissionState,
    RuntimeVersionSnapshot,
};

fn native_ready() -> NativeToolSnapshot {
    NativeToolSnapshot {
        realm: true,
        workbench: Ok(()),
        user_data: true,
        file_picker: true,
        workbench_assets: true,
        resource_save: true,
        annotation_store: true,
        media_source: true,
    }
}

fn owner() -> RuntimeOwnerIdentity {
    RuntimeOwnerIdentity {
        person_id: "activation-person".into(),
        workspace_id: "activation-workspace".into(),
    }
}

fn requirement(package_id: &str, required: &[&str], optional: &[&str]) -> ComponentToolRequirement {
    let mut feature_slices = required
        .iter()
        .map(|slice| (*slice).into())
        .collect::<Vec<_>>();
    feature_slices.sort();
    let mut optional_feature_slices = optional
        .iter()
        .map(|slice| (*slice).into())
        .collect::<Vec<_>>();
    optional_feature_slices.sort();
    ComponentToolRequirement {
        package_id: package_id.into(),
        version_requirement: ">=0.1.0, <1.0.0".into(),
        requirement: ComponentDependencyRequirement::Required,
        feature_slices,
        optional_feature_slices,
    }
}

fn author(mut requirements: Vec<ComponentToolRequirement>) -> ComponentAuthorManifest {
    let original =
        serde_json::to_string(&yichen_components::system_journal_author_manifest()).unwrap();
    let mut author: ComponentAuthorManifest =
        serde_json::from_str(&original.replace("yichen.journal", "user.activation_test")).unwrap();
    author.provider_id = "provider.activation_test".into();
    author.trust_level = ComponentTrustLevel::TrustedLocal;
    author.content.backend_capability_requirements.clear();
    author.content.content_tools.clear();
    author.content.document_formats = None;
    author.task_types.clear();
    requirements.sort_by(|left, right| left.package_id.cmp(&right.package_id));
    author.content.tool_requirements = requirements;
    for surface in &mut author.content.surfaces {
        surface.tool_feature_slices.clear();
    }
    for target in &mut author.content.render_targets {
        *target = ComponentAuthorRenderTarget::TrustedLocalBundle {
            render_target_id: target.render_target_id().to_owned(),
            bundle_id: "user.activation_test.bundle".into(),
            export_id: "Renderer".into(),
        };
    }
    author
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// Bounded immutable leaves use the actual package verifier. No App, provider,
// identity credential, database, or filesystem fixture is created by these tests.
fn package_fixture(
    mut author: ComponentAuthorManifest,
    worker_template: Option<bool>,
    split_entry: bool,
) -> VerifiedComponentRuntimePackage {
    if split_entry {
        author
            .content
            .render_targets
            .push(ComponentAuthorRenderTarget::TrustedLocalBundle {
                render_target_id: "user.activation_test.render.second".into(),
                bundle_id: "user.activation_test.bundle".into(),
                export_id: "SecondRenderer".into(),
            });
    }
    let status = include_str!(concat!(env!("CARGO_MANIFEST_DIR"),
        "/../../../crates/yichen-components/tests/fixtures/retired-journal/schemas/instance-status.schema.json"))
        .replace("yichen.journal", "user.activation_test");
    let metadata = ComponentRuntimePackageMetadata {
        schema_version: COMPONENT_RUNTIME_CONTRACT_VERSION,
        package_id: "component.user.activation_test".into(),
        package_kind: ComponentPackageKind::Component,
        component_id: author.component_id.clone(),
        component_version: author.component_version.clone(),
        author_manifest_file: "component.json".into(),
        runtime_descriptor_file: COMPONENT_RUNTIME_DESCRIPTOR_PATH.into(),
        contains_user_data: false,
        requires_llm_review: true,
        requires_user_confirmation: true,
    };
    let mut members = BTreeMap::<String, Vec<u8>>::from([
        (
            "component.json".into(),
            serde_json::to_vec(&author).unwrap(),
        ),
        (
            "manifest.json".into(),
            serde_json::to_vec(&metadata).unwrap(),
        ),
        ("README.md".into(), b"# Local activation fixture\n".to_vec()),
        ("COMPONENT.md".into(), b"# Local bridge contract\n".to_vec()),
        (
            author.instance_rules.status_summary.schema_ref.clone(),
            status.into_bytes(),
        ),
    ]);
    let script = b"(() => { void 0; })();\n".to_vec();
    let script_path = format!("renderers/{}.js", digest(&script));
    members.insert(script_path.clone(), script);
    let style = b".journal-document { color: inherit; }\n".to_vec();
    let style_path = format!("renderers/{}.css", digest(&style));
    members.insert(style_path.clone(), style);
    let private_tools = worker_template.map(|current_template| {
        let prefix = if current_template {
            include_bytes!("../../../yichen-desktop-ui/src/platform/private-tool-worker-bootstrap-prefix.js.txt").to_vec()
        } else { b"(() => {\n".to_vec() };
        let suffix = if current_template {
            include_bytes!("../../../yichen-desktop-ui/src/platform/private-tool-worker-bootstrap-suffix.js.txt").to_vec()
        } else { b"\n})();\n".to_vec() };
        let bytes = [prefix.clone(), b"const handler = () => null;\n".to_vec(), suffix.clone()].concat();
        let worker_sha256 = digest(&bytes);
        let worker_path = format!("assets/private-tool-workers/{worker_sha256}.js");
        let size_bytes = bytes.len() as u64;
        members.insert("assets/private-tool-workers/bootstrap-prefix.js.txt".into(), prefix);
        members.insert("assets/private-tool-workers/bootstrap-suffix.js.txt".into(), suffix);
        members.insert(worker_path.clone(), bytes);
        let source_files = vec![ComponentRuntimeSourceFile { path: "package/frontend/handler.ts".into(), sha256: "a".repeat(64) }];
        ComponentRuntimePrivateTools {
            runtime_version: COMPONENT_RUNTIME_WORKER_VERSION.into(), csp_profile: COMPONENT_RUNTIME_WORKER_CSP_PROFILE.into(),
            bootstrap_prefix_path: "assets/private-tool-workers/bootstrap-prefix.js.txt".into(),
            bootstrap_suffix_path: "assets/private-tool-workers/bootstrap-suffix.js.txt".into(),
            modules: vec![ComponentRuntimeWorkerModule {
                module_ref: "user.activation_test.handlers".into(), worker_path, worker_sha256, size_bytes,
                source_graph_sha256: digest(&serde_json::to_vec(&source_files).unwrap()), source_files,
                exports: vec![ComponentRuntimeWorkerExport { package_id: "user.activation_test.private".into(),
                    package_version: 1, handler_ref: "fixture.read".into(), host_operation: "fixture.read".into(), export_name: "handler".into() }],
            }],
        }
    });
    let renderers = author
        .content
        .render_targets
        .iter()
        .enumerate()
        .map(|(index, target)| {
            let ComponentAuthorRenderTarget::TrustedLocalBundle {
                bundle_id,
                export_id,
                ..
            } = target
            else {
                unreachable!()
            };
            let path = if split_entry && index > 0 {
                let script = b"(() => { void 1; })();\n".to_vec();
                let path = format!("renderers/{}.js", digest(&script));
                members.insert(path.clone(), script);
                path
            } else {
                script_path.clone()
            };
            ComponentRuntimeRenderer {
                render_target_id: target.render_target_id().to_owned(),
                bundle_id: bundle_id.clone(),
                export_id: export_id.clone(),
                script_path: path,
                style_path: style_path.clone(),
            }
        })
        .collect();
    let assets = members
        .iter()
        .map(|(path, bytes)| {
            let (role, mime) = match path.as_str() {
                "component.json" => (
                    ComponentRuntimeAssetRole::AuthorManifest,
                    "application/json",
                ),
                "manifest.json" => (
                    ComponentRuntimeAssetRole::PackageManifest,
                    "application/json",
                ),
                "README.md" | "COMPONENT.md" => {
                    (ComponentRuntimeAssetRole::Documentation, "text/markdown")
                }
                path if path.starts_with("schemas/") => {
                    (ComponentRuntimeAssetRole::Schema, "application/json")
                }
                path if path.ends_with(".js.txt") => (
                    ComponentRuntimeAssetRole::PrivateToolBootstrap,
                    "text/plain",
                ),
                path if path.starts_with("assets/private-tool-workers/") => (
                    ComponentRuntimeAssetRole::PrivateToolWorker,
                    "text/javascript",
                ),
                path if path.ends_with(".js") => {
                    (ComponentRuntimeAssetRole::RendererScript, "text/javascript")
                }
                _ => (ComponentRuntimeAssetRole::RendererStyle, "text/css"),
            };
            ComponentRuntimeAssetDeclaration {
                path: path.clone(),
                role,
                mime: mime.into(),
                sha256: digest(bytes),
                size_bytes: bytes.len() as u64,
            }
        })
        .collect();
    let descriptor = ComponentRuntimeArtifactDescriptor {
        schema_version: COMPONENT_RUNTIME_CONTRACT_VERSION,
        sdk_version: COMPONENT_RUNTIME_SDK_VERSION.into(),
        renderer_runtime_version: COMPONENT_RUNTIME_RENDERER_VERSION.into(),
        package_id: metadata.package_id,
        component_id: author.component_id,
        component_version: author.component_version,
        provider_id: author.provider_id,
        author_manifest_path: "component.json".into(),
        renderers,
        private_tools,
        assets,
    };
    members.insert(
        COMPONENT_RUNTIME_DESCRIPTOR_PATH.into(),
        serde_json::to_vec(&descriptor).unwrap(),
    );
    validate_component_runtime_package(
        members
            .into_iter()
            .map(|(path, bytes)| ComponentRuntimePackageMember { path, bytes }),
    )
    .unwrap()
}

fn verified_package(
    requirements: Vec<ComponentToolRequirement>,
) -> VerifiedComponentRuntimePackage {
    package_fixture(author(requirements), None, false)
}

fn material(package: &VerifiedComponentRuntimePackage) -> RuntimePackageMaterial {
    RuntimePackageMaterial::from_verified_members(
        package.author_manifest(),
        &package.metadata().package_id,
        package.version_digest().to_owned(),
        package.members(),
    )
    .unwrap()
}

fn all_grants(package: &VerifiedComponentRuntimePackage) -> Vec<RuntimeFeature> {
    material(package)
        .requested_features
        .into_iter()
        .map(|request| request.feature)
        .collect()
}

fn first_install() -> ComponentRuntimeActivationContext {
    ComponentRuntimeActivationContext {
        expected: RuntimeActivationExpectation {
            source_generation: 0,
            previous_head: None,
        },
        previous_version: None,
    }
}

#[test]
fn no_declared_tools_or_tasks_need_no_business_provider() {
    let package = verified_package(vec![]);
    let mut snapshot = native_ready();
    snapshot.workbench = Err(PROVIDER_UNAVAILABLE);
    snapshot.user_data = false;
    snapshot.file_picker = false;
    snapshot.annotation_store = false;
    snapshot.media_source = false;
    assert!(
        validate_local_activation(&package, &[], &first_install(), &owner(), &snapshot)
            .unwrap()
            .tool_requirements
            .is_empty()
    );
    snapshot.realm = false;
    assert_eq!(
        derive_tool_support(&package, &[], &snapshot).unwrap_err(),
        HOST_UNAVAILABLE
    );
}

#[test]
fn projection_is_exact_consent_intersected_with_current_support() {
    let package = verified_package(vec![requirement(
        standard::COMPONENT_USER_DATA_PACKAGE_ID,
        &["user_data.read"],
        &["user_data.delete"],
    )]);
    let mut grants = all_grants(&package);
    assert_eq!(
        derive_tool_support(&package, &[], &native_ready()).unwrap_err(),
        FEATURE_DENIED
    );
    grants.retain(|grant| grant.feature_slice != "user_data.delete");
    let projected = derive_tool_support(&package, &grants, &native_ready()).unwrap();
    assert_eq!(
        projected.tool_requirements[0].feature_slices,
        ["user_data.read"]
    );
    assert!(
        projected.tool_requirements[0]
            .optional_feature_slices
            .is_empty()
    );
    let all = all_grants(&package);
    assert_eq!(
        derive_tool_support(&package, &all, &native_ready())
            .unwrap()
            .tool_requirements[0]
            .optional_feature_slices,
        ["user_data.delete"]
    );
    let mut extra = all.clone();
    extra.push(RuntimeFeature {
        package_id: "user.unrequested".into(),
        feature_slice: "fixture.read".into(),
    });
    extra.sort();
    assert_eq!(
        derive_tool_support(&package, &extra, &native_ready()).unwrap_err(),
        FEATURE_DENIED
    );
    let duplicated = [all.clone(), all.clone()].concat();
    assert_eq!(
        derive_tool_support(&package, &duplicated, &native_ready()).unwrap_err(),
        FEATURE_DENIED
    );
    let mut snapshot = native_ready();
    snapshot.user_data = false;
    assert_eq!(
        derive_tool_support(&package, &all, &snapshot).unwrap_err(),
        PROVIDER_UNAVAILABLE
    );
}

#[test]
fn only_current_fixed_bridge_slices_are_candidates() {
    let allowed = [
        (
            standard::COMPONENT_USER_DATA_PACKAGE_ID,
            vec![
                "user_data.atomic_replace",
                "user_data.delete",
                "user_data.list",
                "user_data.read",
            ],
        ),
        (
            standard::ANNOTATION_STORE_PACKAGE_ID,
            vec![
                standard::ANNOTATION_STORE_SLICE_CAS,
                standard::ANNOTATION_STORE_SLICE_RECORDS,
            ],
        ),
        (
            standard::SYSTEM_FILE_PICKER_PACKAGE_ID,
            vec![
                standard::FILE_PICKER_SLICE_DIRECTORIES,
                standard::FILE_PICKER_SLICE_ENUMERATE,
                standard::FILE_PICKER_SLICE_FILES,
                standard::FILE_PICKER_SLICE_FILES_AND_DIRECTORIES,
                standard::FILE_PICKER_SLICE_MULTIPLE,
                standard::FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE,
                standard::FILE_PICKER_SLICE_READ_BYTES,
                standard::FILE_PICKER_SLICE_RECURSIVE,
                standard::FILE_PICKER_SLICE_RELEASE,
                standard::FILE_PICKER_SLICE_RENEW,
                standard::FILE_PICKER_SLICE_SAVE_DESTINATION,
                standard::FILE_PICKER_SLICE_SAVE_RESOURCE_DATA,
            ],
        ),
        (
            standard::VIDEO_PACKAGE_ID,
            vec![
                standard::VIDEO_SLICE_PLAYBACK,
                standard::VIDEO_SLICE_SOURCE_LOCAL,
            ],
        ),
        (
            standard::MUSIC_PACKAGE_ID,
            vec![
                standard::MUSIC_SLICE_PLAYBACK,
                standard::MUSIC_SLICE_SOURCE_LOCAL,
            ],
        ),
        (
            standard::LLM_WORKBENCH_PACKAGE_ID,
            vec![
                standard::LLM_WORKBENCH_SLICE_TASK_CANCEL,
                standard::LLM_WORKBENCH_SLICE_TASK_GET,
                standard::LLM_WORKBENCH_SLICE_TASK_LIST,
                standard::LLM_WORKBENCH_SLICE_TASK_SUBMIT,
                standard::LLM_WORKBENCH_SLICE_TASK_TERMINAL_REPORT_ACK,
                standard::LLM_WORKBENCH_SLICE_TASK_TERMINAL_REPORT_PULL,
            ],
        ),
    ];
    let package = verified_package(
        allowed
            .iter()
            .map(|(id, slices)| requirement(id, slices, &[]))
            .collect(),
    );
    let support = derive_tool_support(&package, &all_grants(&package), &native_ready()).unwrap();
    assert_eq!(support.tool_requirements.len(), allowed.len());
    assert_eq!(
        support
            .tool_requirements
            .iter()
            .map(|declaration| declaration.feature_slices.len())
            .sum::<usize>(),
        28
    );
    for (id, feature) in [
        (
            standard::VIDEO_PACKAGE_ID,
            standard::VIDEO_SLICE_SOURCE_NETWORK,
        ),
        (
            standard::VIDEO_PACKAGE_ID,
            standard::VIDEO_SLICE_SUBTITLE_PARSE,
        ),
        (
            standard::VIDEO_PACKAGE_ID,
            standard::VIDEO_SLICE_DANMAKU_FETCH,
        ),
        (
            standard::MUSIC_PACKAGE_ID,
            standard::MUSIC_SLICE_LYRICS_PARSE,
        ),
        (standard::TEXT_EDITOR_PACKAGE_ID, "text.rich"),
        (standard::DOCUMENT_IO_PACKAGE_ID, "document.import"),
    ] {
        let package = verified_package(vec![requirement(id, &[feature], &[])]);
        assert_eq!(
            derive_tool_support(&package, &all_grants(&package), &native_ready()).unwrap_err(),
            PROVIDER_UNAVAILABLE,
            "{id}:{feature}"
        );
    }
}

#[test]
fn unknown_packages_remain_inventory_issues_not_declaration_proof() {
    let declaration = requirement("user.unbound_tool", &["fixture.read"], &[]);
    assert!(standard::validate_standard_tool_feature_declarations(&[declaration.clone()]).is_ok());
    let package = verified_package(vec![declaration.clone()]);
    assert_eq!(
        derive_tool_support(&package, &all_grants(&package), &native_ready()).unwrap_err(),
        PROVIDER_UNAVAILABLE
    );
    let mut optional = declaration;
    optional.requirement = ComponentDependencyRequirement::Optional;
    let package = verified_package(vec![
        optional,
        requirement(
            standard::COMPONENT_USER_DATA_PACKAGE_ID,
            &["user_data.read"],
            &[],
        ),
    ]);
    let support = derive_tool_support(&package, &all_grants(&package), &native_ready()).unwrap();
    assert_eq!(support.tool_requirements.len(), 1);
    assert_eq!(
        support.tool_requirements[0].package_id,
        standard::COMPONENT_USER_DATA_PACKAGE_ID
    );
    let package = verified_package(vec![requirement(
        standard::COMPONENT_USER_DATA_PACKAGE_ID,
        &[],
        &["user_data.not_implemented"],
    )]);
    assert_eq!(
        derive_tool_support(&package, &all_grants(&package), &native_ready()).unwrap_err(),
        "component.standard_tool_features_invalid"
    );
}

#[test]
fn optional_slices_and_optional_version_failures_never_block_required_tools() {
    let package = verified_package(vec![requirement(
        standard::SYSTEM_FILE_PICKER_PACKAGE_ID,
        &[standard::FILE_PICKER_SLICE_READ_BYTES],
        &[
            standard::FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE,
            standard::FILE_PICKER_SLICE_SAVE_RESOURCE_DATA,
        ],
    )]);
    let mut snapshot = native_ready();
    snapshot.workbench_assets = false;
    snapshot.resource_save = false;
    let support = derive_tool_support(&package, &all_grants(&package), &snapshot).unwrap();
    assert_eq!(
        support.tool_requirements[0].feature_slices,
        [standard::FILE_PICKER_SLICE_READ_BYTES]
    );
    assert!(
        support.tool_requirements[0]
            .optional_feature_slices
            .is_empty()
    );
    for slice in [
        standard::FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE,
        standard::FILE_PICKER_SLICE_SAVE_RESOURCE_DATA,
    ] {
        let package = verified_package(vec![requirement(
            standard::SYSTEM_FILE_PICKER_PACKAGE_ID,
            &[slice],
            &[],
        )]);
        assert_eq!(
            derive_tool_support(&package, &all_grants(&package), &snapshot).unwrap_err(),
            PROVIDER_UNAVAILABLE
        );
    }
    let mut incompatible = requirement(
        standard::COMPONENT_USER_DATA_PACKAGE_ID,
        &["user_data.read"],
        &[],
    );
    incompatible.version_requirement = ">=99.0.0".into();
    let package = verified_package(vec![incompatible.clone()]);
    assert_eq!(
        derive_tool_support(&package, &all_grants(&package), &native_ready()).unwrap_err(),
        PROVIDER_UNAVAILABLE
    );
    incompatible.requirement = ComponentDependencyRequirement::Optional;
    let package = verified_package(vec![incompatible]);
    assert!(
        derive_tool_support(&package, &all_grants(&package), &native_ready())
            .unwrap()
            .tool_requirements
            .is_empty()
    );
}

#[test]
fn workbench_pending_readiness_is_not_reported_as_missing_provider() {
    let declaration = requirement(
        standard::LLM_WORKBENCH_PACKAGE_ID,
        &[standard::LLM_WORKBENCH_SLICE_TASK_SUBMIT],
        &[],
    );
    let package = verified_package(vec![declaration.clone()]);
    for reason in [
        PROVIDER_UNAVAILABLE,
        "llm.workbench.runtime_unavailable",
        "llm.workbench.state_unavailable",
    ] {
        let mut snapshot = native_ready();
        snapshot.workbench = Err(reason);
        assert_eq!(
            derive_tool_support(&package, &all_grants(&package), &snapshot).unwrap_err(),
            reason
        );
    }
    let mut optional = declaration;
    optional.requirement = ComponentDependencyRequirement::Optional;
    let package = verified_package(vec![optional]);
    let mut snapshot = native_ready();
    snapshot.workbench = Err("llm.workbench.state_unavailable");
    assert!(
        derive_tool_support(&package, &all_grants(&package), &snapshot)
            .unwrap()
            .tool_requirements
            .is_empty()
    );
}

#[test]
fn legacy_alias_keeps_exact_consent_and_original_version_requirement() {
    let legacy = requirement(
        standard::LLM_WORKBENCH_LEGACY_PACKAGE_ID,
        &[standard::LLM_WORKBENCH_SLICE_TASK_GET],
        &[],
    );
    let package = verified_package(vec![legacy.clone()]);
    let grants = all_grants(&package);
    let support = derive_tool_support(&package, &grants, &native_ready()).unwrap();
    assert_eq!(
        support.tool_requirements[0].package_id,
        standard::LLM_WORKBENCH_LEGACY_PACKAGE_ID
    );
    let canonical_consent = vec![RuntimeFeature {
        package_id: standard::LLM_WORKBENCH_PACKAGE_ID.into(),
        feature_slice: standard::LLM_WORKBENCH_SLICE_TASK_GET.into(),
    }];
    assert_eq!(
        derive_tool_support(&package, &canonical_consent, &native_ready()).unwrap_err(),
        FEATURE_DENIED
    );
    let package = verified_package(vec![
        legacy.clone(),
        requirement(
            standard::LLM_WORKBENCH_PACKAGE_ID,
            &[standard::LLM_WORKBENCH_SLICE_TASK_GET],
            &[],
        ),
    ]);
    assert_eq!(
        derive_tool_support(&package, &all_grants(&package), &native_ready()).unwrap_err(),
        "component.standard_tool_manifest_invalid"
    );
    let mut optional_alias = legacy.clone();
    optional_alias.requirement = ComponentDependencyRequirement::Optional;
    let package = verified_package(vec![
        optional_alias,
        requirement(
            standard::LLM_WORKBENCH_PACKAGE_ID,
            &[standard::LLM_WORKBENCH_SLICE_TASK_GET],
            &[],
        ),
    ]);
    let support = derive_tool_support(&package, &canonical_consent, &native_ready()).unwrap();
    assert_eq!(support.tool_requirements.len(), 1);
    assert_eq!(
        support.tool_requirements[0].package_id,
        standard::LLM_WORKBENCH_PACKAGE_ID
    );
    let mut old_version = legacy;
    old_version.version_requirement = "^0.1.0".into();
    let package = verified_package(vec![old_version]);
    assert_eq!(
        derive_tool_support(&package, &all_grants(&package), &native_ready()).unwrap_err(),
        PROVIDER_UNAVAILABLE
    );
}

#[test]
fn annotations_and_local_media_require_the_actual_feature_combinations() {
    for (id, first, second) in [
        (
            standard::ANNOTATION_STORE_PACKAGE_ID,
            standard::ANNOTATION_STORE_SLICE_CAS,
            standard::ANNOTATION_STORE_SLICE_RECORDS,
        ),
        (
            standard::VIDEO_PACKAGE_ID,
            standard::VIDEO_SLICE_PLAYBACK,
            standard::VIDEO_SLICE_SOURCE_LOCAL,
        ),
        (
            standard::MUSIC_PACKAGE_ID,
            standard::MUSIC_SLICE_PLAYBACK,
            standard::MUSIC_SLICE_SOURCE_LOCAL,
        ),
    ] {
        let package = verified_package(vec![requirement(id, &[first], &[second])]);
        let mut grants = all_grants(&package);
        grants.retain(|grant| grant.feature_slice != second);
        assert_eq!(
            derive_tool_support(&package, &grants, &native_ready()).unwrap_err(),
            PROVIDER_UNAVAILABLE
        );
        assert_eq!(
            derive_tool_support(&package, &all_grants(&package), &native_ready())
                .unwrap()
                .tool_requirements[0]
                .declared_feature_slices()
                .count(),
            2
        );
    }
    let package = verified_package(vec![requirement(
        standard::ANNOTATION_STORE_PACKAGE_ID,
        &[standard::ANNOTATION_STORE_SLICE_RECORDS],
        &[],
    )]);
    assert!(derive_tool_support(&package, &all_grants(&package), &native_ready()).is_ok());
    for absent in ["media", "files", "realm"] {
        let package = verified_package(vec![requirement(
            standard::VIDEO_PACKAGE_ID,
            &[
                standard::VIDEO_SLICE_PLAYBACK,
                standard::VIDEO_SLICE_SOURCE_LOCAL,
            ],
            &[],
        )]);
        let mut snapshot = native_ready();
        match absent {
            "media" => snapshot.media_source = false,
            "files" => snapshot.file_picker = false,
            _ => snapshot.realm = false,
        }
        assert!(derive_tool_support(&package, &all_grants(&package), &snapshot).is_err());
    }
}

#[test]
fn task_declarations_reuse_only_the_original_component_task_adapter_and_cancel() {
    let mut author = author(vec![]);
    assert_eq!(validate_task_adapters(&author), Ok(()));
    author.task_types.push(StandardTaskTypeDeclaration {
        type_id: "user.activation_test.task.fixture".into(),
        type_version: 1,
        owner_adapter: COMPONENT_WORKBENCH_TASK_ADAPTER.into(),
        display_name: "Fixture task".into(),
        actions: vec![StandardTaskAction::Cancel],
    });
    assert_eq!(validate_task_adapters(&author), Ok(()));
    author.task_types[0].actions.push(StandardTaskAction::Pause);
    assert_eq!(
        validate_task_adapters(&author),
        Err("component.task_adapter_unavailable")
    );
    author.task_types[0].actions = vec![StandardTaskAction::Cancel];
    author.task_types[0].owner_adapter = "user.unbound_adapter".into();
    assert_eq!(
        validate_task_adapters(&author),
        Err("component.task_adapter_unavailable")
    );
}

#[test]
fn activation_rechecks_the_compiled_bootstrap_and_shared_entry_not_just_verified_closure() {
    for worker in [None, Some(true)] {
        let package = package_fixture(author(vec![]), worker, false);
        assert!(
            validate_local_activation(&package, &[], &first_install(), &owner(), &native_ready())
                .is_ok()
        );
    }
    let package = package_fixture(author(vec![]), Some(false), false);
    assert!(
        validate_local_activation(&package, &[], &first_install(), &owner(), &native_ready())
            .is_err()
    );
    let package = package_fixture(author(vec![]), None, true);
    assert_eq!(
        validate_local_activation(&package, &[], &first_install(), &owner(), &native_ready())
            .unwrap_err(),
        "component.local_bundle.shared_entry_required"
    );
}

#[test]
fn owner_and_prior_head_facts_cannot_be_rebound() {
    let owner = owner();
    assert_eq!(
        require_owner(&owner, &owner.person_id, &owner.workspace_id),
        Ok(())
    );
    assert_eq!(
        require_owner(&owner, "another-person", &owner.workspace_id),
        Err(SCOPE_CHANGED)
    );
    assert_eq!(
        require_owner(&owner, &owner.person_id, "another-workspace"),
        Err(SCOPE_CHANGED)
    );
    let package = verified_package(vec![]);
    let material = material(&package);
    let mut context = ComponentRuntimeActivationContext {
        expected: RuntimeActivationExpectation {
            source_generation: 7,
            previous_head: Some(RuntimeActivationHead {
                component_id: material.component_id.clone(),
                component_version: material.component_version.clone(),
                version_digest: material.version_digest.clone(),
                generation: 7,
                admission_state: RuntimeAdmissionState::Active,
            }),
        },
        previous_version: Some(RuntimeVersionSnapshot {
            owner: owner.clone(),
            material,
            granted_features: vec![],
            members: package.members().clone(),
        }),
    };
    assert!(validate_local_activation(&package, &[], &context, &owner, &native_ready()).is_ok());
    context.previous_version.as_mut().unwrap().owner.person_id = "another-person".into();
    assert_eq!(
        validate_local_activation(&package, &[], &context, &owner, &native_ready()).unwrap_err(),
        INVALID
    );
    context.previous_version.as_mut().unwrap().owner = owner.clone();
    context
        .previous_version
        .as_mut()
        .unwrap()
        .material
        .version_digest = "a".repeat(64);
    assert_eq!(
        validate_local_activation(&package, &[], &context, &owner, &native_ready()).unwrap_err(),
        INVALID
    );
}
