use super::*;
use yichen_contracts::{
    COMPONENT_INSTANCE_CONTRACT_VERSION, COMPONENT_RUNTIME_CONTRACT_VERSION,
    COMPONENT_RUNTIME_DESCRIPTOR_PATH, COMPONENT_RUNTIME_RENDERER_VERSION,
    COMPONENT_RUNTIME_SDK_VERSION, COMPONENT_RUNTIME_WORKER_CSP_PROFILE,
    COMPONENT_RUNTIME_WORKER_VERSION, ComponentAuthorRenderTarget, ComponentInstanceState,
    ComponentPackageKind, ComponentRuntimeArtifactDescriptor, ComponentRuntimeAssetDeclaration,
    ComponentRuntimeAssetRole, ComponentRuntimePackageMetadata, ComponentRuntimePrivateTools,
    ComponentRuntimeRenderer, ComponentRuntimeSourceFile, ComponentRuntimeWorkerExport,
    ComponentRuntimeWorkerModule, ComponentTrustLevel,
};

#[test]
fn native_instance_retirement_waits_for_original_task_and_handoff_pins() {
    let mut work = InstanceSourceWork::default();
    work.pins.insert("task".into(), "original-session".into());
    work.pins
        .insert("handoff".into(), "original-session".into());
    assert_eq!(
        work.prepare_retirement(),
        Err("component.instance_work_draining")
    );
    assert_eq!(work.require_admission(), Err(DENIED));
    work.pins.remove("task");
    assert_eq!(
        work.prepare_retirement(),
        Err("component.instance_work_draining")
    );
    work.pins.remove("handoff");
    assert_eq!(work.prepare_retirement(), Ok(()));
    assert_eq!(work.require_admission(), Err(DENIED));
}

