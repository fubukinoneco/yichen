use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{LLM_WORKBENCH_RUN_MAX_TOOL_PACKAGES, LlmWorkbenchToolPackageRef};

const TOOL_PACKAGE_SCHEMA_ID: &str = "yichen.llm_workbench.tool_package.v1";
const TOOL_PACKAGE_SCHEMA_VERSION: u32 = 1;
const MAX_PACKAGE_MANIFEST_BYTES: usize = 262_144;
const MAX_TOOLS_PER_PACKAGE: usize = 64;
const MAX_TOOL_SCHEMA_BYTES: usize = 65_536;
const MAX_TOOL_DESCRIPTION_CHARS: usize = 2_048;
const MAX_PLANNING_HINT_CHARS: usize = 4_096;
const MAX_ACTIVATION_INSTRUCTION_CHARS: usize = 4_096;
const MAX_COMPLETION_POINTER_CHARS: usize = 1_024;
const MAX_COMPLETION_POINTER_DEPTH: usize = 32;
const MAX_COMPLETION_POINTER_TOKEN_CHARS: usize = 256;
const MAX_COMPLETION_EQUALS_BYTES: usize = 1_024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolPackageManifest {
    #[serde(default = "default_schema_id")]
    pub schema_id: String,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub package_id: String,
    pub package_version: u32,
    pub package_digest: String,
    pub owner_module: String,
    pub tools: Vec<ToolPackageTool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolPackageTool {
    pub name: String,
    pub version: String,
    pub description: String,
    pub argument_schema: Value,
    pub handler_ref: String,
    #[serde(default)]
    pub host_operation: Option<String>,
    pub max_calls_per_step: u32,
    pub timeout_ms: u64,
    pub max_result_bytes: u64,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default)]
    pub exposure_scope: Option<String>,
    #[serde(default)]
    pub exposure_planning_hint: Option<String>,
    #[serde(default)]
    pub activation_instruction: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub completes_run_on_success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completes_run_on_success_when: Option<ToolPackageCompletionPredicate>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolPackageCompletionPredicate {
    pub result_json_pointer: String,
    pub equals: Value,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolPackageResolveErrorKind {
    RootUnavailable,
    InvalidReference,
    DuplicateReference,
    PackageUnavailable,
    ManifestTooLarge,
    ManifestInvalid,
    ReferenceMismatch,
}

pub struct ToolPackageResolveError {
    kind: ToolPackageResolveErrorKind,
}

impl ToolPackageResolveError {
    const fn new(kind: ToolPackageResolveErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ToolPackageResolveErrorKind {
        self.kind
    }
}

impl fmt::Debug for ToolPackageResolveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolPackageResolveError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ToolPackageResolveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "tool package resolution failed: {:?}", self.kind)
    }
}

impl std::error::Error for ToolPackageResolveError {}

#[derive(Clone, Debug)]
pub struct FileToolPackageResolver {
    root: PathBuf,
}

impl FileToolPackageResolver {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolPackageResolveError> {
        let root = fs::canonicalize(root).map_err(|_| {
            ToolPackageResolveError::new(ToolPackageResolveErrorKind::RootUnavailable)
        })?;
        if !root.is_dir() {
            return Err(ToolPackageResolveError::new(
                ToolPackageResolveErrorKind::RootUnavailable,
            ));
        }
        Ok(Self { root })
    }

