use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

const MANIFEST_FILE_NAME: &str = "component.json";

fn main() {
    let crate_root = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be available"),
    );
    let system_root = crate_root.join("../../components/system");
    println!("cargo:rerun-if-changed={}", system_root.display());

    let packages = discover_packages(&system_root);
    let generated = render_embedded_author_sources(&packages);
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR must be available"));
    fs::write(out_dir.join("embedded_author_manifests.rs"), generated)
        .expect("embedded component manifest table must be writable");
}

struct DiscoveredPackage {
    component_id: String,
    manifest_path: PathBuf,
    schemas: Vec<(String, PathBuf)>,
}

fn discover_packages(system_root: &Path) -> Vec<DiscoveredPackage> {
    let canonical_root = system_root
        .canonicalize()
        .expect("components/system must exist and be readable");
    let mut entries = fs::read_dir(&canonical_root)
        .expect("components/system must be readable")
        .map(|entry| entry.expect("components/system entries must be readable"))
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.file_name());

    let mut manifests = Vec::new();
    for entry in entries {
        let file_type = entry
            .file_type()
            .expect("component package file type must be readable");
        assert!(
            file_type.is_dir() && !file_type.is_symlink(),
            "components/system may contain only real component package directories: {}",
            entry.path().display()
        );
        let package_name = entry
            .file_name()
            .into_string()
            .expect("component package directory names must be UTF-8");
        assert!(
            valid_namespace(&package_name),
            "component package directory must be a lowercase namespace: {package_name}"
        );

        let package_dir = entry
            .path()
            .canonicalize()
            .expect("component package directory must be canonicalizable");
        assert!(
            package_dir.parent() == Some(canonical_root.as_path()),
            "component packages must be direct children of components/system"
        );
        println!("cargo:rerun-if-changed={}", package_dir.display());
        reject_ambiguous_top_level_json(&package_dir);

        let manifest_path = package_dir.join(MANIFEST_FILE_NAME);
        let metadata = fs::symlink_metadata(&manifest_path)
            .unwrap_or_else(|_| panic!("missing {MANIFEST_FILE_NAME} in {package_name}"));
        assert!(
            metadata.file_type().is_file() && !metadata.file_type().is_symlink(),
            "{MANIFEST_FILE_NAME} must be a real file in {package_name}"
        );
        let canonical_manifest = manifest_path
            .canonicalize()
            .expect("component manifest must be canonicalizable");
        assert!(
            canonical_manifest.parent() == Some(package_dir.as_path()),
            "component manifest must remain inside its package directory"
        );

        let bytes = fs::read(&canonical_manifest).expect("component manifest must be readable");
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).expect("component manifest must be strict JSON");
        let component_id = value
            .get("component_id")
            .and_then(serde_json::Value::as_str)
            .expect("component manifest must declare a string component_id");
        assert_eq!(
            component_id, package_name,
            "component_id must exactly match its package directory"
        );
        let schemas = validate_schema_references(&value, &package_dir);

        println!("cargo:rerun-if-changed={}", canonical_manifest.display());
        manifests.push(DiscoveredPackage {
            component_id: package_name,
            manifest_path: canonical_manifest,
            schemas,
        });
    }
    assert!(
        !manifests.is_empty(),
        "components/system must contain at least one author component"
    );
    manifests
}

fn validate_schema_references(
    manifest: &serde_json::Value,
    package_dir: &Path,
) -> Vec<(String, PathBuf)> {
    let mut references = BTreeSet::new();
    collect_schema_references(manifest, &mut references);
    references
        .into_iter()
        .map(|reference| {
            let relative = Path::new(&reference);
            assert!(
                !relative.is_absolute()
                    && relative
                        .components()
                        .all(|component| { matches!(component, Component::Normal(_)) }),
                "schema_ref must be a bounded relative path: {reference}"
            );
            let path = package_dir.join(relative);
            let metadata = fs::symlink_metadata(&path)
                .unwrap_or_else(|_| panic!("referenced schema is missing: {reference}"));
            assert!(
                metadata.file_type().is_file() && !metadata.file_type().is_symlink(),
                "referenced schema must be a real file: {reference}"
            );
            let canonical = path
                .canonicalize()
                .unwrap_or_else(|_| panic!("referenced schema is unreadable: {reference}"));
            assert!(
                canonical.starts_with(package_dir),
                "referenced schema must remain inside its component package: {reference}"
            );
            let bytes = fs::read(&canonical)
                .unwrap_or_else(|_| panic!("referenced schema is unreadable: {reference}"));
            let _: serde_json::Value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| panic!("referenced schema must be strict JSON: {reference}"));
            println!("cargo:rerun-if-changed={}", canonical.display());
            (reference, canonical)
        })
        .collect()
}

fn collect_schema_references(value: &serde_json::Value, output: &mut BTreeSet<String>) {
    match value {
        serde_json::Value::Array(values) => {
            for value in values {
                collect_schema_references(value, output);
            }
        }
        serde_json::Value::Object(values) => {
            for (key, value) in values {
                if key == "schema_ref" || key.ends_with("_schema_ref") {
                    let reference = value
                        .as_str()
                        .unwrap_or_else(|| panic!("{key} must be a string"));
                    output.insert(reference.to_owned());
                }
                collect_schema_references(value, output);
            }
        }
        _ => {}
    }
}

fn reject_ambiguous_top_level_json(package_dir: &Path) {
    for entry in fs::read_dir(package_dir).expect("component package must be readable") {
        let entry = entry.expect("component package entry must be readable");
        let file_type = entry
            .file_type()
            .expect("component package entry type must be readable");
        if !file_type.is_file() {
            continue;
        }
        let name = entry
            .file_name()
            .into_string()
            .expect("component package file names must be UTF-8");
        if name != MANIFEST_FILE_NAME && name.to_ascii_lowercase().ends_with(".json") {
            panic!(
                "unexpected top-level JSON file {name}; the only component package JSON at this level is {MANIFEST_FILE_NAME}"
            );
        }
    }
}

fn render_embedded_author_sources(packages: &[DiscoveredPackage]) -> String {
    let mut generated = String::from(
        "// Generated by crates/yichen-components/build.rs. Do not edit.\n\
         pub(crate) const EMBEDDED_AUTHOR_MANIFEST_JSON: &[(&str, &str)] = &[\n",
    );
    for package in packages {
        let path = package
            .manifest_path
            .to_str()
            .expect("component manifest paths must be UTF-8")
            .replace('\\', "/");
        generated.push_str(&format!(
            "    ({:?}, include_str!({path:?})),\n",
            package.component_id,
        ));
    }
    generated.push_str("];\n\n");
    generated
        .push_str("pub(crate) const EMBEDDED_AUTHOR_SCHEMA_JSON: &[(&str, &str, &str)] = &[\n");
    for package in packages {
        for (schema_ref, schema_path) in &package.schemas {
            let path = schema_path
                .to_str()
                .expect("component schema paths must be UTF-8")
                .replace('\\', "/");
            generated.push_str(&format!(
                "    ({:?}, {schema_ref:?}, include_str!({path:?})),\n",
                package.component_id,
            ));
        }
    }
    generated.push_str("];\n");
    generated
}

fn valid_namespace(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.split('.').count() >= 2
        && value.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
}