fn owner() -> RuntimeOwnerIdentity {
    RuntimeOwnerIdentity {
        person_id: "source-person".into(),
        workspace_id: "source-workspace".into(),
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn package_fixture(version: &str, worker: Option<bool>) -> VerifiedComponentRuntimePackage {
    let original =
        serde_json::to_string(&yichen_components::system_journal_author_manifest()).unwrap();
    let mut author: ComponentAuthorManifest =
        serde_json::from_str(&original.replace("yichen.journal", "user.source_test")).unwrap();
    author.provider_id = "provider.source_test".into();
    author.component_version = version.into();
    author.trust_level = ComponentTrustLevel::TrustedLocal;
    author.content.content_tools.clear();
    author.content.document_formats = None;
    let optional = author.content.tool_requirements[0].feature_slices.remove(0);
    author.content.tool_requirements[0]
        .optional_feature_slices
        .push(optional);
    for target in &mut author.content.render_targets {
        *target = ComponentAuthorRenderTarget::TrustedLocalBundle {
            render_target_id: target.render_target_id().to_owned(),
            bundle_id: "user.source_test.bundle".into(),
            export_id: "Renderer".into(),
        };
    }
    let status = include_str!(concat!(env!("CARGO_MANIFEST_DIR"),
        "/../../../crates/yichen-components/tests/fixtures/retired-journal/schemas/instance-status.schema.json"))
        .replace("yichen.journal", "user.source_test");
    let mut members = BTreeMap::<String, Vec<u8>>::from([
        (
            "component.json".into(),
            serde_json::to_vec(&author).unwrap(),
        ),
        ("README.md".into(), b"# Source test\n".to_vec()),
        ("COMPONENT.md".into(), b"# Source contract\n".to_vec()),
        (
            author.instance_rules.status_summary.schema_ref.clone(),
            status.into_bytes(),
        ),
    ]);
    let metadata = ComponentRuntimePackageMetadata {
        schema_version: COMPONENT_RUNTIME_CONTRACT_VERSION,
        package_id: "component.user.source_test".into(),
        package_kind: ComponentPackageKind::Component,
        component_id: author.component_id.clone(),
        component_version: version.into(),
        author_manifest_file: "component.json".into(),
        runtime_descriptor_file: COMPONENT_RUNTIME_DESCRIPTOR_PATH.into(),
        contains_user_data: false,
        requires_llm_review: true,
        requires_user_confirmation: true,
    };
    members.insert(
        "manifest.json".into(),
        serde_json::to_vec(&metadata).unwrap(),
    );
    let script = b"(() => { void 0; })();\n".to_vec();
    let script_path = format!("renderers/{}.js", digest(&script));
    members.insert(script_path.clone(), script);
    let style = b".source-test { background: transparent; color: inherit; }\n".to_vec();
    let style_path = format!("renderers/{}.css", digest(&style));
    members.insert(style_path.clone(), style);
    let private_tools = worker.map(|current_template| {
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
                module_ref: "user.source_test.handlers".into(), worker_path, worker_sha256, size_bytes,
                source_graph_sha256: digest(&serde_json::to_vec(&source_files).unwrap()), source_files,
                exports: vec![ComponentRuntimeWorkerExport { package_id: "user.source_test.private".into(),
                    package_version: 1, handler_ref: "source.read".into(), host_operation: "source.read".into(), export_name: "handler".into() }],
            }],
        }
    });
    let renderers = author
        .content
        .render_targets
        .iter()
        .map(|target| ComponentRuntimeRenderer {
            render_target_id: target.render_target_id().to_owned(),
            bundle_id: "user.source_test.bundle".into(),
            export_id: "Renderer".into(),
            script_path: script_path.clone(),
            style_path: style_path.clone(),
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
        component_version: version.into(),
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

fn stored(package: &VerifiedComponentRuntimePackage) -> RuntimeVersionSnapshot {
    let material = yichen_mod_store::RuntimePackageMaterial::from_verified_members(
        package.author_manifest(),
        &package.metadata().package_id,
        package.version_digest().into(),
        package.members(),
    )
    .unwrap();
    let granted_features = material
        .requested_features
        .iter()
        .filter(|request| request.required)
        .map(|request| request.feature.clone())
        .collect();
    RuntimeVersionSnapshot {
        owner: owner(),
        material,
        granted_features,
        members: package.members().clone(),
    }
}

fn instance(version: &str) -> ComponentInstanceRecord {
    ComponentInstanceRecord {
        contract_version: COMPONENT_INSTANCE_CONTRACT_VERSION,
        instance_id: "instance-source".into(),
        component_id: "user.source_test".into(),
        component_version: version.into(),
        person_id: owner().person_id,
        workspace_id: owner().workspace_id,
        desktop_session_id: "desktop-personal".into(),
        instance_label: None,
        state: ComponentInstanceState::Active,
        revision: 1,
        created_at_unix_ms: 1,
    }
}

#[test]
fn runtime_source_catalog_binding_is_scoped_and_includes_confirmed_grants() {
    let base = ComponentCatalogBinding {
        generation: 2,
        catalog_hash: "a".repeat(64),
    };
    let package = package_fixture("0.2.0", None);
    let mut original = BTreeMap::from([(
        "user.source_test".into(),
        Arc::new(verify_source_version(&owner(), stored(&package)).unwrap()),
    )]);
    let first = bind_catalog_identity(&base, 2, &owner(), 7, &original, &BTreeMap::new()).unwrap();
    let mut other = owner();
    other.person_id = "other-person".into();
    assert_ne!(
        first,
        bind_catalog_identity(&base, 2, &other, 7, &original, &BTreeMap::new()).unwrap()
    );
    other = owner();
    other.workspace_id = "other-workspace".into();
    assert_ne!(
        first,
        bind_catalog_identity(&base, 2, &other, 7, &original, &BTreeMap::new()).unwrap()
    );
    let version = Arc::get_mut(original.get_mut("user.source_test").unwrap()).unwrap();
    version.granted_features.insert(RuntimeFeature {
        package_id: "yichen.document_io".into(),
        feature_slice: "document.export".into(),
    });
    assert_ne!(
        first,
        bind_catalog_identity(&base, 2, &owner(), 7, &original, &BTreeMap::new()).unwrap()
    );
    assert_eq!(first.generation, 9);
}

#[test]
fn runtime_source_uses_actual_owner_bytes_and_grants_not_manifest_declarations() {
    let package = package_fixture("0.2.0", None);
    let snapshot = stored(&package);
    let version = verify_source_version(&owner(), snapshot.clone()).unwrap();
    let optional = snapshot
        .material
        .requested_features
        .iter()
        .find(|request| !request.required)
        .unwrap();
    assert!(!version.permits(
        &optional.feature.package_id,
        &[&optional.feature.feature_slice]
    ));
    let required = snapshot
        .material
        .requested_features
        .iter()
        .find(|request| request.required)
        .unwrap();
    assert!(version.permits(
        &required.feature.package_id,
        &[&required.feature.feature_slice]
    ));
    assert!(
        version
            .author()
            .content
            .tool_requirements
            .iter()
            .any(|declaration| declaration
                .declared_feature_slices()
                .any(|feature| feature == optional.feature.feature_slice.as_str()))
    );
    let mut wrong_owner = snapshot.clone();
    wrong_owner.owner.person_id = "different-person".into();
    assert!(matches!(
        verify_source_version(&owner(), wrong_owner),
        Err(MISMATCH)
    ));
    let mut corrupt = snapshot.clone();
    Arc::make_mut(corrupt.members.get_mut("README.md").unwrap())[0] = b'!';
    assert!(verify_source_version(&owner(), corrupt).is_err());
    let mut forged_material = snapshot;
    forged_material.material.package_id = "different.package".into();
    assert!(verify_source_version(&owner(), forged_material).is_err());
}

#[test]
fn runtime_source_pin_rejects_cross_scope_version_digest_and_kind() {
    let package = package_fixture("0.2.0", None);
    let version = verify_source_version(&owner(), stored(&package)).unwrap();
    let record = instance("0.2.0");
    let pin = RuntimeVersionPin {
        pin_id: "pin-source".into(),
        component_id: record.component_id.clone(),
        component_version: record.component_version.clone(),
        version_digest: package.version_digest().into(),
        owner: owner(),
        kind: RuntimePinKind::Instance,
        parent_pin_id: None,
        session_ref: "host-session".into(),
        host_session_ref: "host-session".into(),
    };
    verify_pin(&pin, &record, &version).unwrap();
    let mut wrong = pin.clone();
    wrong.owner.workspace_id = "other-workspace".into();
    assert_eq!(verify_pin(&wrong, &record, &version), Err(MISMATCH));
    wrong = pin.clone();
    wrong.owner.person_id = "other-person".into();
    assert_eq!(verify_pin(&wrong, &record, &version), Err(MISMATCH));
    wrong = pin.clone();
    wrong.component_version = "0.3.0".into();
    assert_eq!(verify_pin(&wrong, &record, &version), Err(MISMATCH));
    wrong = pin.clone();
    wrong.version_digest = "b".repeat(64);
    assert_eq!(verify_pin(&wrong, &record, &version), Err(MISMATCH));
    wrong = pin;
    wrong.kind = RuntimePinKind::Task;
    assert_eq!(verify_pin(&wrong, &record, &version), Err(MISMATCH));
}

#[test]
fn runtime_source_release_replacement_preserves_original_binding_and_code_identity() {
    let old = package_fixture("0.2.0", None);
    let old_stored = stored(&old);
    let pinned = Arc::new(verify_source_version(&owner(), old_stored.clone()).unwrap());
    validate_runtime_source_transition(&old, None).unwrap();
    validate_runtime_source_transition(&old, Some(&old_stored)).unwrap();
    let mut changed = old_stored.clone();
    changed.material.version_digest = "b".repeat(64);
    assert_eq!(
        validate_runtime_source_transition(&old, Some(&changed)),
        Err("component.runtime_version_immutable")
    );
    let next = package_fixture("0.3.0", None);
    validate_runtime_source_transition(&next, Some(&old_stored))
        .expect("another release can replace code without claiming saved-data compatibility");
    let earlier = package_fixture("0.1.0", None);
    validate_runtime_source_transition(&earlier, Some(&old_stored))
        .expect("code replacement does not impose version direction");
    let mut wrong_component = old_stored.clone();
    wrong_component.material.component_id = "user.other".into();
    assert_eq!(
        validate_runtime_source_transition(&next, Some(&wrong_component)),
        Err(MISMATCH)
    );
    let mut wrong_provider = old_stored;
    wrong_provider.material.provider_id = "provider.other".into();
    assert_eq!(
        validate_runtime_source_transition(&next, Some(&wrong_provider)),
        Err(MISMATCH)
    );
    assert_eq!(pinned.author().component_version, "0.2.0");
    assert_eq!(pinned.package().version_digest(), old.version_digest());
    assert_ne!(pinned.package().version_digest(), next.version_digest());
    assert!(
        pinned
            .schema(&pinned.author().instance_rules.status_summary.schema_ref)
            .is_ok()
    );
    assert_eq!(
        pinned.schema("schemas/unknown-other-component.json"),
        Err("component.source_schema_unavailable")
    );
}

#[test]
fn runtime_source_worker_requires_current_native_template_and_explicit_absence() {
    let plain = package_fixture("0.2.0", None);
    assert!(
        PrivateToolWorkerAssets::from_verified_runtime_package(&plain)
            .unwrap()
            .is_none()
    );
    let current = package_fixture("0.2.0", Some(true));
    assert!(
        PrivateToolWorkerAssets::from_verified_runtime_package(&current)
            .unwrap()
            .is_some()
    );
    assert!(verify_source_version(&owner(), stored(&current)).is_ok());
    let package_claim_only = package_fixture("0.2.0", Some(false));
    assert!(PrivateToolWorkerAssets::from_verified_runtime_package(&package_claim_only).is_err());
    assert!(verify_source_version(&owner(), stored(&package_claim_only)).is_err());
}

fn source_head(version: &str, generation: u64) -> RuntimeHead {
    RuntimeHead {
        component_id: "user.source_test".into(),
        component_version: version.into(),
        generation,
        admission_state: RuntimeAdmissionState::Active,
        open_pins: 0,
    }
}

fn assembled(
    package: &VerifiedComponentRuntimePackage,
    generation: u64,
) -> ComponentSourceSnapshot {
    assemble_source_snapshot(
        &owner(),
        RuntimeCatalogSnapshot {
            generation,
            heads: vec![source_head(
                &package.author_manifest().component_version,
                generation,
            )],
        },
        &ComponentAuthorCatalog::default(),
        &ComponentRegistry::default(),
        |_| verify_source_version(&owner(), stored(package)),
    )
    .unwrap()
}

pub(crate) fn metadata_fixture_source(
    version: &str,
    admission_state: RuntimeAdmissionState,
    failure: Option<&'static str>,
) -> Arc<ComponentSourceSnapshot> {
    let package = package_fixture(version, None);
    let mut head = source_head(version, 7);
    head.admission_state = admission_state;
    Arc::new(
        assemble_source_snapshot(
            &owner(),
            RuntimeCatalogSnapshot {
                generation: 7,
                heads: vec![head],
            },
            &ComponentAuthorCatalog::default(),
            &ComponentRegistry::default(),
            |_| match failure {
                Some(reason) => Err(reason),
                None => verify_source_version(&owner(), stored(&package)),
            },
        )
        .unwrap(),
    )
}

fn read_cached_source(
    previous: &Arc<ComponentSourceSnapshot>,
    generation: u64,
    load: impl FnMut(&RuntimeHead) -> Result<ComponentSourceVersion, &'static str>,
) -> Arc<ComponentSourceSnapshot> {
    refresh_source_snapshot(
        &owner(),
        Some(previous),
        RuntimeCatalogSnapshot {
            generation,
            heads: previous.heads.values().cloned().collect(),
        },
        &ComponentAuthorCatalog::default(),
        &ComponentRegistry::default(),
        load,
    )
    .unwrap()
}

fn mixed_cached_source(package: &VerifiedComponentRuntimePackage) -> Arc<ComponentSourceSnapshot> {
    let mut pending = source_head("0.2.0", 7);
    pending.component_id = "user.workbench_pending".into();
    let mut denied = source_head("0.2.0", 7);
    denied.component_id = "user.permission_denied".into();
    Arc::new(
        assemble_source_snapshot(
            &owner(),
            RuntimeCatalogSnapshot {
                generation: 7,
                heads: vec![source_head("0.2.0", 7), pending, denied],
            },
            &ComponentAuthorCatalog::default(),
            &ComponentRegistry::default(),
            |head| match head.component_id.as_str() {
                "user.source_test" => verify_source_version(&owner(), stored(package)),
                "user.workbench_pending" => Err("llm.workbench.state_unavailable"),
                _ => Err("component.runtime_feature_denied"),
            },
        )
        .unwrap(),
    )
}

#[test]
fn runtime_source_same_generation_rechecks_only_exact_workbench_admission_failures() {
    for reason in [
        "llm.workbench.state_unavailable",
        "llm.workbench.runtime_unavailable",
    ] {
        let previous =
            metadata_fixture_source("0.2.0", RuntimeAdmissionState::Active, Some(reason));
        let mut calls = 0;
        let next = read_cached_source(&previous, 7, |head| {
            calls += 1;
            assert_eq!(head.component_id, "user.source_test");
            Err(reason)
        });
        assert_eq!(calls, 1);
        assert!(Arc::ptr_eq(&previous, &next));
        assert_eq!(next.source_generation, 7);
        assert_eq!(next.catalog.catalog, previous.catalog.catalog);
    }
    for reason in [
        UNAVAILABLE,
        MISMATCH,
        DENIED,
        "component.runtime_feature_denied",
        "component.native_provider_unavailable",
        "llm.workbench.private_tool.worker_assets_mismatch",
        "llm.workbench.state_unavailable.extra",
        "prefix.llm.workbench.runtime_unavailable",
    ] {
        let previous =
            metadata_fixture_source("0.2.0", RuntimeAdmissionState::Active, Some(reason));
        let next = read_cached_source(&previous, 7, |_| {
            panic!("a stable rejection must remain cached: {reason}")
        });
        assert!(Arc::ptr_eq(&previous, &next));
        assert_eq!(next.unavailable()["user.source_test"], reason);
    }
}

#[test]
fn runtime_source_workbench_recheck_preserves_success_arcs_and_permanent_failures() {
    let package = package_fixture("0.2.0", None);
    let previous = mixed_cached_source(&package);
    let original = Arc::clone(previous.active_version("user.source_test").unwrap());
    let mut calls = Vec::new();
    let next = read_cached_source(&previous, 7, |head| {
        calls.push(head.component_id.clone());
        Err("llm.workbench.runtime_unavailable")
    });
    assert_eq!(calls, ["user.workbench_pending"]);
    assert!(Arc::ptr_eq(
        &original,
        next.active_version("user.source_test").unwrap()
    ));
    assert_eq!(
        next.unavailable()["user.permission_denied"],
        "component.runtime_feature_denied"
    );
    assert_eq!(
        next.unavailable()["user.workbench_pending"],
        "llm.workbench.runtime_unavailable"
    );
    assert_eq!(next.source_generation, previous.source_generation);
    assert_eq!(next.heads, previous.heads);
    let stopped = read_cached_source(&next, 7, |head| {
        assert_eq!(head.component_id, "user.workbench_pending");
        Err(DENIED)
    });
    let cached = read_cached_source(&stopped, 7, |_| {
        panic!("a new permanent denial must not become a retry loop")
    });
    assert!(Arc::ptr_eq(&stopped, &cached));
    assert!(Arc::ptr_eq(
        &original,
        cached.active_version("user.source_test").unwrap()
    ));
}

#[test]
fn runtime_source_workbench_recovery_is_cached_after_one_normal_read() {
    let package = package_fixture("0.2.0", None);
    for reason in [
        "llm.workbench.state_unavailable",
        "llm.workbench.runtime_unavailable",
    ] {
        let previous =
            metadata_fixture_source("0.2.0", RuntimeAdmissionState::Active, Some(reason));
        let mut calls = 0;
        let recovered = read_cached_source(&previous, 7, |_| {
            calls += 1;
            verify_source_version(&owner(), stored(&package))
        });
        assert_eq!(calls, 1);
        assert!(recovered.unavailable().is_empty());
        assert!(recovered.active_version("user.source_test").is_ok());
        assert_eq!(recovered.source_generation, 7);
        assert_ne!(recovered.catalog.catalog, previous.catalog.catalog);
        let original = Arc::clone(recovered.active_version("user.source_test").unwrap());
        let cached = read_cached_source(&recovered, 7, |_| {
            panic!("a recovered successful source must use its original cache")
        });
        assert!(Arc::ptr_eq(&recovered, &cached));
        assert!(Arc::ptr_eq(
            &original,
            cached.active_version("user.source_test").unwrap()
        ));
    }
}

#[test]
fn runtime_source_generation_change_still_reloads_the_full_source() {
    let package = package_fixture("0.2.0", None);
    let previous = mixed_cached_source(&package);
    let mut calls = Vec::new();
    let next = read_cached_source(&previous, 8, |head| {
        calls.push(head.component_id.clone());
        match head.component_id.as_str() {
            "user.source_test" => verify_source_version(&owner(), stored(&package)),
            _ => Err(DENIED),
        }
    });
    calls.sort();
    assert_eq!(
        calls,
        [
            "user.permission_denied",
            "user.source_test",
            "user.workbench_pending"
        ]
    );
    assert_eq!(next.source_generation, 8);
    assert!(!Arc::ptr_eq(&previous, &next));
    assert_eq!(next.unavailable()["user.permission_denied"], DENIED);
}

#[test]
fn runtime_source_confirmed_absence_requires_original_complete_head_evidence() {
    for state in [
        RuntimeAdmissionState::Active,
        RuntimeAdmissionState::DrainingDisable,
        RuntimeAdmissionState::DrainingUninstall,
        RuntimeAdmissionState::Disabled,
    ] {
        let source = metadata_fixture_source("0.2.0", state, None);
        assert!(!source.is_confirmed_absent("user.source_test"));
        assert!(source.is_confirmed_absent("user.never_installed"));
    }
    let removed = metadata_fixture_source("0.2.0", RuntimeAdmissionState::Uninstalled, None);
    assert!(removed.is_confirmed_absent("user.source_test"));

    for failure in [
        UNAVAILABLE,
        MISMATCH,
        "component.native_provider_unavailable",
        "component.unknown_source_state",
    ] {
        let source = metadata_fixture_source("0.2.0", RuntimeAdmissionState::Active, Some(failure));
        assert!(source.catalog().components.is_empty());
        assert_eq!(source.unavailable()["user.source_test"], failure);
        assert!(!source.is_confirmed_absent("user.source_test"));
    }
    let removed_with_unavailable_bytes = metadata_fixture_source(
        "0.2.0",
        RuntimeAdmissionState::Uninstalled,
        Some(UNAVAILABLE),
    );
    assert!(removed_with_unavailable_bytes.is_confirmed_absent("user.source_test"));
}

#[test]
fn runtime_source_composite_publication_never_rebinds_the_original_arc() {
    let old_package = package_fixture("0.2.0", None);
    let next_package = package_fixture("0.3.0", Some(true));
    let original = Arc::new(assembled(&old_package, 7));
    let published = RwLock::new(Arc::clone(&original));
    let held_version = Arc::clone(original.active_version("user.source_test").unwrap());
    let next = Arc::new(assembled(&next_package, 8));
    *published.write().unwrap() = Arc::clone(&next);
    let current = Arc::clone(&published.read().unwrap());
    for (source, expected_version, expected_digest) in [
        (&original, "0.2.0", old_package.version_digest()),
        (&current, "0.3.0", next_package.version_digest()),
    ] {
        let version = source.active_version("user.source_test").unwrap();
        assert_eq!(
            source
                .authors
                .manifest("user.source_test")
                .unwrap()
                .component_version,
            expected_version
        );
        let raw = source.registry.snapshot().unwrap();
        assert_eq!(
            source
                .registry
                .resolve(&raw.catalog, "user.source_test")
                .unwrap()
                .manifest
                .component_version,
            expected_version
        );
        assert_eq!(
            source.catalog().components[0].component_version,
            expected_version
        );
        assert_eq!(version.package().version_digest(), expected_digest);
        assert!(
            version
                .schema(&version.author().instance_rules.status_summary.schema_ref)
                .is_ok()
        );
    }
    assert_eq!(
        held_version.package().version_digest(),
        old_package.version_digest()
    );
    assert!(held_version.worker_assets().is_none());
    assert!(
        current
            .active_version("user.source_test")
            .unwrap()
            .worker_assets()
            .is_some()
    );
}

#[test]
fn runtime_source_one_unavailable_package_does_not_publish_unverified_entries() {
    let package = package_fixture("0.2.0", None);
    let mut unavailable = source_head("0.2.0", 7);
    unavailable.component_id = "user.unavailable".into();
    let source = assemble_source_snapshot(
        &owner(),
        RuntimeCatalogSnapshot {
            generation: 7,
            heads: vec![source_head("0.2.0", 7), unavailable],
        },
        &ComponentAuthorCatalog::default(),
        &ComponentRegistry::default(),
        |head| {
            if head.component_id == "user.unavailable" {
                Err("component.native_provider_unavailable")
            } else {
                verify_source_version(&owner(), stored(&package))
            }
        },
    )
    .unwrap();
    assert_eq!(source.catalog().components.len(), 1);
    assert!(source.authors.manifest("user.unavailable").is_none());
    assert_eq!(
        source.unavailable()["user.unavailable"],
        "component.native_provider_unavailable"
    );
    assert!(matches!(
        source.active_version("user.unavailable"),
        Err("component.native_provider_unavailable")
    ));
    assert!(source.active_version("user.source_test").is_ok());
    let wrong_scope = assemble_source_snapshot(
        &RuntimeOwnerIdentity {
            person_id: "other-person".into(),
            ..owner()
        },
        RuntimeCatalogSnapshot {
            generation: 7,
            heads: vec![source_head("0.2.0", 7)],
        },
        &ComponentAuthorCatalog::default(),
        &ComponentRegistry::default(),
        |_| verify_source_version(&owner(), stored(&package)),
    )
    .unwrap();
    assert!(wrong_scope.catalog().components.is_empty());
    assert_eq!(wrong_scope.unavailable()["user.source_test"], MISMATCH);
}

#[test]
fn runtime_source_pin_uncertainty_reads_only_the_original_live_full_receipt() {
    use yichen_mod_store::{RuntimePinLifecycle, RuntimePinSnapshot};
    let expected = RuntimeVersionPin {
        pin_id: "original-pin".into(),
        component_id: "user.source_test".into(),
        component_version: "0.2.0".into(),
        version_digest: "a".repeat(64),
        owner: owner(),
        kind: RuntimePinKind::Task,
        parent_pin_id: Some("original-instance-pin".into()),
        session_ref: "original-workbench-session".into(),
        host_session_ref: "original-host-session".into(),
    };
    let observed = |pin, lifecycle| Some(RuntimePinSnapshot { pin, lifecycle });
    assert_eq!(
        reconcile_pin_readback(
            &expected,
            observed(expected.clone(), RuntimePinLifecycle::Live)
        ),
        Ok(expected.clone())
    );
    assert_eq!(
        reconcile_pin_readback(&expected, None),
        Err("component.source_effect_uncertain")
    );
    for lifecycle in [
        RuntimePinLifecycle::Finalized,
        RuntimePinLifecycle::AbandonedUnknown,
    ] {
        assert_eq!(
            reconcile_pin_readback(&expected, observed(expected.clone(), lifecycle)),
            Err("component.source_effect_uncertain")
        );
    }
    let mut mismatched = Vec::new();
    let mut pin = expected.clone();
    pin.pin_id = "new-id".into();
    mismatched.push(pin);
    let mut pin = expected.clone();
    pin.component_id = "user.other".into();
    mismatched.push(pin);
    let mut pin = expected.clone();
    pin.component_version = "0.3.0".into();
    mismatched.push(pin);
    let mut pin = expected.clone();
    pin.version_digest = "b".repeat(64);
    mismatched.push(pin);
    let mut pin = expected.clone();
    pin.owner.person_id = "other-person".into();
    mismatched.push(pin);
    let mut pin = expected.clone();
    pin.owner.workspace_id = "other-workspace".into();
    mismatched.push(pin);
    let mut pin = expected.clone();
    pin.kind = RuntimePinKind::Handoff;
    mismatched.push(pin);
    let mut pin = expected.clone();
    pin.parent_pin_id = Some("new-parent".into());
    mismatched.push(pin);
    let mut pin = expected.clone();
    pin.session_ref = "new-workbench-session".into();
    mismatched.push(pin);
    let mut pin = expected.clone();
    pin.host_session_ref = "new-host-session".into();
    mismatched.push(pin);
    for pin in mismatched {
        assert_eq!(
            reconcile_pin_readback(&expected, observed(pin, RuntimePinLifecycle::Live)),
            Err("component.source_effect_uncertain")
        );
    }
}

#[test]
fn u54_unused_source_return_requires_the_exact_task_and_handoff_parent_chain() {
    let instance = RuntimeVersionPin {
        pin_id: "u54-instance-pin".into(),
        component_id: "user.source_test".into(),
        component_version: "0.2.0".into(),
        version_digest: "a".repeat(64),
        owner: owner(),
        kind: RuntimePinKind::Instance,
        parent_pin_id: None,
        session_ref: "original-instance".into(),
        host_session_ref: "original-host".into(),
    };
    let task = RuntimeVersionPin {
        pin_id: "u54-task-pin".into(),
        kind: RuntimePinKind::Task,
        parent_pin_id: Some(instance.pin_id.clone()),
        session_ref: "original-workbench".into(),
        ..instance.clone()
    };
    let handoff = RuntimeVersionPin {
        pin_id: "u54-handoff-pin".into(),
        kind: RuntimePinKind::Handoff,
        parent_pin_id: Some(task.pin_id.clone()),
        ..task.clone()
    };
    assert!(source_pin_parent_matches(
        &task,
        RuntimePinKind::Task,
        &instance,
        RuntimePinKind::Instance
    ));
    assert!(source_pin_parent_matches(
        &handoff,
        RuntimePinKind::Handoff,
        &task,
        RuntimePinKind::Task
    ));
    for (child, kind, parent, parent_kind) in [
        (
            &task,
            RuntimePinKind::Task,
            &instance,
            RuntimePinKind::Instance,
        ),
        (
            &handoff,
            RuntimePinKind::Handoff,
            &task,
            RuntimePinKind::Task,
        ),
    ] {
        let mut wrong = Vec::new();
        let mut pin = child.clone();
        pin.kind = RuntimePinKind::Instance;
        wrong.push(pin);
        let mut pin = child.clone();
        pin.parent_pin_id = Some("foreign-parent".into());
        wrong.push(pin);
        let mut pin = child.clone();
        pin.owner.person_id = "foreign-person".into();
        wrong.push(pin);
        let mut pin = child.clone();
        pin.owner.workspace_id = "foreign-workspace".into();
        wrong.push(pin);
        let mut pin = child.clone();
        pin.component_id = "user.foreign".into();
        wrong.push(pin);
        let mut pin = child.clone();
        pin.component_version = "0.3.0".into();
        wrong.push(pin);
        let mut pin = child.clone();
        pin.version_digest = "b".repeat(64);
        wrong.push(pin);
        let mut pin = child.clone();
        pin.host_session_ref = "foreign-host".into();
        wrong.push(pin);
        for pin in wrong {
            assert!(!source_pin_parent_matches(&pin, kind, parent, parent_kind));
        }
        let mut wrong_parent = parent.clone();
        wrong_parent.kind = RuntimePinKind::Handoff;
        assert!(!source_pin_parent_matches(
            child,
            kind,
            &wrong_parent,
            parent_kind
        ));
    }
    let mut wrong_handoff = handoff;
    wrong_handoff.session_ref = "foreign-workbench".into();
    assert!(!source_pin_parent_matches(
        &wrong_handoff,
        RuntimePinKind::Handoff,
        &task,
        RuntimePinKind::Task
    ));
}