    pub fn resolve_tool_packages(
        &self,
        refs: &[LlmWorkbenchToolPackageRef],
    ) -> Result<Vec<ToolPackageManifest>, ToolPackageResolveError> {
        if refs.len() > LLM_WORKBENCH_RUN_MAX_TOOL_PACKAGES {
            return Err(ToolPackageResolveError::new(
                ToolPackageResolveErrorKind::InvalidReference,
            ));
        }
        let mut seen = BTreeSet::new();
        let mut manifests = Vec::with_capacity(refs.len());
        for package_ref in refs {
            package_ref.validate().map_err(|_| {
                ToolPackageResolveError::new(ToolPackageResolveErrorKind::InvalidReference)
            })?;
            if !seen.insert(package_ref.package_id.as_str()) {
                return Err(ToolPackageResolveError::new(
                    ToolPackageResolveErrorKind::DuplicateReference,
                ));
            }
            let manifest = self.load_manifest(package_ref)?;
            if !manifest_matches_ref(&manifest, package_ref) {
                return Err(ToolPackageResolveError::new(
                    ToolPackageResolveErrorKind::ReferenceMismatch,
                ));
            }
            manifests.push(manifest);
        }
        Ok(manifests)
    }

    fn load_manifest(
        &self,
        package_ref: &LlmWorkbenchToolPackageRef,
    ) -> Result<ToolPackageManifest, ToolPackageResolveError> {
        let package_root = self.root.join(&package_ref.package_id);
        let legacy_path = package_root
            .join("versions")
            .join(package_ref.package_version.to_string())
            .join("manifest.json");
        if legacy_path.is_file() {
            let legacy = self.load_manifest_path(&legacy_path)?;
            if manifest_matches_ref(&legacy, package_ref) {
                return Ok(legacy);
            }
            return Err(ToolPackageResolveError::new(
                ToolPackageResolveErrorKind::ReferenceMismatch,
            ));
        }
        let current = self.load_manifest_path(&package_root.join("manifest.json"))?;
        if manifest_matches_ref(&current, package_ref) {
            return Ok(current);
        }
        Err(ToolPackageResolveError::new(
            ToolPackageResolveErrorKind::ReferenceMismatch,
        ))
    }

    fn load_manifest_path(
        &self,
        path: &Path,
    ) -> Result<ToolPackageManifest, ToolPackageResolveError> {
        let metadata = fs::metadata(path).map_err(|_| {
            ToolPackageResolveError::new(ToolPackageResolveErrorKind::PackageUnavailable)
        })?;
        if !metadata.is_file() {
            return Err(ToolPackageResolveError::new(
                ToolPackageResolveErrorKind::PackageUnavailable,
            ));
        }
        if metadata.len() > MAX_PACKAGE_MANIFEST_BYTES as u64 {
            return Err(ToolPackageResolveError::new(
                ToolPackageResolveErrorKind::ManifestTooLarge,
            ));
        }
        let encoded = fs::read(path).map_err(|_| {
            ToolPackageResolveError::new(ToolPackageResolveErrorKind::PackageUnavailable)
        })?;
        let manifest: ToolPackageManifest = serde_json::from_slice(&encoded).map_err(|_| {
            ToolPackageResolveError::new(ToolPackageResolveErrorKind::ManifestInvalid)
        })?;
        manifest.validate()?;
        Ok(manifest)
    }
}

impl ToolPackageManifest {
    fn validate(&self) -> Result<(), ToolPackageResolveError> {
        if self.schema_id != TOOL_PACKAGE_SCHEMA_ID
            || self.schema_version != TOOL_PACKAGE_SCHEMA_VERSION
            || !valid_logical_identifier(&self.package_id, 128)
            || self.package_version == 0
            || !valid_lower_sha256(&self.package_digest)
            || !valid_logical_identifier(&self.owner_module, 128)
            || self.tools.is_empty()
            || self.tools.len() > MAX_TOOLS_PER_PACKAGE
        {
            return Err(invalid_manifest());
        }
        let mut names = BTreeSet::new();
        let mut handlers = BTreeSet::new();
        for tool in &self.tools {
            tool.validate()?;
            if !names.insert(tool.name.as_str()) || !handlers.insert(tool.handler_ref.as_str()) {
                return Err(invalid_manifest());
            }
        }
        let canonical = self.canonical_bytes()?;
        if canonical.len() > MAX_PACKAGE_MANIFEST_BYTES
            || lower_sha256(&canonical) != self.package_digest
        {
            return Err(invalid_manifest());
        }
        Ok(())
    }

