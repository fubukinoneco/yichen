use super::*;
use serde_json::{Value, json};

struct Fixture {
    files: BTreeMap<String, Vec<u8>>,
    worker_path: String,
}

fn binding() -> PrivateToolBinding {
    PrivateToolBinding {
        package_id: "fixture.domain".to_owned(),
        package_version: 3,
        package_digest: "a".repeat(64),
        handler_ref: "fixture.update".to_owned(),
        host_operation: "llm.workbench.tool_packages.call".to_owned(),
        max_result_bytes: 65536,
    }
}

impl Fixture {
    fn add_module_readonly(
        &mut self,
        module_id: &str,
        module_ref: &str,
        bindings: &[PrivateToolBinding],
    ) -> String {
        let mut worker = TRUSTED_MODULE_READONLY_PREFIX.to_vec();
        worker.extend_from_slice(b"\nmodule.exports.run = function () { return { status: 'succeeded', disposition: 'read', result: null, error: null, retryable: false, retry_after_unix_ms: null }; };\n");
        worker.extend_from_slice(TRUSTED_MODULE_READONLY_SUFFIX);
        let hash = sha256(&worker);
        let path = format!("{WORKER_PATH_PREFIX}{hash}.js");
        let sources = json!([{"path": format!("tool_packages/modules/{module_id}/frontend/fixture.ts"), "sha256": "f".repeat(64)}]);
        let exports = bindings.iter().map(|binding| json!({
            "package_id": binding.package_id, "package_version": binding.package_version,
            "handler_ref": binding.handler_ref, "host_operation": binding.host_operation, "export_name": "run",
        })).collect::<Vec<_>>();
        let catalog = json!({
            "schema_version": 1, "runtime_version": PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME,
            "csp_profile": PRIVATE_TOOL_WORKER_CSP_PROFILE,
            "bootstrap_prefix": {"path": MODULE_READONLY_PREFIX_PATH, "sha256": sha256(TRUSTED_MODULE_READONLY_PREFIX), "size_bytes": TRUSTED_MODULE_READONLY_PREFIX.len()},
            "bootstrap_suffix": {"path": MODULE_READONLY_SUFFIX_PATH, "sha256": sha256(TRUSTED_MODULE_READONLY_SUFFIX), "size_bytes": TRUSTED_MODULE_READONLY_SUFFIX.len()},
            "modules": [{"module_id": module_id, "module_ref": module_ref,
                "worker_path": path, "worker_sha256": hash, "size_bytes": worker.len(),
                "source_graph_sha256": sha256(&serde_json::to_vec(&sources).unwrap()), "source_files": sources, "exports": exports}]
        });
        self.files.insert(
            MODULE_READONLY_CATALOG_PATH.to_owned(),
            serde_json::to_vec(&catalog).unwrap(),
        );
        self.files.insert(
            MODULE_READONLY_PREFIX_PATH.to_owned(),
            TRUSTED_MODULE_READONLY_PREFIX.to_vec(),
        );
        self.files.insert(
            MODULE_READONLY_SUFFIX_PATH.to_owned(),
            TRUSTED_MODULE_READONLY_SUFFIX.to_vec(),
        );
        self.files.insert(path.clone(), worker);
        path
    }

