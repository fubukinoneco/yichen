use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::{validate_identifier, validate_namespace};

pub const COMPONENT_RUNTIME_CONTRACT_VERSION: u16 = 1;
pub const COMPONENT_RUNTIME_DESCRIPTOR_PATH: &str = "component-runtime.json";
pub const COMPONENT_RUNTIME_SDK_VERSION: &str = "component-author-sdk-v1";
pub const COMPONENT_RUNTIME_RENDERER_VERSION: &str = "component-native-realm-v1";
pub const COMPONENT_RUNTIME_WORKER_VERSION: &str = "private-tool-classic-worker-v1";
pub const COMPONENT_RUNTIME_WORKER_CSP_PROFILE: &str = "private-tool-no-ambient-v1";
pub const COMPONENT_RUNTIME_MAX_ZIP_BYTES: usize = 64 * 1024 * 1024;
pub const COMPONENT_RUNTIME_MAX_UNPACKED_BYTES: usize = 64 * 1024 * 1024;
pub const COMPONENT_RUNTIME_MAX_MEMBERS: usize = 256;
pub const COMPONENT_RUNTIME_MAX_DESCRIPTOR_BYTES: usize = 2 * 1024 * 1024;
pub const COMPONENT_RUNTIME_MAX_CODE_BYTES: usize = 8 * 1024 * 1024;
pub const COMPONENT_RUNTIME_MAX_STYLE_BYTES: usize = 1024 * 1024;
pub const COMPONENT_RUNTIME_MAX_METADATA_BYTES: usize = 256 * 1024;
pub const COMPONENT_RUNTIME_MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const COMPONENT_RUNTIME_MAX_COMPRESSION_RATIO: u64 = 200;
pub const COMPONENT_RUNTIME_COMPRESSION_ALLOWANCE_BYTES: u64 = 64 * 1024;