    fn canonical_bytes(&self) -> Result<Vec<u8>, ToolPackageResolveError> {
        let mut value = serde_json::to_value(self).map_err(|_| invalid_manifest())?;
        let Some(object) = value.as_object_mut() else {
            return Err(invalid_manifest());
        };
        object.remove("package_digest");
        python_canonical_json(&value)
    }
}

impl ToolPackageTool {
    fn validate(&self) -> Result<(), ToolPackageResolveError> {
        if !valid_logical_identifier(&self.name, 128)
            || self.version.is_empty()
            || self.version.chars().count() > 64
            || self.description.is_empty()
            || self.description.chars().count() > MAX_TOOL_DESCRIPTION_CHARS
            || !self.argument_schema.is_object()
            || jsonschema::validator_for(&self.argument_schema).is_err()
            || !valid_logical_identifier(&self.handler_ref, 256)
            || self
                .host_operation
                .as_deref()
                .is_some_and(|value| !valid_logical_identifier(value, 128))
            || !(1..=128).contains(&self.max_calls_per_step)
            || !(1..=3_600_000).contains(&self.timeout_ms)
            || !(1_024..=1_048_576).contains(&self.max_result_bytes)
            || self.required_capabilities.len() > 64
            || self
                .exposure_scope
                .as_deref()
                .is_some_and(|value| !valid_logical_identifier(value, 128))
            || self
                .exposure_planning_hint
                .as_deref()
                .is_some_and(|value| value.chars().count() > MAX_PLANNING_HINT_CHARS)
            || self
                .activation_instruction
                .as_deref()
                .is_some_and(|value| value.chars().count() > MAX_ACTIVATION_INSTRUCTION_CHARS)
            || (self.completes_run_on_success && self.completes_run_on_success_when.is_some())
        {
            return Err(invalid_manifest());
        }
        if let Some(predicate) = &self.completes_run_on_success_when {
            predicate.validate()?;
        }
        if self
            .required_capabilities
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
            || self
                .required_capabilities
                .iter()
                .any(|capability| !controlled_capability(capability))
        {
            return Err(invalid_manifest());
        }
        if python_canonical_json(&self.argument_schema)?.len() > MAX_TOOL_SCHEMA_BYTES {
            return Err(invalid_manifest());
        }
        Ok(())
    }
}

impl ToolPackageCompletionPredicate {
    fn validate(&self) -> Result<(), ToolPackageResolveError> {
        if !valid_result_json_pointer(&self.result_json_pointer)
            || !self.equals.is_null()
                && !self.equals.is_boolean()
                && !self.equals.is_number()
                && !self.equals.is_string()
            || python_canonical_json(&self.equals)?.len() > MAX_COMPLETION_EQUALS_BYTES
        {
            return Err(invalid_manifest());
        }
        Ok(())
    }
}

fn manifest_matches_ref(
    manifest: &ToolPackageManifest,
    package_ref: &LlmWorkbenchToolPackageRef,
) -> bool {
    manifest.package_id == package_ref.package_id
        && manifest.package_version == package_ref.package_version
        && manifest.package_digest == package_ref.package_digest
}

fn valid_result_json_pointer(pointer: &str) -> bool {
    if pointer.chars().count() > MAX_COMPLETION_POINTER_CHARS
        || !pointer.is_empty() && !pointer.starts_with('/')
    {
        return false;
    }
    let tokens = if pointer.is_empty() {
        Vec::new()
    } else {
        pointer.split('/').skip(1).collect::<Vec<_>>()
    };
    if tokens.len() > MAX_COMPLETION_POINTER_DEPTH {
        return false;
    }
    tokens.into_iter().all(|token| {
        if token.chars().count() > MAX_COMPLETION_POINTER_TOKEN_CHARS {
            return false;
        }
        let bytes = token.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] != b'~' {
                index += 1;
                continue;
            }
            if index + 1 >= bytes.len() || !matches!(bytes[index + 1], b'0' | b'1') {
                return false;
            }
            index += 2;
        }
        true
    })
}