    fn new() -> Self {
        let mut worker = TRUSTED_PREFIX.to_vec();
        worker.extend_from_slice(b"\nmodule.exports.run = function () { return { status: 'succeeded', disposition: 'applied', result: null, error: null, retryable: false, retry_after_unix_ms: null }; };\n");
        worker.extend_from_slice(TRUSTED_SUFFIX);
        let worker_sha256 = sha256(&worker);
        let worker_path = format!("{WORKER_PATH_PREFIX}{worker_sha256}.js");
        let source_files =
            json!([{"path": "components/system/fixture.domain/tool.ts", "sha256": "f".repeat(64)}]);
        let catalog = json!({
            "schema_version": 1, "runtime_version": PRIVATE_TOOL_WORKER_RUNTIME,
            "csp_profile": PRIVATE_TOOL_WORKER_CSP_PROFILE,
            "bootstrap_prefix": {"path": PREFIX_PATH, "sha256": sha256(TRUSTED_PREFIX), "size_bytes": TRUSTED_PREFIX.len()},
            "bootstrap_suffix": {"path": SUFFIX_PATH, "sha256": sha256(TRUSTED_SUFFIX), "size_bytes": TRUSTED_SUFFIX.len()},
            "modules": [{"component_id": "fixture.domain", "module_ref": "fixture.domain.tools",
                "worker_path": worker_path, "worker_sha256": worker_sha256, "size_bytes": worker.len(),
                "source_graph_sha256": sha256(&serde_json::to_vec(&source_files).unwrap()), "source_files": source_files,
                "exports": [{"package_id": "fixture.domain", "package_version": 3, "handler_ref": "fixture.update",
                    "host_operation": "llm.workbench.tool_packages.call", "export_name": "run"}]}]
        });
        let files = BTreeMap::from([
            (
                CATALOG_PATH.to_owned(),
                serde_json::to_vec(&catalog).unwrap(),
            ),
            (PREFIX_PATH.to_owned(), TRUSTED_PREFIX.to_vec()),
            (SUFFIX_PATH.to_owned(), TRUSTED_SUFFIX.to_vec()),
            (worker_path.clone(), worker),
            (
                "index.html".to_owned(),
                b"<html>ordinary application</html>".to_vec(),
            ),
        ]);
        Self { files, worker_path }
    }

    fn catalog(&self) -> Value {
        serde_json::from_slice(&self.files[CATALOG_PATH]).unwrap()
    }
    fn set_catalog(&mut self, value: Value) {
        self.files
            .insert(CATALOG_PATH.to_owned(), serde_json::to_vec(&value).unwrap());
    }
    fn load(&self) -> Result<PrivateToolWorkerAssets, &'static str> {
        PrivateToolWorkerAssets::load_with(|path| self.files.get(path).cloned())
    }
    fn replace_worker_and_declaration(&mut self, bytes: Vec<u8>) {
        let mut catalog = self.catalog();
        let hash = sha256(&bytes);
        let path = format!("{WORKER_PATH_PREFIX}{hash}.js");
        catalog["modules"][0]["worker_path"] = json!(path);
        catalog["modules"][0]["worker_sha256"] = json!(hash);
        catalog["modules"][0]["size_bytes"] = json!(bytes.len());
        self.files.remove(&self.worker_path);
        self.files.insert(path.clone(), bytes);
        self.worker_path = path;
        self.set_catalog(catalog);
    }
    fn request(&self) -> Request<Vec<u8>> {
        Request::builder()
            .uri(format!("tauri://localhost/{}", self.worker_path))
            .body(Vec::new())
            .unwrap()
    }
    fn response(&self) -> Response<Cow<'static, [u8]>> {
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/javascript")
            .header(
                header::CONTENT_SECURITY_POLICY,
                "default-src 'self'; connect-src *",
            )
            .body(Cow::Owned(self.files[&self.worker_path].clone()))
            .unwrap()
    }
}

impl DesktopPrivateToolWorkerAssets {
    /// Test-only bytes pass through the production verifier; no direct seal constructor.
    pub(crate) fn module_readonly_test_assets(
        module_id: &str,
        module_ref: &str,
        bindings: &[PrivateToolBinding],
    ) -> Self {
        let mut fixture = Fixture::new();
        fixture.add_module_readonly(module_id, module_ref, bindings);
        Self {
            assets: Some(Arc::new(fixture.load().unwrap())),
            unavailable_reason: None,
        }
    }
}

