use super::*;
use yichen_contracts::{
    COMPONENT_PACKAGE_MAX_FILE_BYTES, COMPONENT_PACKAGE_MAX_FILES,
    COMPONENT_RUNTIME_RENDERER_VERSION, COMPONENT_RUNTIME_SDK_VERSION,
    COMPONENT_RUNTIME_WORKER_CSP_PROFILE, COMPONENT_RUNTIME_WORKER_VERSION, ComponentPackageFile,
    ComponentRuntimePrivateTools, ComponentRuntimeRenderer, ComponentRuntimeSourceFile,
    ComponentRuntimeWorkerExport, ComponentRuntimeWorkerModule,
};

fn fixture(with_worker: bool) -> Vec<ComponentRuntimePackageMember> {
    let source = serde_json::to_string(&crate::system_journal_author_manifest()).unwrap();
    let mut manifest: ComponentAuthorManifest =
        serde_json::from_str(&source.replace("yichen.journal", "user.runtime_sample")).unwrap();
    manifest.trust_level = ComponentTrustLevel::TrustedLocal;
    manifest.content.render_targets = manifest
        .content
        .render_targets
        .iter()
        .map(|target| ComponentAuthorRenderTarget::TrustedLocalBundle {
            render_target_id: target.render_target_id().to_owned(),
            bundle_id: "user.runtime_sample.bundle".to_owned(),
            export_id: "Renderer".to_owned(),
        })
        .collect();
    let mut members = vec![
        member("component.json", serde_json::to_vec(&manifest).unwrap()),
        member("README.md", b"# Runtime sample\n".to_vec()),
        member("COMPONENT.md", b"# Component contract\n".to_vec()),
    ];
    for ((_, path), schema) in crate::test_fixtures::journal_schema_values() {
        members.push(member(&path, serde_json::to_vec(&schema).unwrap()));
    }
    let metadata = ComponentRuntimePackageMetadata {
        schema_version: COMPONENT_RUNTIME_CONTRACT_VERSION,
        package_id: "component.user.runtime_sample.0_1_0".to_owned(),
        package_kind: ComponentPackageKind::Component,
        component_id: manifest.component_id.clone(),
        component_version: manifest.component_version.clone(),
        author_manifest_file: "component.json".to_owned(),
        runtime_descriptor_file: COMPONENT_RUNTIME_DESCRIPTOR_PATH.to_owned(),
        contains_user_data: false,
        requires_llm_review: true,
        requires_user_confirmation: true,
    };
    members.push(member(
        "manifest.json",
        serde_json::to_vec(&metadata).unwrap(),
    ));
    let script = b"(() => { void 0; })();\n".to_vec();
    let script_path = format!("renderers/{}.js", sha256(&script));
    let style = b".runtime-sample { background: transparent; color: inherit; }\n".to_vec();
    let style_path = format!("renderers/{}.css", sha256(&style));
    members.push(member(&script_path, script));
    members.push(member(&style_path, style));
    let private_tools = with_worker.then(|| {
        let prefix = b"(() => {\n".to_vec();
        let suffix = b"\n})();\n".to_vec();
        let worker = [
            prefix.clone(),
            b"const handler = () => null;".to_vec(),
            suffix.clone(),
        ]
        .concat();
        let worker_sha256 = sha256(&worker);
        let worker_path = format!("assets/private-tool-workers/{worker_sha256}.js");
        let size_bytes = worker.len() as u64;
        members.push(member(
            "assets/private-tool-workers/bootstrap-prefix.js.txt",
            prefix,
        ));
        members.push(member(
            "assets/private-tool-workers/bootstrap-suffix.js.txt",
            suffix,
        ));
        members.push(member(&worker_path, worker));
        let source_files = vec![ComponentRuntimeSourceFile {
            path: "package/frontend/handler.ts".to_owned(),
            sha256: "a".repeat(64),
        }];
        ComponentRuntimePrivateTools {
            runtime_version: COMPONENT_RUNTIME_WORKER_VERSION.to_owned(),
            csp_profile: COMPONENT_RUNTIME_WORKER_CSP_PROFILE.to_owned(),
            bootstrap_prefix_path: "assets/private-tool-workers/bootstrap-prefix.js.txt".to_owned(),
            bootstrap_suffix_path: "assets/private-tool-workers/bootstrap-suffix.js.txt".to_owned(),
            modules: vec![ComponentRuntimeWorkerModule {
                module_ref: "user.runtime_sample.handlers".to_owned(),
                worker_path,
                worker_sha256,
                size_bytes,
                source_graph_sha256: sha256(&serde_json::to_vec(&source_files).unwrap()),
                source_files,
                exports: vec![ComponentRuntimeWorkerExport {
                    package_id: "user.runtime_sample.private".to_owned(),
                    package_version: 1,
                    handler_ref: "sample.read".to_owned(),
                    host_operation: "sample.read".to_owned(),
                    export_name: "handler".to_owned(),
                }],
            }],
        }
    });
    let renderers = manifest
        .content
        .render_targets
        .iter()
        .map(|target| ComponentRuntimeRenderer {
            render_target_id: target.render_target_id().to_owned(),
            bundle_id: "user.runtime_sample.bundle".to_owned(),
            export_id: "Renderer".to_owned(),
            script_path: script_path.clone(),
            style_path: style_path.clone(),
        })
        .collect();
    let assets = members
        .iter()
        .map(|member| declaration(&member.path, &member.bytes))
        .collect();
    let descriptor = ComponentRuntimeArtifactDescriptor {
        schema_version: COMPONENT_RUNTIME_CONTRACT_VERSION,
        sdk_version: COMPONENT_RUNTIME_SDK_VERSION.to_owned(),
        renderer_runtime_version: COMPONENT_RUNTIME_RENDERER_VERSION.to_owned(),
        package_id: metadata.package_id,
        component_id: manifest.component_id,
        component_version: manifest.component_version,
        provider_id: manifest.provider_id,
        author_manifest_path: "component.json".to_owned(),
        renderers,
        private_tools,
        assets,
    };
    members.push(member(
        COMPONENT_RUNTIME_DESCRIPTOR_PATH,
        serde_json::to_vec(&descriptor).unwrap(),
    ));
    members
}