/// Separate from the bounded source draft. This declaration describes already
/// built leaves; neither it nor its hashes grants execution or file authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ComponentRuntimeArtifactDescriptor {
    pub schema_version: u16,
    pub sdk_version: String,
    pub renderer_runtime_version: String,
    pub package_id: String,
    pub component_id: String,
    pub component_version: String,
    pub provider_id: String,
    pub author_manifest_path: String,
    pub renderers: Vec<ComponentRuntimeRenderer>,
    pub private_tools: Option<ComponentRuntimePrivateTools>,
    pub assets: Vec<ComponentRuntimeAssetDeclaration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ComponentRuntimeRenderer {
    pub render_target_id: String,
    pub bundle_id: String,
    pub export_id: String,
    pub script_path: String,
    pub style_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ComponentRuntimeAssetDeclaration {
    pub path: String,
    pub role: ComponentRuntimeAssetRole,
    pub mime: String,
    pub sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentRuntimeAssetRole {
    AuthorManifest,
    PackageManifest,
    Documentation,
    Schema,
    RendererScript,
    RendererStyle,
    Image,
    PrivateToolWorker,
    PrivateToolBootstrap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ComponentRuntimePrivateTools {
    pub runtime_version: String,
    pub csp_profile: String,
    pub bootstrap_prefix_path: String,
    pub bootstrap_suffix_path: String,
    pub modules: Vec<ComponentRuntimeWorkerModule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ComponentRuntimeWorkerModule {
    pub module_ref: String,
    pub worker_path: String,
    pub worker_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    pub source_graph_sha256: String,
    pub source_files: Vec<ComponentRuntimeSourceFile>,
    pub exports: Vec<ComponentRuntimeWorkerExport>,
}

// Preserve field order: the existing Worker compiler hashes JSON.stringify of
// this array, not a separately sorted JSON-object encoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ComponentRuntimeSourceFile {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ComponentRuntimeWorkerExport {
    pub package_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub package_version: u64,
    pub handler_ref: String,
    pub host_operation: String,
    pub export_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ComponentRuntimePackageMetadata {
    pub schema_version: u16,
    pub package_id: String,
    pub package_kind: crate::ComponentPackageKind,
    pub component_id: String,
    pub component_version: String,
    pub author_manifest_file: String,
    pub runtime_descriptor_file: String,
    pub contains_user_data: bool,
    pub requires_llm_review: bool,
    pub requires_user_confirmation: bool,
}

impl ComponentRuntimeAssetRole {
    #[must_use]
    pub const fn max_bytes(self) -> usize {
        match self {
            Self::RendererScript | Self::PrivateToolWorker => COMPONENT_RUNTIME_MAX_CODE_BYTES,
            Self::RendererStyle => COMPONENT_RUNTIME_MAX_STYLE_BYTES,
            Self::Image => COMPONENT_RUNTIME_MAX_IMAGE_BYTES,
            Self::AuthorManifest
            | Self::PackageManifest
            | Self::Documentation
            | Self::Schema
            | Self::PrivateToolBootstrap => COMPONENT_RUNTIME_MAX_METADATA_BYTES,
        }
    }
}

impl ComponentRuntimeArtifactDescriptor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != COMPONENT_RUNTIME_CONTRACT_VERSION
            || self.sdk_version != COMPONENT_RUNTIME_SDK_VERSION
            || self.renderer_runtime_version != COMPONENT_RUNTIME_RENDERER_VERSION
        {
            return Err(invalid("runtime_version", "is unsupported"));
        }
        runtime_reference("package_id", &self.package_id)?;
        validate_namespace("component_id", &self.component_id)?;
        validate_namespace("provider_id", &self.provider_id)?;
        validate_identifier("component_version", &self.component_version)?;
        if self.component_version.len() > 32 || self.author_manifest_path != "component.json" {
            return Err(invalid(
                "author_manifest_path",
                "must name the original author manifest",
            ));
        }
        if self.assets.is_empty() || self.assets.len() >= COMPONENT_RUNTIME_MAX_MEMBERS {
            return Err(invalid("assets", "must be a bounded nonempty declaration"));
        }
        let mut paths = BTreeSet::new();
        let mut total = 0u64;
        for asset in &self.assets {
            asset.validate()?;
            if !paths.insert(asset.path.to_ascii_lowercase()) {
                return Err(invalid("assets", "contains a duplicate or case alias"));
            }
            total = total
                .checked_add(asset.size_bytes)
                .ok_or_else(|| invalid("assets", "is too large"))?;
        }
        if total > COMPONENT_RUNTIME_MAX_UNPACKED_BYTES as u64 {
            return Err(invalid("assets", "exceeds the unpacked byte budget"));
        }
        if self.renderers.is_empty() || self.renderers.len() > crate::COMPONENT_MAX_RENDER_TARGETS {
            return Err(invalid("renderers", "must be bounded and nonempty"));
        }
        let mut targets = BTreeSet::new();
        for renderer in &self.renderers {
            validate_namespace("render_target_id", &renderer.render_target_id)?;
            validate_namespace("bundle_id", &renderer.bundle_id)?;
            validate_identifier("export_id", &renderer.export_id)?;
            if matches!(
                renderer.export_id.as_str(),
                "__proto__" | "prototype" | "constructor"
            ) || !renderer
                .export_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.+-".contains(&byte))
            {
                return Err(invalid(
                    "export_id",
                    "must be an exact bounded renderer key",
                ));
            }
            validate_component_runtime_path(&renderer.script_path)?;
            validate_component_runtime_path(&renderer.style_path)?;
            if !targets.insert(&renderer.render_target_id) {
                return Err(invalid("renderers", "contains a duplicate target"));
            }
        }
        if let Some(tools) = &self.private_tools {
            tools.validate(&self.component_id)?;
        }
        Ok(())
    }
}

impl ComponentRuntimeAssetDeclaration {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_component_runtime_path(&self.path)?;
        if !runtime_sha256(&self.sha256)
            || self.size_bytes == 0
            || self.size_bytes > self.role.max_bytes() as u64
        {
            return Err(invalid("asset", "has invalid digest or size"));
        }
        let valid = match self.role {
            ComponentRuntimeAssetRole::AuthorManifest => {
                self.path == "component.json" && self.mime == "application/json"
            }
            ComponentRuntimeAssetRole::PackageManifest => {
                self.path == "manifest.json" && self.mime == "application/json"
            }
            ComponentRuntimeAssetRole::Documentation => {
                matches!(self.path.as_str(), "README.md" | "COMPONENT.md")
                    && self.mime == "text/markdown"
            }
            ComponentRuntimeAssetRole::Schema => {
                self.path.starts_with("schemas/")
                    && self.path.ends_with(".json")
                    && self.mime == "application/json"
            }
            ComponentRuntimeAssetRole::RendererScript => {
                self.path == format!("renderers/{}.js", self.sha256)
                    && self.mime == "text/javascript"
            }
            ComponentRuntimeAssetRole::RendererStyle => {
                self.path == format!("renderers/{}.css", self.sha256) && self.mime == "text/css"
            }
            ComponentRuntimeAssetRole::Image => {
                image_asset_path(&self.path, &self.sha256, &self.mime)
            }
            ComponentRuntimeAssetRole::PrivateToolWorker => {
                self.path == format!("assets/private-tool-workers/{}.js", self.sha256)
                    && self.mime == "text/javascript"
            }
            ComponentRuntimeAssetRole::PrivateToolBootstrap => {
                matches!(
                    self.path.as_str(),
                    "assets/private-tool-workers/bootstrap-prefix.js.txt"
                        | "assets/private-tool-workers/bootstrap-suffix.js.txt"
                ) && self.mime == "text/plain"
            }
        };
        if !valid {
            return Err(invalid("asset", "has an unsupported path, role, or MIME"));
        }
        Ok(())
    }
}

impl ComponentRuntimePrivateTools {
    fn validate(&self, component_id: &str) -> Result<(), ContractValidationError> {
        if self.runtime_version != COMPONENT_RUNTIME_WORKER_VERSION
            || self.csp_profile != COMPONENT_RUNTIME_WORKER_CSP_PROFILE
            || self.bootstrap_prefix_path != "assets/private-tool-workers/bootstrap-prefix.js.txt"
            || self.bootstrap_suffix_path != "assets/private-tool-workers/bootstrap-suffix.js.txt"
            || self.modules.is_empty()
            || self.modules.len() > 128
        {
            return Err(invalid(
                "private_tools",
                "has an unsupported runtime or module declaration",
            ));
        }
        let mut modules = BTreeSet::new();
        for module in &self.modules {
            runtime_reference("module_ref", &module.module_ref)?;
            if !runtime_slug(&module.module_ref, 192)
                || !module.module_ref.starts_with(&format!("{component_id}."))
                || !modules.insert(&module.module_ref)
                || !runtime_sha256(&module.worker_sha256)
                || !runtime_sha256(&module.source_graph_sha256)
                || module.worker_path
                    != format!("assets/private-tool-workers/{}.js", module.worker_sha256)
                || module.size_bytes == 0
                || module.size_bytes > COMPONENT_RUNTIME_MAX_CODE_BYTES as u64
                || module.source_files.is_empty()
                || module.source_files.len() > 512
                || module.exports.is_empty()
                || module.exports.len() > 256
            {
                return Err(invalid(
                    "private_tools",
                    "has invalid or duplicate module metadata",
                ));
            }
            let mut previous: Option<&str> = None;
            for source in &module.source_files {
                validate_component_runtime_path(&source.path)?;
                if !runtime_sha256(&source.sha256)
                    || previous.is_some_and(|path| path >= source.path.as_str())
                {
                    return Err(invalid(
                        "source_files",
                        "must have sorted unique paths and digests",
                    ));
                }
                previous = Some(&source.path);
            }
            let mut bindings = BTreeSet::new();
            for export in &module.exports {
                runtime_reference("package_id", &export.package_id)?;
                runtime_reference("handler_ref", &export.handler_ref)?;
                runtime_reference("host_operation", &export.host_operation)?;
                if !runtime_slug(&export.package_id, 128)
                    || export.package_version == 0
                    || export.package_version > 9_007_199_254_740_991
                    || !javascript_export(&export.export_name)
                    || !bindings.insert((
                        &export.package_id,
                        export.package_version,
                        &export.handler_ref,
                        &export.host_operation,
                    ))
                {
                    return Err(invalid(
                        "exports",
                        "contains an invalid or ambiguous binding",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Windows-safe exact archive leaf. No normalization, percent decoding, case
/// folding, filesystem access, or alternate path spelling grants acceptance.
pub fn validate_component_runtime_path(path: &str) -> Result<(), ContractValidationError> {
    if path.is_empty() || path.len() > 1024 || !path.is_ascii() || path.split('/').count() > 32 {
        return Err(invalid("path", "is not a bounded canonical archive leaf"));
    }
    for segment in path.split('/') {
        if segment.is_empty()
            || segment.starts_with('.')
            || segment.ends_with('.')
            || segment.len() > 240
            || !segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        {
            return Err(invalid("path", "contains an unsupported segment"));
        }
        let stem = segment
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        {
            return Err(invalid("path", "contains a Windows device name"));
        }
    }
    Ok(())
}

fn runtime_reference(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 192
        || !value.as_bytes()[0].is_ascii_alphanumeric()
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':' | b'@')
        })
    {
        return Err(invalid(field, "must be a bounded runtime reference"));
    }
    Ok(())
}

fn runtime_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn javascript_export(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= 128
        && !matches!(value, "__proto__" | "prototype" | "constructor")
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$'))
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$'))
}

fn runtime_slug(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte)
        })
}

fn image_asset_path(path: &str, sha256: &str, mime: &str) -> bool {
    let extensions: &[&str] = match mime {
        "image/png" => &["png"],
        "image/jpeg" => &["jpg", "jpeg"],
        "image/gif" => &["gif"],
        "image/webp" => &["webp"],
        _ => &[],
    };
    extensions
        .iter()
        .any(|extension| path == format!("media/{sha256}.{extension}"))
}

fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_paths_reject_windows_aliases_and_non_leaf_spellings() {
        for path in [
            "../a.js",
            "a/../b.js",
            "/a.js",
            "a//b.js",
            "C:/a.js",
            "a\\b.js",
            "a.js:stream",
            "a.js?x",
            "a%2f.js",
            "a./b.js",
            "CON.txt",
            "schemas/LpT9.json",
            "a/./b.js",
            "a b.js",
            "a.js/",
            "a/\u{200b}.js",
        ] {
            assert!(validate_component_runtime_path(path).is_err(), "{path}");
        }
        for path in [
            "component.json",
            "COMPONENT.md",
            "schemas/status.schema.json",
            "assets/private-tool-workers/bootstrap-prefix.js.txt",
        ] {
            assert!(validate_component_runtime_path(path).is_ok(), "{path}");
        }
    }

    #[test]
    fn runtime_asset_roles_do_not_admit_native_svg_or_executable_aliases() {
        let sha256 = "a".repeat(64);
        let mut asset = ComponentRuntimeAssetDeclaration {
            path: format!("renderers/{sha256}.js"),
            role: ComponentRuntimeAssetRole::RendererScript,
            mime: "text/javascript".to_owned(),
            sha256,
            size_bytes: 1,
        };
        asset.validate().expect("content addressed script");
        for path in ["renderer.js", "native.dll", "media/a.svg", "renderers/a.js"] {
            asset.path = path.to_owned();
            assert!(asset.validate().is_err());
        }
        assert!(serde_json::from_str::<ComponentRuntimeAssetRole>("\"native\"").is_err());
        assert!(serde_json::from_str::<ComponentRuntimeAssetRole>("\"wasm\"").is_err());
    }

    #[test]
    fn runtime_descriptor_does_not_accept_installer_hooks_or_authority_fields() {
        assert!(serde_json::from_value::<ComponentRuntimeRenderer>(serde_json::json!({
            "render_target_id":"test.demo.target.main", "bundle_id":"test.demo.bundle", "export_id":"renderer",
            "script_path":"renderers/a.js", "style_path":"renderers/a.css", "install_hook":"run.exe"
        })).is_err());
    }
}