#[test]
fn module_readonly_seal_is_distinct_from_component_even_with_identical_owner_id_and_ref() {
    let mut fixture = Fixture::new();
    let path = fixture.add_module_readonly("fixture.domain", "fixture.domain.tools", &[binding()]);
    let assets = fixture.load().unwrap();
    let component = assets
        .module_profile("fixture.domain", "fixture.domain.tools", &[binding()])
        .unwrap();
    let readonly = assets
        .module_readonly_profile("fixture.domain", "fixture.domain.tools", &[binding()])
        .unwrap();
    assert!(component.require_component_owner("fixture.domain").is_ok());
    assert_eq!(
        component.require_module_readonly_owner("fixture.domain"),
        Err(MODULE_MISMATCH)
    );
    assert!(
        readonly
            .require_module_readonly_owner("fixture.domain")
            .is_ok()
    );
    assert_eq!(
        readonly.require_component_owner("fixture.domain"),
        Err(MODULE_MISMATCH)
    );
    assert_eq!(
        readonly.require_module_readonly_owner("other.module"),
        Err(MODULE_MISMATCH)
    );
    let encoded = serde_json::to_value(&readonly).unwrap();
    assert_eq!(encoded["owner_kind"], "module_readonly");
    assert_eq!(encoded["module_id"], "fixture.domain");
    assert_eq!(
        encoded["runtime_version"],
        PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME
    );
    assert_eq!(encoded["worker_path"], path);
    assert!(encoded.get("component_id").is_none());
    assert!(
        serde_json::to_value(&component)
            .unwrap()
            .get("owner_kind")
            .is_none()
    );
    assert!(matches!(
        readonly.boundary_for(&binding()).unwrap(),
        PrivateToolMeasurementBoundary::ReviewedLocalReadonlyInputV1 { .. }
    ));
    let mut changed = binding();
    changed.max_result_bytes -= 1;
    assert_eq!(readonly.boundary_for(&changed), Err(MODULE_MISMATCH));
    let request = Request::builder()
        .uri(format!("tauri://localhost/{path}"))
        .body(Vec::new())
        .unwrap();
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, "text/javascript")
        .body(Cow::Owned(fixture.files[&path].clone()))
        .unwrap();
    assert!(protect_private_tool_worker_response(
        &request,
        &mut response,
        Some(&assets)
    ));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_SECURITY_POLICY],
        PRIVATE_TOOL_WORKER_CSP
    );
}

#[test]
fn absent_or_invalid_module_readonly_catalog_does_not_disable_component_assets_or_serving() {
    for invalid in [None, Some(b"not json".to_vec()), Some(b"{}".to_vec())] {
        let mut fixture = Fixture::new();
        if let Some(bytes) = invalid {
            fixture
                .files
                .insert(MODULE_READONLY_CATALOG_PATH.to_owned(), bytes);
        }
        let assets = fixture.load().unwrap();
        assert!(
            assets
                .module_profile("fixture.domain", "fixture.domain.tools", &[binding()])
                .is_ok()
        );
        assert!(
            assets
                .module_readonly_profile("fixture.domain", "fixture.domain.tools", &[binding()])
                .is_err()
        );
        let mut response = fixture.response();
        assert!(protect_private_tool_worker_response(
            &fixture.request(),
            &mut response,
            Some(&assets)
        ));
        assert_eq!(response.status(), StatusCode::OK);
    }
}