fn member(path: &str, bytes: Vec<u8>) -> ComponentRuntimePackageMember {
    ComponentRuntimePackageMember {
        path: path.to_owned(),
        bytes,
    }
}

fn declaration(path: &str, bytes: &[u8]) -> ComponentRuntimeAssetDeclaration {
    use ComponentRuntimeAssetRole as Role;
    let (role, mime) = match path {
        "component.json" => (Role::AuthorManifest, "application/json"),
        "manifest.json" => (Role::PackageManifest, "application/json"),
        "README.md" | "COMPONENT.md" => (Role::Documentation, "text/markdown"),
        path if path.starts_with("schemas/") => (Role::Schema, "application/json"),
        path if path.starts_with("renderers/") && path.ends_with(".js") => {
            (Role::RendererScript, "text/javascript")
        }
        path if path.starts_with("renderers/") => (Role::RendererStyle, "text/css"),
        path if path.ends_with(".js.txt") => (Role::PrivateToolBootstrap, "text/plain"),
        path if path.starts_with("assets/private-tool-workers/") => {
            (Role::PrivateToolWorker, "text/javascript")
        }
        _ => panic!("unknown fixture path"),
    };
    ComponentRuntimeAssetDeclaration {
        path: path.to_owned(),
        role,
        mime: mime.to_owned(),
        sha256: sha256(bytes),
        size_bytes: bytes.len() as u64,
    }
}

fn edit_descriptor(
    members: &mut [ComponentRuntimePackageMember],
    edit: impl FnOnce(&mut ComponentRuntimeArtifactDescriptor),
) {
    let bytes = &mut members
        .iter_mut()
        .find(|member| member.path == COMPONENT_RUNTIME_DESCRIPTOR_PATH)
        .unwrap()
        .bytes;
    let mut descriptor = serde_json::from_slice(bytes).unwrap();
    edit(&mut descriptor);
    *bytes = serde_json::to_vec(&descriptor).unwrap();
}

fn replace_metadata_member(
    members: &mut [ComponentRuntimePackageMember],
    path: &str,
    bytes: Vec<u8>,
) {
    members
        .iter_mut()
        .find(|member| member.path == path)
        .unwrap()
        .bytes = bytes.clone();
    edit_descriptor(members, |descriptor| {
        let asset = descriptor
            .assets
            .iter_mut()
            .find(|asset| asset.path == path)
            .unwrap();
        asset.sha256 = sha256(&bytes);
        asset.size_bytes = bytes.len() as u64;
    });
}

fn rejection(members: Vec<ComponentRuntimePackageMember>) -> ComponentRuntimePackageErrorKind {
    validate_component_runtime_package(members)
        .unwrap_err()
        .kind()
}

#[test]
fn runtime_package_keeps_unknown_component_identity_and_exact_cold_members() {
    let members = fixture(true);
    let verified = validate_component_runtime_package(members.clone()).unwrap();
    assert_eq!(
        verified.author_manifest().component_id,
        "user.runtime_sample"
    );
    assert_eq!(verified.members().len(), members.len());
    assert_eq!(
        verified
            .descriptor()
            .private_tools
            .as_ref()
            .unwrap()
            .modules
            .len(),
        1
    );
    assert!(verified.asset(COMPONENT_RUNTIME_DESCRIPTOR_PATH).is_some());
    assert!(verified.asset("renderers/not-declared.js").is_none());
    let cold = verified
        .members()
        .iter()
        .map(|(path, bytes)| member(path, bytes.to_vec()))
        .collect::<Vec<_>>();
    assert_eq!(
        validate_component_runtime_package(cold)
            .unwrap()
            .version_digest(),
        verified.version_digest()
    );
    assert_eq!(
        validate_component_runtime_package(members.into_iter().rev())
            .unwrap()
            .version_digest(),
        verified.version_digest()
    );
}