fn default_schema_id() -> String {
    TOOL_PACKAGE_SCHEMA_ID.to_owned()
}

const fn default_schema_version() -> u32 {
    TOOL_PACKAGE_SCHEMA_VERSION
}

const fn invalid_manifest() -> ToolPackageResolveError {
    ToolPackageResolveError::new(ToolPackageResolveErrorKind::ManifestInvalid)
}

fn valid_logical_identifier(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
}

fn valid_lower_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn controlled_capability(value: &str) -> bool {
    matches!(
        value,
        "audio_input"
            | "browser_automation"
            | "cpu"
            | "file_input"
            | "local"
            | "reasoning"
            | "resource_classification"
            | "resource_stage2_indexing"
            | "resource_stage3_knowledge"
            | "streaming"
            | "structured_output"
            | "tool_calling"
            | "video_input"
            | "vision_input"
            | "web_search"
    )
}

fn python_canonical_json(value: &Value) -> Result<Vec<u8>, ToolPackageResolveError> {
    let mut output = Vec::new();
    write_python_json(value, &mut output)?;
    Ok(output)
}

fn write_python_json(value: &Value, output: &mut Vec<u8>) -> Result<(), ToolPackageResolveError> {
    match value {
        Value::Null => output.extend_from_slice(b"null"),
        Value::Bool(true) => output.extend_from_slice(b"true"),
        Value::Bool(false) => output.extend_from_slice(b"false"),
        Value::Number(number) => output.extend_from_slice(number.to_string().as_bytes()),
        Value::String(text) => write_python_json_string(text, output),
        Value::Array(values) => {
            output.push(b'[');
            for (index, item) in values.iter().enumerate() {
                if index != 0 {
                    output.push(b',');
                }
                write_python_json(item, output)?;
            }
            output.push(b']');
        }
        Value::Object(values) => {
            output.push(b'{');
            let mut entries = values.iter().collect::<Vec<_>>();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index != 0 {
                    output.push(b',');
                }
                write_python_json_string(key, output);
                output.push(b':');
                write_python_json(item, output)?;
            }
            output.push(b'}');
        }
    }
    Ok(())
}