#[test]
fn module_readonly_catalog_requires_its_compiled_templates_hashes_and_closed_module_source_owner() {
    for mutate in 0..7 {
        let mut fixture = Fixture::new();
        let path =
            fixture.add_module_readonly("fixture.domain", "fixture.domain.tools", &[binding()]);
        let mut catalog: Value =
            serde_json::from_slice(&fixture.files[MODULE_READONLY_CATALOG_PATH]).unwrap();
        match mutate {
            0 => {
                catalog["runtime_version"] = json!(PRIVATE_TOOL_WORKER_RUNTIME);
            }
            1 => {
                catalog["modules"][0]["component_id"] = json!("fixture.domain");
            }
            2 => {
                catalog["modules"][0]["source_files"][0]["path"] =
                    json!("components/system/fixture.domain/frontend/fixture.ts");
                catalog["modules"][0]["source_graph_sha256"] = json!(sha256(
                    &serde_json::to_vec(&catalog["modules"][0]["source_files"]).unwrap()
                ));
            }
            3 => {
                fixture.files.insert(
                    MODULE_READONLY_PREFIX_PATH.to_owned(),
                    TRUSTED_PREFIX.to_vec(),
                );
            }
            4 => {
                fixture.files.get_mut(&path).unwrap().push(b' ');
            }
            5 => {
                catalog["modules"][0]["exports"][0]["export_name"] = json!("constructor");
            }
            _ => {
                catalog["modules"][0]["source_graph_sha256"] = json!("0".repeat(64));
            }
        }
        fixture.files.insert(
            MODULE_READONLY_CATALOG_PATH.to_owned(),
            serde_json::to_vec(&catalog).unwrap(),
        );
        let assets = fixture.load().unwrap();
        assert!(
            assets
                .module_readonly_profile("fixture.domain", "fixture.domain.tools", &[binding()])
                .is_err(),
            "mutation {mutate}"
        );
        assert!(
            assets
                .module_profile("fixture.domain", "fixture.domain.tools", &[binding()])
                .is_ok(),
            "component mutation {mutate}"
        );
        assert!(!assets.worker_paths.contains_key(&path));
    }
}

#[test]
fn packaged_module_pins_real_bytes_and_only_native_selected_exports_and_binding() {
    let fixture = Fixture::new();
    let assets = fixture.load().unwrap();
    let profile = assets
        .module_profile("fixture.domain", "fixture.domain.tools", &[binding()])
        .unwrap();
    let encoded = serde_json::to_value(&profile).unwrap();
    assert_eq!(encoded["schema_version"], 1);
    assert_eq!(encoded["runtime_version"], PRIVATE_TOOL_WORKER_RUNTIME);
    assert_eq!(encoded["csp_profile"], PRIVATE_TOOL_WORKER_CSP_PROFILE);
    assert_eq!(encoded["worker_path"], fixture.worker_path);
    assert_eq!(encoded["exports"][0]["export_name"], "run");
    assert!(encoded.get("bindings").is_none());
    assert!(encoded.get("verified_module").is_none());
    let boundary = profile.boundary_for(&binding()).unwrap();
    let PrivateToolMeasurementBoundary::ReviewedLocalUserDataV1 {
        binding: selected,
        review_ref,
    } = boundary
    else {
        panic!("a verified module must produce its native boundary");
    };
    assert_eq!(selected, binding());
    assert!(review_ref.ends_with(encoded["worker_sha256"].as_str().unwrap()));
    assert_eq!(profile.export_name(&binding()).unwrap(), "run");
    let mut changed_digest = binding();
    changed_digest.package_digest = "b".repeat(64);
    assert_eq!(profile.boundary_for(&changed_digest), Err(MODULE_MISMATCH));
}

#[test]
fn generic_companion_catalog_does_not_use_a_component_allowlist() {
    let mut fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    let mut future = catalog["modules"][0].clone();
    future["component_id"] = json!("future.widget");
    future["module_ref"] = json!("future.widget.domain_tools");
    catalog["modules"].as_array_mut().unwrap().push(future);
    fixture.set_catalog(catalog);
    let assets = fixture.load().unwrap();
    assert!(
        assets
            .module_profile("fixture.domain", "fixture.domain.tools", &[binding()])
            .is_ok()
    );
    assert!(
        assets
            .module_profile("future.widget", "future.widget.domain_tools", &[binding()])
            .is_ok()
    );
}