#[test]
fn runtime_package_checks_actual_bytes_not_only_declared_hashes() {
    let mut members = fixture(false);
    members
        .iter_mut()
        .find(|member| member.path.starts_with("renderers/") && member.path.ends_with(".js"))
        .unwrap()
        .bytes
        .push(b'!');
    assert_eq!(
        rejection(members),
        ComponentRuntimePackageErrorKind::AssetMismatch
    );
}

#[test]
fn runtime_package_rejects_extra_case_aliases_path_escapes_and_file_directory_collisions() {
    for path in [
        "Component.json",
        "../escape.js",
        "schemas",
        "unclaimed.js",
        "native.dll",
    ] {
        let mut members = fixture(false);
        members.push(member(path, b"not accepted".to_vec()));
        assert!(
            validate_component_runtime_package(members).is_err(),
            "{path}"
        );
    }
}

#[test]
fn runtime_package_refuses_missing_schema_and_external_schema_fetches() {
    let mut members = fixture(false);
    let path = "schemas/instance-status.schema.json";
    members.retain(|member| member.path != path);
    edit_descriptor(&mut members, |descriptor| {
        descriptor.assets.retain(|asset| asset.path != path)
    });
    assert_eq!(
        rejection(members),
        ComponentRuntimePackageErrorKind::SchemaInvalid
    );
    let mut members = fixture(false);
    replace_metadata_member(
        &mut members,
        "schemas/document-inspect.input.schema.json",
        br##"{"$ref":"https://example.invalid/remote.json"}"##.to_vec(),
    );
    assert_eq!(
        rejection(members),
        ComponentRuntimePackageErrorKind::SchemaInvalid
    );
}

#[test]
fn runtime_package_does_not_silently_disable_review_or_user_confirmation() {
    for key in ["requires_llm_review", "requires_user_confirmation"] {
        let mut members = fixture(false);
        let original = &members
            .iter()
            .find(|member| member.path == "manifest.json")
            .unwrap()
            .bytes;
        let mut metadata: Value = serde_json::from_slice(original).unwrap();
        metadata[key] = Value::Bool(false);
        replace_metadata_member(
            &mut members,
            "manifest.json",
            serde_json::to_vec(&metadata).unwrap(),
        );
        assert_eq!(
            rejection(members),
            ComponentRuntimePackageErrorKind::MetadataInvalid
        );
    }
}

#[test]
fn runtime_package_requires_exact_manifest_renderer_and_provider_binding() {
    let mut members = fixture(false);
    edit_descriptor(&mut members, |descriptor| {
        descriptor.provider_id = "another.provider".to_owned()
    });
    assert_eq!(
        rejection(members),
        ComponentRuntimePackageErrorKind::ManifestInvalid
    );
    let mut members = fixture(false);
    edit_descriptor(&mut members, |descriptor| {
        descriptor.renderers[0].export_id = "WrongRenderer".to_owned()
    });
    assert_eq!(
        rejection(members),
        ComponentRuntimePackageErrorKind::RendererMismatch
    );
}

#[test]
fn runtime_package_rejects_wrong_worker_graph_bootstrap_and_ambiguous_bindings() {
    let mut members = fixture(true);
    edit_descriptor(&mut members, |descriptor| {
        descriptor.private_tools.as_mut().unwrap().modules[0].source_graph_sha256 = "b".repeat(64)
    });
    assert_eq!(
        rejection(members),
        ComponentRuntimePackageErrorKind::WorkerMismatch
    );
    let mut members = fixture(true);
    replace_metadata_member(
        &mut members,
        "assets/private-tool-workers/bootstrap-prefix.js.txt",
        b"a different prefix\n".to_vec(),
    );
    assert_eq!(
        rejection(members),
        ComponentRuntimePackageErrorKind::WorkerBootstrapMismatch
    );
    let mut members = fixture(true);
    edit_descriptor(&mut members, |descriptor| {
        let exports = &mut descriptor.private_tools.as_mut().unwrap().modules[0].exports;
        exports.push(exports[0].clone());
    });
    assert_eq!(
        rejection(members),
        ComponentRuntimePackageErrorKind::DescriptorInvalid
    );
}

#[test]
fn runtime_package_preserves_source_draft_limits_instead_of_widening_them() {
    assert_eq!(COMPONENT_PACKAGE_MAX_FILES, 64);
    assert_eq!(COMPONENT_PACKAGE_MAX_FILE_BYTES, 262_144);
    assert!(
        ComponentPackageFile {
            path: "frontend/large.js".to_owned(),
            content: "x".repeat(COMPONENT_PACKAGE_MAX_FILE_BYTES + 1),
        }
        .validate()
        .is_err()
    );
    let mut members = fixture(false);
    members.push(member(
        "oversized.js",
        vec![b'x'; COMPONENT_RUNTIME_MAX_CODE_BYTES + 1],
    ));
    assert_eq!(
        rejection(members),
        ComponentRuntimePackageErrorKind::BudgetExceeded
    );
}