fn write_python_json_string(value: &str, output: &mut Vec<u8>) {
    output.push(b'"');
    for unit in value.encode_utf16() {
        match unit {
            0x22 => output.extend_from_slice(br#"\""#),
            0x5c => output.extend_from_slice(br"\\"),
            0x08 => output.extend_from_slice(br"\b"),
            0x09 => output.extend_from_slice(br"\t"),
            0x0a => output.extend_from_slice(br"\n"),
            0x0c => output.extend_from_slice(br"\f"),
            0x0d => output.extend_from_slice(br"\r"),
            0x20..=0x7e => output.push(unit as u8),
            _ => output.extend_from_slice(format!("\\u{unit:04x}").as_bytes()),
        }
    }
    output.push(b'"');
}

fn lower_sha256(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

const fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        BROWSER_SERVICE_ACQUIRE_OPERATION, BROWSER_SERVICE_ACT_OPERATION,
        BROWSER_SERVICE_CANCEL_OPERATION, BROWSER_SERVICE_CAPTURE_OPERATION,
        BROWSER_SERVICE_CLOSE_OPERATION, BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION,
        BROWSER_SERVICE_EXTRACT_OPERATION, BROWSER_SERVICE_FIND_OPERATION,
        BROWSER_SERVICE_NAVIGATE_OPERATION, BROWSER_SERVICE_OBSERVE_OPERATION,
        BROWSER_SERVICE_OPEN_OPERATION, BROWSER_SERVICE_RECONCILE_OPERATION,
        BROWSER_SERVICE_REFRESH_OPERATION, BROWSER_SERVICE_RELEASE_OPERATION,
        BROWSER_SERVICE_STATUS_OPERATION, BROWSER_SERVICE_TOOL_PACKAGE_DIGEST,
        BROWSER_SERVICE_TOOL_PACKAGE_ID, BROWSER_SERVICE_TOOL_PACKAGE_VERSION,
        BROWSER_SERVICE_WAIT_OPERATION,
    };
    use yichen_contracts::{
        RESOURCE_STAGE1_TOOL_PACKAGE_DIGEST, RESOURCE_STAGE1_TOOL_PACKAGE_ID,
        RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V1_DIGEST,
        RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V1_VERSION,
        RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V2_DIGEST,
        RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V2_VERSION,
        RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V3_DIGEST,
        RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V3_VERSION,
        RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V4_DIGEST,
        RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V4_VERSION, RESOURCE_STAGE1_TOOL_PACKAGE_VERSION,
        RESOURCE_STAGE2_TOOL_PACKAGE_DIGEST, RESOURCE_STAGE2_TOOL_PACKAGE_ID,
        RESOURCE_STAGE2_TOOL_PACKAGE_LEGACY_V5_DIGEST,
        RESOURCE_STAGE2_TOOL_PACKAGE_LEGACY_V5_VERSION, RESOURCE_STAGE2_TOOL_PACKAGE_VERSION,
        RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST, RESOURCE_STAGE3_TOOL_PACKAGE_ID,
        RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST,
        RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION,
        RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_DIGEST,
        RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_VERSION, RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
    };

    fn resource_refs() -> Vec<LlmWorkbenchToolPackageRef> {
        vec![
            LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE1_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE1_TOOL_PACKAGE_VERSION,
                package_digest: RESOURCE_STAGE1_TOOL_PACKAGE_DIGEST.to_owned(),
            },
            LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE2_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE2_TOOL_PACKAGE_VERSION,
                package_digest: RESOURCE_STAGE2_TOOL_PACKAGE_DIGEST.to_owned(),
            },
            LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
                package_digest: RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
            },
        ]
    }

    #[test]
    fn browser_service_manifest_resolves_as_one_controlled_caller_neutral_package() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool_packages");
        let decoded: ToolPackageManifest = serde_json::from_slice(
            &fs::read(root.join("browser.service/manifest.json")).expect("browser manifest"),
        )
        .expect("decode browser manifest");
        for tool in &decoded.tools {
            if let Err(error) = jsonschema::validator_for(&tool.argument_schema) {
                panic!("{} has an invalid argument schema: {error}", tool.name);
            }
            tool.validate()
                .unwrap_or_else(|error| panic!("{} is invalid: {error}", tool.name));
        }
        let canonical = decoded
            .canonical_bytes()
            .expect("canonical browser manifest");
        assert_eq!(
            lower_sha256(&canonical),
            decoded.package_digest,
            "browser manifest digest"
        );
        let resolver = FileToolPackageResolver::new(root).expect("tool package root");
        let manifests = resolver
            .resolve_tool_packages(&[LlmWorkbenchToolPackageRef {
                package_id: BROWSER_SERVICE_TOOL_PACKAGE_ID.to_owned(),
                package_version: BROWSER_SERVICE_TOOL_PACKAGE_VERSION,
                package_digest: BROWSER_SERVICE_TOOL_PACKAGE_DIGEST.to_owned(),
            }])
            .expect("resolve browser service package");
        let manifest = &manifests[0];
        assert_eq!(manifest.package_id, BROWSER_SERVICE_TOOL_PACKAGE_ID);
        assert_eq!(
            manifest.package_version,
            BROWSER_SERVICE_TOOL_PACKAGE_VERSION
        );
        assert_eq!(manifest.package_digest, BROWSER_SERVICE_TOOL_PACKAGE_DIGEST);
        assert_eq!(
            manifest
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            [
                "browser_acquire",
                "browser_open",
                "browser_observe",
                "browser_find",
                "browser_act",
                "browser_capture",
                "browser_release",
                "browser_status",
                "browser_cancel",
                "browser_reconcile",
                "browser_navigate",
                "browser_refresh",
                "browser_wait",
                "browser_close",
                "browser_dom_source_fragment",
                "browser_extract",
            ]
        );
        assert_eq!(
            manifest
                .tools
                .iter()
                .map(|tool| tool.handler_ref.as_str())
                .collect::<Vec<_>>(),
            [
                BROWSER_SERVICE_ACQUIRE_OPERATION,
                BROWSER_SERVICE_OPEN_OPERATION,
                BROWSER_SERVICE_OBSERVE_OPERATION,
                BROWSER_SERVICE_FIND_OPERATION,
                BROWSER_SERVICE_ACT_OPERATION,
                BROWSER_SERVICE_CAPTURE_OPERATION,
                BROWSER_SERVICE_RELEASE_OPERATION,
                BROWSER_SERVICE_STATUS_OPERATION,
                BROWSER_SERVICE_CANCEL_OPERATION,
                BROWSER_SERVICE_RECONCILE_OPERATION,
                BROWSER_SERVICE_NAVIGATE_OPERATION,
                BROWSER_SERVICE_REFRESH_OPERATION,
                BROWSER_SERVICE_WAIT_OPERATION,
                BROWSER_SERVICE_CLOSE_OPERATION,
                BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION,
                BROWSER_SERVICE_EXTRACT_OPERATION,
            ]
        );
        assert!(manifest.tools.iter().all(|tool| {
            tool.host_operation.as_deref() == Some("llm.workbench.tool_packages.call")
                && tool.exposure_scope.as_deref() == Some("browser.service")
                && tool.required_capabilities == ["browser_automation", "tool_calling"]
        }));

        let encoded = serde_json::to_string(manifest)
            .expect("serialize manifest")
            .to_ascii_lowercase();
        for forbidden in [
            "raw_script",
            "javascript",
            "profile_path",
            "profile",
            "cookie",
            "webview2",
            "corewebview",
            "hwnd",
            "windows",
        ] {
            assert!(
                !encoded.contains(forbidden),
                "private or executable field leaked into manifest: {forbidden}"
            );
        }

        for tool in &manifest.tools {
            let root_schema = tool
                .argument_schema
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|reference| reference.strip_prefix("#/$defs/"))
                .and_then(|definition| tool.argument_schema.get("$defs")?.get(definition))
                .unwrap_or(&tool.argument_schema);
            assert_eq!(
                root_schema
                    .get("additionalProperties")
                    .and_then(Value::as_bool),
                Some(false),
                "{} must reject unknown top-level arguments",
                tool.name
            );
            let visible = tool.argument_schema.to_string().to_ascii_lowercase();
            for hidden in ["context", "caller", "authority_namespace", "subject_ref"] {
                assert!(
                    !visible.contains(&format!("\"{hidden}\"")),
                    "{} exposes host-injected field {hidden}",
                    tool.name
                );
            }
        }

        let capture = manifest
            .tools
            .iter()
            .find(|tool| tool.name == "browser_capture")
            .expect("capture tool")
            .argument_schema
            .to_string();
        assert!(!capture.contains("full_page"));
        assert!(!capture.contains("element"));
        let wait = manifest
            .tools
            .iter()
            .find(|tool| tool.name == "browser_wait")
            .expect("wait tool")
            .argument_schema
            .to_string();
        assert!(!wait.contains("network_quiet"));
        let extract = manifest
            .tools
            .iter()
            .find(|tool| tool.name == "browser_extract")
            .expect("extract tool")
            .argument_schema
            .to_string();
        assert!(!extract.contains("resume_from"));
        assert!(controlled_capability("browser_automation"));
    }

    #[test]
    fn resource_index_manifests_resolve_against_compiled_refs() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool_packages");
        let resolver = FileToolPackageResolver::new(root).expect("tool package root");
        let manifests = resolver
            .resolve_tool_packages(&resource_refs())
            .expect("resolve resource packages");
        assert_eq!(
            manifests
                .iter()
                .map(|manifest| manifest.package_id.as_str())
                .collect::<Vec<_>>(),
            [
                RESOURCE_STAGE1_TOOL_PACKAGE_ID,
                RESOURCE_STAGE2_TOOL_PACKAGE_ID,
                RESOURCE_STAGE3_TOOL_PACKAGE_ID,
            ]
        );
        let stage1_terminal_tools = manifests[0]
            .tools
            .iter()
            .filter(|tool| tool.completes_run_on_success)
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            stage1_terminal_tools,
            [
                "resource_stage1_complete_structure",
                "resource_stage1_submit_fact_row",
            ]
        );
        let stage2_submit = manifests[1]
            .tools
            .iter()
            .find(|tool| tool.name == "submit_stage2_node_result")
            .expect("Stage 2 submit tool");
        assert!(!stage2_submit.completes_run_on_success);
        assert_eq!(
            stage2_submit.completes_run_on_success_when,
            Some(ToolPackageCompletionPredicate {
                result_json_pointer: "/accepted".to_owned(),
                equals: serde_json::json!(true),
            })
        );
        let stage3_write = manifests[2]
            .tools
            .iter()
            .find(|tool| tool.name == "resource_stage3_write")
            .expect("Stage 3 write tool");
        assert!(!stage3_write.completes_run_on_success);
        assert_eq!(
            stage3_write.completes_run_on_success_when,
            Some(ToolPackageCompletionPredicate {
                result_json_pointer: "/finalized".to_owned(),
                equals: serde_json::json!(true),
            })
        );
    }

    #[test]
    fn frozen_stage3_v1_manifest_resolves_after_current_version_advances() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool_packages");
        let resolver = FileToolPackageResolver::new(root).expect("tool package root");
        let legacy = resolver
            .resolve_tool_packages(&[LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION,
                package_digest: RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST.to_owned(),
            }])
            .expect("resolve frozen Stage 3 v1 package");
        assert_eq!(legacy[0].package_version, 1);
        assert_eq!(
            legacy[0].package_digest,
            "164b2a126c481412f09211da32428990b8f19ae8fb34512afb5855a435f37fb6"
        );
        assert!(legacy[0].tools.iter().all(|tool| {
            !tool.completes_run_on_success && tool.completes_run_on_success_when.is_none()
        }));
    }

    #[test]
    fn immediately_previous_resource_manifests_resolve_after_current_versions_advance() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool_packages");
        let resolver = FileToolPackageResolver::new(root).expect("tool package root");
        for package_ref in [
            LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE1_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V4_VERSION,
                package_digest: RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V4_DIGEST.to_owned(),
            },
            LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE2_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE2_TOOL_PACKAGE_LEGACY_V5_VERSION,
                package_digest: RESOURCE_STAGE2_TOOL_PACKAGE_LEGACY_V5_DIGEST.to_owned(),
            },
            LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_VERSION,
                package_digest: RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_DIGEST.to_owned(),
            },
        ] {
            let resolved = resolver
                .resolve_tool_packages(std::slice::from_ref(&package_ref))
                .expect("frozen package");
            assert_eq!(resolved[0].package_version, package_ref.package_version);
            assert_eq!(resolved[0].package_digest, package_ref.package_digest);
        }
    }

    #[test]
    fn frozen_stage1_v1_manifest_resolves_after_current_version_advances() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool_packages");
        let resolver = FileToolPackageResolver::new(root).expect("tool package root");
        let legacy = resolver
            .resolve_tool_packages(&[LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE1_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V1_VERSION,
                package_digest: RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V1_DIGEST.to_owned(),
            }])
            .expect("resolve frozen Stage 1 v1 package");
        assert_eq!(legacy[0].package_version, 1);
        assert_eq!(
            legacy[0].package_digest,
            "e7478392d20e42c0e1d333c2320469b14bf51390eb8b0ef7773418a9e2c5cfb6"
        );
        let fact_hint = legacy[0]
            .tools
            .iter()
            .find(|tool| tool.name == "resource_stage1_submit_fact_row")
            .and_then(|tool| tool.exposure_planning_hint.as_deref())
            .expect("legacy Stage 1 fact hint");
        assert!(fact_hint.contains("合法格不要重复提交"));
    }

    #[test]
    fn frozen_stage1_v2_manifest_resolves_after_current_version_advances() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool_packages");
        let resolver = FileToolPackageResolver::new(root).expect("tool package root");
        let legacy = resolver
            .resolve_tool_packages(&[LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE1_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V2_VERSION,
                package_digest: RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V2_DIGEST.to_owned(),
            }])
            .expect("resolve frozen Stage 1 v2 package");
        assert_eq!(legacy[0].package_version, 2);
        assert_eq!(
            legacy[0].package_digest,
            "ec9df8ad6815d98b4615b6d0024cfc548f32284a48ca7ec55c1de281d3fd6506"
        );
        let fact_hint = legacy[0]
            .tools
            .iter()
            .find(|tool| tool.name == "resource_stage1_submit_fact_row")
            .and_then(|tool| tool.exposure_planning_hint.as_deref())
            .expect("legacy Stage 1 fact hint");
        assert!(fact_hint.contains("dirty=2 的 value 必须是无引号 JSON null"));
    }

    #[test]
    fn frozen_stage1_v3_manifest_resolves_after_current_version_advances() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool_packages");
        let resolver = FileToolPackageResolver::new(root).expect("tool package root");
        let legacy = resolver
            .resolve_tool_packages(&[LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE1_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V3_VERSION,
                package_digest: RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V3_DIGEST.to_owned(),
            }])
            .expect("resolve frozen Stage 1 v3 package");
        assert_eq!(legacy[0].package_version, 3);
        assert_eq!(
            legacy[0].package_digest,
            "f6f52c81010524d1886905dc96cc3384a09f7ce274a74920e4f9a4d446b2a1e5"
        );
        let fact_hint = legacy[0]
            .tools
            .iter()
            .find(|tool| tool.name == "resource_stage1_submit_fact_row")
            .and_then(|tool| tool.exposure_planning_hint.as_deref())
            .expect("legacy Stage 1 v3 fact hint");
        assert!(fact_hint.contains("dirty=2、value=null"));
    }

    #[test]
    fn frozen_manifest_resolution_does_not_depend_on_parsing_current() {
        let source_root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool_packages/resource_index.stage3");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "yichen-tool-package-{}-{nonce}",
            std::process::id()
        ));
        let package_root = root.join(RESOURCE_STAGE3_TOOL_PACKAGE_ID);
        let legacy_root = package_root.join("versions/1");
        fs::create_dir_all(&legacy_root).expect("legacy root");
        fs::write(package_root.join("manifest.json"), b"{").expect("invalid current");
        fs::copy(
            source_root.join("versions/1/manifest.json"),
            legacy_root.join("manifest.json"),
        )
        .expect("legacy manifest");

        let resolver = FileToolPackageResolver::new(&root).expect("tool package root");
        let resolved = resolver
            .resolve_tool_packages(&[LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION,
                package_digest: RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST.to_owned(),
            }])
            .expect("frozen manifest");
        assert_eq!(resolved[0].package_version, 1);
        fs::remove_dir_all(root).expect("cleanup test root");
    }

    #[test]
    fn resolver_rejects_a_ref_digest_that_does_not_match_the_manifest() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool_packages");
        let resolver = FileToolPackageResolver::new(root).expect("tool package root");
        let mut refs = resource_refs();
        refs[0].package_digest = "f".repeat(64);
        assert_eq!(
            resolver
                .resolve_tool_packages(&refs)
                .expect_err("mismatch must fail")
                .kind(),
            ToolPackageResolveErrorKind::ReferenceMismatch
        );
    }
}