#[test]
fn component_ref_and_every_export_tuple_must_match_native_preparation() {
    let fixture = Fixture::new();
    let assets = fixture.load().unwrap();
    assert!(
        assets
            .module_profile("other.component", "fixture.domain.tools", &[binding()])
            .is_err()
    );
    assert!(
        assets
            .module_profile("fixture.domain", "other.module", &[binding()])
            .is_err()
    );
    assert!(
        assets
            .module_profile(
                "fixture.domain",
                "https://example.invalid/tools.js",
                &[binding()]
            )
            .is_err()
    );
    assert!(
        assets
            .module_profile("fixture.domain", "fixture.domain.tools", &[])
            .is_err()
    );
    assert!(
        assets
            .module_profile(
                "fixture.domain",
                "fixture.domain.tools",
                &[binding(), binding()]
            )
            .is_err()
    );
    for (name, changed) in [
        (
            "package",
            PrivateToolBinding {
                package_id: "other.package".to_owned(),
                ..binding()
            },
        ),
        (
            "version",
            PrivateToolBinding {
                package_version: 4,
                ..binding()
            },
        ),
        (
            "handler",
            PrivateToolBinding {
                handler_ref: "other.handler".to_owned(),
                ..binding()
            },
        ),
        (
            "operation",
            PrivateToolBinding {
                host_operation: "other.operation".to_owned(),
                ..binding()
            },
        ),
        (
            "invalid_digest",
            PrivateToolBinding {
                package_digest: "bad".to_owned(),
                ..binding()
            },
        ),
        (
            "no_result_bound",
            PrivateToolBinding {
                max_result_bytes: 0,
                ..binding()
            },
        ),
    ] {
        assert!(
            assets
                .module_profile("fixture.domain", "fixture.domain.tools", &[changed])
                .is_err(),
            "{name}"
        );
    }
}

#[test]
fn artifacts_are_required_and_an_index_page_is_not_a_fallback_asset() {
    for missing in [
        CATALOG_PATH.to_owned(),
        PREFIX_PATH.to_owned(),
        SUFFIX_PATH.to_owned(),
        Fixture::new().worker_path,
    ] {
        let mut fixture = Fixture::new();
        fixture.files.remove(&missing);
        assert!(matches!(fixture.load(), Err(MISSING)), "{missing}");
    }
}

#[test]
fn catalog_cannot_replace_the_compiled_bootstrap_trust_root() {
    let mut fixture = Fixture::new();
    let fake = b"/* caller provided bootstrap with ambient APIs */".to_vec();
    fixture.files.insert(PREFIX_PATH.to_owned(), fake.clone());
    let mut catalog = fixture.catalog();
    catalog["bootstrap_prefix"]["sha256"] = json!(sha256(&fake));
    catalog["bootstrap_prefix"]["size_bytes"] = json!(fake.len());
    fixture.set_catalog(catalog);
    assert!(matches!(fixture.load(), Err(MISMATCH)));
    let mut fixture = Fixture::new();
    let mut bytes = fixture.files[&fixture.worker_path].clone();
    bytes[0] ^= 1;
    fixture.replace_worker_and_declaration(bytes);
    assert!(matches!(fixture.load(), Err(MISMATCH)));
    let mut fixture = Fixture::new();
    let mut bytes = fixture.files[&fixture.worker_path].clone();
    *bytes.last_mut().unwrap() ^= 1;
    fixture.replace_worker_and_declaration(bytes);
    assert!(matches!(fixture.load(), Err(MISMATCH)));
}

#[test]
fn actual_bundle_hash_size_encoding_and_canonical_path_are_checked() {
    let mut fixture = Fixture::new();
    fixture.files.get_mut(&fixture.worker_path).unwrap()[TRUSTED_PREFIX.len()] ^= 1;
    assert!(matches!(fixture.load(), Err(MISMATCH)));
    let mut fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    catalog["modules"][0]["size_bytes"] = json!(1);
    fixture.set_catalog(catalog);
    assert!(matches!(fixture.load(), Err(MISMATCH)));
    let mut fixture = Fixture::new();
    let mut bytes = TRUSTED_PREFIX.to_vec();
    bytes.push(0xff);
    bytes.extend_from_slice(TRUSTED_SUFFIX);
    fixture.replace_worker_and_declaration(bytes);
    assert!(matches!(fixture.load(), Err(MISMATCH)));
    for path in [
        "https://example.invalid/tool.js",
        "../tool.js",
        "assets/private-tool-workers/tool.js",
        "assets/private-tool-workers/%61.js",
    ] {
        let mut fixture = Fixture::new();
        let mut catalog = fixture.catalog();
        catalog["modules"][0]["worker_path"] = json!(path);
        fixture.set_catalog(catalog);
        assert!(matches!(fixture.load(), Err(INVALID)), "{path}");
    }
}

#[test]
fn source_graph_uses_exact_build_serialization_and_rejects_ambiguous_paths_or_order() {
    for path in [
        "/absolute/source.ts",
        "C:/source.ts",
        "../source.ts",
        "a/../source.ts",
        "a\\source.ts",
        "a//source.ts",
        "./source.ts",
        "a/\nsource.ts",
    ] {
        let mut fixture = Fixture::new();
        let mut catalog = fixture.catalog();
        catalog["modules"][0]["source_files"][0]["path"] = json!(path);
        let graph = sha256(&serde_json::to_vec(&catalog["modules"][0]["source_files"]).unwrap());
        catalog["modules"][0]["source_graph_sha256"] = json!(graph);
        fixture.set_catalog(catalog);
        assert!(matches!(fixture.load(), Err(INVALID)), "{path}");
    }
    let mut fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    catalog["modules"][0]["source_graph_sha256"] = json!("0".repeat(64));
    fixture.set_catalog(catalog);
    assert!(matches!(fixture.load(), Err(MISMATCH)));
    for source_files in [
        json!([{"path": "z/source.ts", "sha256": "a".repeat(64)}, {"path": "a/source.ts", "sha256": "b".repeat(64)}]),
        json!([{"path": "a/source.ts", "sha256": "a".repeat(64)}, {"path": "a/source.ts", "sha256": "a".repeat(64)}]),
    ] {
        let mut fixture = Fixture::new();
        let mut catalog = fixture.catalog();
        catalog["modules"][0]["source_files"] = source_files;
        fixture.set_catalog(catalog);
        assert!(matches!(fixture.load(), Err(INVALID)));
    }
}

#[test]
fn packaged_source_graph_accepts_the_shared_pure_hash_projection_without_new_authority() {
    let mut fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    let source_files = vec![
        SourceFile {
            path: "apps/yichen-desktop-ui/src/platform/private-tool-worker-pure-tools.ts"
                .to_owned(),
            sha256: "a".repeat(64),
        },
        SourceFile {
            path: "apps/yichen-desktop-ui/src/tools/component-user-data/document-store.ts"
                .to_owned(),
            sha256: "b".repeat(64),
        },
        SourceFile {
            path: "components/system/fixture.domain/tool.ts".to_owned(),
            sha256: "c".repeat(64),
        },
    ];
    catalog["modules"][0]["source_graph_sha256"] =
        json!(sha256(&serde_json::to_vec(&source_files).unwrap()));
    catalog["modules"][0]["source_files"] = serde_json::to_value(source_files).unwrap();
    fixture.set_catalog(catalog);
    let assets = fixture.load().unwrap();
    let profile = assets
        .module_profile("fixture.domain", "fixture.domain.tools", &[binding()])
        .unwrap();
    assert_eq!(profile.export_name(&binding()).unwrap(), "run");
    assert!(
        assets
            .module_profile("other.component", "fixture.domain.tools", &[binding()])
            .is_err()
    );
}

#[test]
fn unsupported_schema_runtime_profile_extra_fields_and_duplicate_bindings_fail_closed() {
    for (field, value) in [
        ("schema_version", json!(2)),
        ("schema_version", json!("1")),
        ("runtime_version", json!("other-runtime")),
        ("csp_profile", json!("allow-network")),
        ("self_grant", json!(true)),
    ] {
        let mut fixture = Fixture::new();
        let mut catalog = fixture.catalog();
        catalog[field] = value;
        fixture.set_catalog(catalog);
        assert!(matches!(fixture.load(), Err(INVALID)), "{field}");
    }
    let mut fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    let duplicate = catalog["modules"][0].clone();
    catalog["modules"].as_array_mut().unwrap().push(duplicate);
    fixture.set_catalog(catalog);
    assert!(matches!(fixture.load(), Err(INVALID)));
    let mut fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    let duplicate = catalog["modules"][0]["exports"][0].clone();
    catalog["modules"][0]["exports"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    fixture.set_catalog(catalog);
    assert!(matches!(fixture.load(), Err(INVALID)));
    for name in [
        "__proto__",
        "prototype",
        "constructor",
        "run.tool",
        "1run",
        "",
    ] {
        let mut fixture = Fixture::new();
        let mut catalog = fixture.catalog();
        catalog["modules"][0]["exports"][0]["export_name"] = json!(name);
        fixture.set_catalog(catalog);
        assert!(matches!(fixture.load(), Err(INVALID)), "{name}");
    }
}

#[test]
fn exact_worker_response_gets_strict_csp_javascript_mime_and_no_cache_or_sniffing() {
    let fixture = Fixture::new();
    let assets = fixture.load().unwrap();
    let mut response = fixture.response();
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY_REPORT_ONLY,
        header::HeaderValue::from_static("report-uri https://example.invalid/"),
    );
    response.headers_mut().insert(
        header::ETAG,
        header::HeaderValue::from_static("unverified-etag"),
    );
    assert!(protect_private_tool_worker_response(
        &fixture.request(),
        &mut response,
        Some(&assets)
    ));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_SECURITY_POLICY],
        PRIVATE_TOOL_WORKER_CSP
    );
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        response.headers()[header::CONTENT_LENGTH],
        fixture.files[&fixture.worker_path].len().to_string()
    );
    assert!(
        response
            .headers()
            .get(header::CONTENT_SECURITY_POLICY_REPORT_ONLY)
            .is_none()
    );
    assert!(response.headers().get(header::ETAG).is_none());
    assert_eq!(
        response.body().as_ref(),
        fixture.files[&fixture.worker_path]
    );
}

#[test]
fn every_private_url_alias_query_encoding_or_origin_is_rejected_not_upgraded_to_trusted() {
    let fixture = Fixture::new();
    let assets = fixture.load().unwrap();
    let hash = fixture
        .worker_path
        .strip_prefix(WORKER_PATH_PREFIX)
        .unwrap();
    let aliases = [
        format!("tauri://localhost/{}?cache=1", fixture.worker_path),
        format!("tauri://localhost//{}", fixture.worker_path),
        format!("tauri://localhost/assets/./private-tool-workers/{hash}"),
        format!("tauri://localhost/{}/", fixture.worker_path),
        format!("tauri://LOCALHOST/{}", fixture.worker_path),
        format!("tauri://localhost:80/{}", fixture.worker_path),
        format!("tauri://other-host/{}", fixture.worker_path),
        format!("https://tauri.localhost/{}", fixture.worker_path),
        format!("http://127.0.0.1/{}", fixture.worker_path),
        format!("tauri://localhost/assets/%70rivate-tool-workers/{hash}"),
        format!("tauri://localhost/assets%2fprivate-tool-workers/{hash}"),
        format!("tauri://localhost/assets%5cprivate-tool-workers%5c{hash}"),
        format!("tauri://localhost/assets/private-tool-WORKERS/{hash}"),
        format!("/{}", fixture.worker_path),
        format!("tauri://localhost/{CATALOG_PATH}"),
        format!("tauri://localhost/{PREFIX_PATH}"),
    ];
    for alias in aliases {
        let request = Request::builder()
            .uri(alias.clone())
            .body(Vec::new())
            .unwrap();
        let mut response = fixture.response();
        assert!(
            protect_private_tool_worker_response(&request, &mut response, Some(&assets)),
            "{alias}"
        );
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{alias}");
        assert_eq!(
            response.headers()[header::CONTENT_SECURITY_POLICY],
            PRIVATE_TOOL_WORKER_CSP
        );
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
    }
}

#[test]
fn missing_snapshot_or_worker_never_serves_spa_fallback_as_a_successful_worker() {
    let fixture = Fixture::new();
    let mut response = fixture.response();
    assert!(protect_private_tool_worker_response(
        &fixture.request(),
        &mut response,
        None
    ));
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let assets = fixture.load().unwrap();
    let request = Request::builder()
        .uri(format!(
            "tauri://localhost/{WORKER_PATH_PREFIX}{}.js",
            "0".repeat(64)
        ))
        .body(Vec::new())
        .unwrap();
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, "text/html")
        .body(Cow::Owned(fixture.files["index.html"].clone()))
        .unwrap();
    assert!(protect_private_tool_worker_response(
        &request,
        &mut response,
        Some(&assets)
    ));
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(!String::from_utf8_lossy(response.body()).contains("ordinary application"));
}

#[test]
fn actual_response_body_mime_status_and_range_must_match_the_verified_complete_script() {
    let fixture = Fixture::new();
    let assets = fixture.load().unwrap();
    for status in [
        StatusCode::PARTIAL_CONTENT,
        StatusCode::NOT_MODIFIED,
        StatusCode::FOUND,
    ] {
        let mut response = fixture.response();
        *response.status_mut() = status;
        assert!(protect_private_tool_worker_response(
            &fixture.request(),
            &mut response,
            Some(&assets)
        ));
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
    let mut response = fixture.response();
    *response.body_mut() = Cow::Borrowed(b"not the verified module");
    assert!(protect_private_tool_worker_response(
        &fixture.request(),
        &mut response,
        Some(&assets)
    ));
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = fixture.response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/html"),
    );
    assert!(protect_private_tool_worker_response(
        &fixture.request(),
        &mut response,
        Some(&assets)
    ));
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let mut request = fixture.request();
    request.headers_mut().insert(
        header::RANGE,
        header::HeaderValue::from_static("bytes=0-100"),
    );
    let mut response = fixture.response();
    assert!(protect_private_tool_worker_response(
        &request,
        &mut response,
        Some(&assets)
    ));
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    for method in [tauri::http::Method::HEAD, tauri::http::Method::POST] {
        let mut request = fixture.request();
        *request.method_mut() = method;
        let mut response = fixture.response();
        assert!(protect_private_tool_worker_response(
            &request,
            &mut response,
            Some(&assets)
        ));
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
}

#[test]
fn ordinary_pages_scripts_and_office_workers_remain_byte_for_byte_unchanged() {
    for path in [
        "index.html",
        "assets/pdf.worker.min.js",
        "assets/office.worker.js",
        "assets/not-private-tool-workers/example.js",
        "index.html?worker=private-tool-workers",
    ] {
        let request = Request::builder()
            .uri(format!("tauri://localhost/{path}"))
            .body(Vec::new())
            .unwrap();
        let mut response: Response<Cow<'static, [u8]>> = Response::builder()
            .header(header::CONTENT_SECURITY_POLICY, "default-src 'self'")
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Cow::Borrowed(b"unrelated application bytes".as_slice()))
            .unwrap();
        let before_headers = response.headers().clone();
        assert!(
            !protect_private_tool_worker_response(&request, &mut response, None),
            "{path}"
        );
        assert_eq!(response.headers(), &before_headers);
        assert_eq!(response.body().as_ref(), b"unrelated application bytes");
    }
}
