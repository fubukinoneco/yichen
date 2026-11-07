use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    COMPONENT_RUNTIME_CONTRACT_VERSION, COMPONENT_RUNTIME_DESCRIPTOR_PATH,
    COMPONENT_RUNTIME_MAX_CODE_BYTES, COMPONENT_RUNTIME_MAX_DESCRIPTOR_BYTES,
    COMPONENT_RUNTIME_MAX_MEMBERS, COMPONENT_RUNTIME_MAX_UNPACKED_BYTES, ComponentAuthorManifest,
    ComponentAuthorRenderTarget, ComponentPackageKind, ComponentRuntimeArtifactDescriptor,
    ComponentRuntimeAssetDeclaration, ComponentRuntimeAssetRole, ComponentRuntimePackageMetadata,
    ComponentTrustLevel, validate_component_runtime_path,
};

/// Already bounded, decompressed regular ZIP leaves. The archive owner must
/// reject encryption, links, unsupported compression and container bombs first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentRuntimePackageMember {
    pub path: String,
    pub bytes: Vec<u8>,
}

/// Verified byte/declaration closure only. This cannot be deserialized, grants
/// no execution or permissions, and does not replace native bootstrap checks,
/// installation review, local confirmation, or the isolated realm boundary.
#[derive(Clone, Debug)]
pub struct VerifiedComponentRuntimePackage {
    descriptor: ComponentRuntimeArtifactDescriptor,
    author_manifest: ComponentAuthorManifest,
    metadata: ComponentRuntimePackageMetadata,
    schemas: BTreeMap<String, Value>,
    members: BTreeMap<String, Arc<[u8]>>,
    version_digest: String,
}

impl VerifiedComponentRuntimePackage {
    #[must_use]
    pub fn descriptor(&self) -> &ComponentRuntimeArtifactDescriptor {
        &self.descriptor
    }

    #[must_use]
    pub fn author_manifest(&self) -> &ComponentAuthorManifest {
        &self.author_manifest
    }

    #[must_use]
    pub fn metadata(&self) -> &ComponentRuntimePackageMetadata {
        &self.metadata
    }

    #[must_use]
    pub fn schemas(&self) -> &BTreeMap<String, Value> {
        &self.schemas
    }

    /// Includes descriptor, documentation and metadata so a cold reload can
    /// repeat the exact verifier, not reconstruct a second manifest from rows.
    #[must_use]
    pub fn members(&self) -> &BTreeMap<String, Arc<[u8]>> {
        &self.members
    }

    #[must_use]
    pub fn asset(&self, path: &str) -> Option<&Arc<[u8]>> {
        self.members.get(path)
    }

    #[must_use]
    pub fn version_digest(&self) -> &str {
        &self.version_digest
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentRuntimePackageErrorKind {
    InvalidPath,
    DuplicateMember,
    BudgetExceeded,
    DescriptorMissing,
    DescriptorInvalid,
    AssetMissing,
    AssetMismatch,
    UnexpectedMember,
    MetadataInvalid,
    ManifestInvalid,
    RendererMismatch,
    SchemaInvalid,
    WorkerMismatch,
    WorkerBootstrapMismatch,
    ImageInvalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentRuntimePackageError {
    kind: ComponentRuntimePackageErrorKind,
    path: Option<String>,
}

impl ComponentRuntimePackageError {
    #[must_use]
    pub const fn kind(&self) -> ComponentRuntimePackageErrorKind {
        self.kind
    }

    #[must_use]
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }
}

impl fmt::Display for ComponentRuntimePackageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "component runtime package: {:?}", self.kind)?;
        if let Some(path) = &self.path {
            write!(formatter, " ({path})")?;
        }
        Ok(())
    }
}

impl std::error::Error for ComponentRuntimePackageError {}

pub fn validate_component_runtime_package(
    input: impl IntoIterator<Item = ComponentRuntimePackageMember>,
) -> Result<VerifiedComponentRuntimePackage, ComponentRuntimePackageError> {
    use ComponentRuntimePackageErrorKind as Kind;

    let mut members = BTreeMap::<String, Arc<[u8]>>::new();
    let mut folded = BTreeSet::new();
    let mut total = 0usize;
    for member in input {
        validate_component_runtime_path(&member.path)
            .map_err(|_| error(Kind::InvalidPath, Some(&member.path)))?;
        if members.len() >= COMPONENT_RUNTIME_MAX_MEMBERS
            || member.bytes.len() > COMPONENT_RUNTIME_MAX_CODE_BYTES
        {
            return Err(error(Kind::BudgetExceeded, Some(&member.path)));
        }
        total = total
            .checked_add(member.bytes.len())
            .ok_or_else(|| error(Kind::BudgetExceeded, None))?;
        if total > COMPONENT_RUNTIME_MAX_UNPACKED_BYTES {
            return Err(error(Kind::BudgetExceeded, None));
        }
        if !folded.insert(member.path.to_ascii_lowercase()) {
            return Err(error(Kind::DuplicateMember, Some(&member.path)));
        }
        members.insert(member.path, Arc::from(member.bytes));
    }
    reject_file_directory_collisions(&members)?;
    let descriptor_bytes = members
        .get(COMPONENT_RUNTIME_DESCRIPTOR_PATH)
        .ok_or_else(|| error(Kind::DescriptorMissing, None))?;
    if descriptor_bytes.is_empty()
        || descriptor_bytes.len() > COMPONENT_RUNTIME_MAX_DESCRIPTOR_BYTES
    {
        return Err(error(
            Kind::BudgetExceeded,
            Some(COMPONENT_RUNTIME_DESCRIPTOR_PATH),
        ));
    }
    let descriptor: ComponentRuntimeArtifactDescriptor =
        serde_json::from_slice(descriptor_bytes)
            .map_err(|_| error(Kind::DescriptorInvalid, None))?;
    descriptor
        .validate()
        .map_err(|_| error(Kind::DescriptorInvalid, None))?;

    let declared = descriptor
        .assets
        .iter()
        .map(|asset| (asset.path.as_str(), asset))
        .collect::<BTreeMap<_, _>>();
    if members.len() != declared.len() + 1 {
        return Err(error(Kind::UnexpectedMember, None));
    }
    for (path, bytes) in &members {
        if path == COMPONENT_RUNTIME_DESCRIPTOR_PATH {
            continue;
        }
        let asset = declared
            .get(path.as_str())
            .ok_or_else(|| error(Kind::UnexpectedMember, Some(path)))?;
        if bytes.len() as u64 != asset.size_bytes || sha256(bytes) != asset.sha256 {
            return Err(error(Kind::AssetMismatch, Some(path)));
        }
        validate_asset_content(asset, bytes)?;
    }
    for path in declared.keys() {
        if !members.contains_key(*path) {
            return Err(error(Kind::AssetMissing, Some(path)));
        }
    }

    require_role(
        &declared,
        "component.json",
        ComponentRuntimeAssetRole::AuthorManifest,
    )?;
    require_role(
        &declared,
        "manifest.json",
        ComponentRuntimeAssetRole::PackageManifest,
    )?;
    require_role(
        &declared,
        "README.md",
        ComponentRuntimeAssetRole::Documentation,
    )?;
    require_role(
        &declared,
        "COMPONENT.md",
        ComponentRuntimeAssetRole::Documentation,
    )?;
    let author_manifest: ComponentAuthorManifest =
        serde_json::from_slice(&members["component.json"])
            .map_err(|_| error(Kind::ManifestInvalid, Some("component.json")))?;
    author_manifest
        .validate()
        .map_err(|_| error(Kind::ManifestInvalid, Some("component.json")))?;
    let runtime_manifest = crate::compile_author_manifest(&author_manifest)
        .map_err(|_| error(Kind::ManifestInvalid, Some("component.json")))?;
    crate::validate_manifest(&runtime_manifest)
        .map_err(|_| error(Kind::ManifestInvalid, Some("component.json")))?;
    if author_manifest.trust_level != ComponentTrustLevel::TrustedLocal
        || descriptor.component_id != author_manifest.component_id
        || descriptor.component_version != author_manifest.component_version
        || descriptor.provider_id != author_manifest.provider_id
    {
        return Err(error(Kind::ManifestInvalid, Some("component.json")));
    }
    let metadata: ComponentRuntimePackageMetadata =
        serde_json::from_slice(&members["manifest.json"])
            .map_err(|_| error(Kind::MetadataInvalid, Some("manifest.json")))?;
    if metadata.schema_version != COMPONENT_RUNTIME_CONTRACT_VERSION
        || metadata.package_kind != ComponentPackageKind::Component
        || metadata.package_id != descriptor.package_id
        || metadata.component_id != descriptor.component_id
        || metadata.component_version != descriptor.component_version
        || metadata.author_manifest_file != "component.json"
        || metadata.runtime_descriptor_file != COMPONENT_RUNTIME_DESCRIPTOR_PATH
        || metadata.contains_user_data
        || !metadata.requires_llm_review
        || !metadata.requires_user_confirmation
    {
        return Err(error(Kind::MetadataInvalid, Some("manifest.json")));
    }
    let mut referenced = BTreeSet::<&str>::from([
        "component.json",
        "manifest.json",
        "README.md",
        "COMPONENT.md",
    ]);
    validate_renderers(&descriptor, &author_manifest, &declared, &mut referenced)?;
    let mut schemas = BTreeMap::new();
    for asset in descriptor
        .assets
        .iter()
        .filter(|asset| asset.role == ComponentRuntimeAssetRole::Schema)
    {
        let schema: Value = serde_json::from_slice(&members[&asset.path])
            .map_err(|_| error(Kind::SchemaInvalid, Some(&asset.path)))?;
        if !schema.is_object() || !local_schema_references(&schema) {
            return Err(error(Kind::SchemaInvalid, Some(&asset.path)));
        }
        schemas.insert(asset.path.clone(), schema);
        referenced.insert(&asset.path);
    }
    for schema_ref in author_manifest
        .content
        .content_tools
        .iter()
        .flat_map(|tool| [&tool.input_schema_ref, &tool.output_schema_ref])
        .chain([&author_manifest.instance_rules.status_summary.schema_ref])
    {
        if !schemas.contains_key(schema_ref) {
            return Err(error(Kind::SchemaInvalid, Some(schema_ref)));
        }
    }
    crate::status::validate_author_status_schema(
        &author_manifest,
        &schemas[&author_manifest.instance_rules.status_summary.schema_ref],
    )
    .map_err(|_| {
        error(
            Kind::SchemaInvalid,
            Some(&author_manifest.instance_rules.status_summary.schema_ref),
        )
    })?;
    validate_workers(&descriptor, &declared, &members, &mut referenced)?;
    for asset in &descriptor.assets {
        if asset.role == ComponentRuntimeAssetRole::Image {
            referenced.insert(&asset.path);
        }
        if !referenced.contains(asset.path.as_str()) {
            return Err(error(Kind::UnexpectedMember, Some(&asset.path)));
        }
    }
    let version_digest = package_version_digest(&members, &declared)?;
    Ok(VerifiedComponentRuntimePackage {
        descriptor,
        author_manifest,
        metadata,
        schemas,
        members,
        version_digest,
    })
}

fn validate_renderers<'a>(
    descriptor: &'a ComponentRuntimeArtifactDescriptor,
    manifest: &ComponentAuthorManifest,
    assets: &BTreeMap<&str, &ComponentRuntimeAssetDeclaration>,
    referenced: &mut BTreeSet<&'a str>,
) -> Result<(), ComponentRuntimePackageError> {
    use ComponentRuntimePackageErrorKind as Kind;
    if descriptor.renderers.len() != manifest.content.render_targets.len() {
        return Err(error(Kind::RendererMismatch, None));
    }
    for target in &manifest.content.render_targets {
        let ComponentAuthorRenderTarget::TrustedLocalBundle {
            render_target_id,
            bundle_id,
            export_id,
        } = target
        else {
            return Err(error(Kind::RendererMismatch, None));
        };
        let renderer = descriptor
            .renderers
            .iter()
            .find(|renderer| &renderer.render_target_id == render_target_id)
            .ok_or_else(|| error(Kind::RendererMismatch, None))?;
        if &renderer.bundle_id != bundle_id || &renderer.export_id != export_id {
            return Err(error(Kind::RendererMismatch, None));
        }
        require_role(
            assets,
            &renderer.script_path,
            ComponentRuntimeAssetRole::RendererScript,
        )?;
        require_role(
            assets,
            &renderer.style_path,
            ComponentRuntimeAssetRole::RendererStyle,
        )?;
        referenced.insert(&renderer.script_path);
        referenced.insert(&renderer.style_path);
    }
    Ok(())
}

fn validate_workers<'a>(
    descriptor: &'a ComponentRuntimeArtifactDescriptor,
    assets: &BTreeMap<&str, &ComponentRuntimeAssetDeclaration>,
    members: &BTreeMap<String, Arc<[u8]>>,
    referenced: &mut BTreeSet<&'a str>,
) -> Result<(), ComponentRuntimePackageError> {
    use ComponentRuntimePackageErrorKind as Kind;
    let Some(tools) = &descriptor.private_tools else {
        return Ok(());
    };
    require_role(
        assets,
        &tools.bootstrap_prefix_path,
        ComponentRuntimeAssetRole::PrivateToolBootstrap,
    )?;
    require_role(
        assets,
        &tools.bootstrap_suffix_path,
        ComponentRuntimeAssetRole::PrivateToolBootstrap,
    )?;
    referenced.insert(&tools.bootstrap_prefix_path);
    referenced.insert(&tools.bootstrap_suffix_path);
    let prefix = &members[&tools.bootstrap_prefix_path];
    let suffix = &members[&tools.bootstrap_suffix_path];
    for module in &tools.modules {
        let asset = require_role(
            assets,
            &module.worker_path,
            ComponentRuntimeAssetRole::PrivateToolWorker,
        )?;
        let worker = &members[&module.worker_path];
        if module.worker_sha256 != asset.sha256
            || module.size_bytes != asset.size_bytes
            || worker.len() <= prefix.len() + suffix.len()
            || !worker.starts_with(prefix)
            || !worker.ends_with(suffix)
        {
            return Err(error(
                Kind::WorkerBootstrapMismatch,
                Some(&module.worker_path),
            ));
        }
        let graph = serde_json::to_vec(&module.source_files)
            .map_err(|_| error(Kind::WorkerMismatch, None))?;
        if sha256(&graph) != module.source_graph_sha256 {
            return Err(error(Kind::WorkerMismatch, Some(&module.worker_path)));
        }
        referenced.insert(&module.worker_path);
    }
    Ok(())
}

fn validate_asset_content(
    asset: &ComponentRuntimeAssetDeclaration,
    bytes: &[u8],
) -> Result<(), ComponentRuntimePackageError> {
    use ComponentRuntimePackageErrorKind as Kind;
    if asset.role == ComponentRuntimeAssetRole::Image {
        let valid = match asset.mime.as_str() {
            "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
            "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
            "image/webp" => {
                bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP"
            }
            _ => false,
        };
        if !valid {
            return Err(error(Kind::ImageInvalid, Some(&asset.path)));
        }
        return Ok(());
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| error(Kind::AssetMismatch, Some(&asset.path)))?;
    if text.contains('\0') || text.starts_with('\u{feff}') {
        return Err(error(Kind::AssetMismatch, Some(&asset.path)));
    }
    Ok(())
}

fn require_role<'a>(
    assets: &BTreeMap<&str, &'a ComponentRuntimeAssetDeclaration>,
    path: &str,
    role: ComponentRuntimeAssetRole,
) -> Result<&'a ComponentRuntimeAssetDeclaration, ComponentRuntimePackageError> {
    let asset = assets
        .get(path)
        .ok_or_else(|| error(ComponentRuntimePackageErrorKind::AssetMissing, Some(path)))?;
    if asset.role != role {
        return Err(error(
            ComponentRuntimePackageErrorKind::AssetMismatch,
            Some(path),
        ));
    }
    Ok(asset)
}

fn reject_file_directory_collisions(
    members: &BTreeMap<String, Arc<[u8]>>,
) -> Result<(), ComponentRuntimePackageError> {
    let paths = members
        .keys()
        .map(|path| path.to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    for path in &paths {
        for (index, _) in path.match_indices('/') {
            if paths.contains(&path[..index]) {
                return Err(error(
                    ComponentRuntimePackageErrorKind::DuplicateMember,
                    Some(path),
                ));
            }
        }
    }
    Ok(())
}

fn local_schema_references(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().all(|(key, child)| {
            (!matches!(key.as_str(), "$ref" | "$dynamicRef" | "$recursiveRef")
                || child
                    .as_str()
                    .is_some_and(|reference| reference.starts_with('#')))
                && local_schema_references(child)
        }),
        Value::Array(array) => array.iter().all(local_schema_references),
        _ => true,
    }
}

fn package_version_digest(
    members: &BTreeMap<String, Arc<[u8]>>,
    assets: &BTreeMap<&str, &ComponentRuntimeAssetDeclaration>,
) -> Result<String, ComponentRuntimePackageError> {
    #[derive(Serialize)]
    struct MemberDigest<'a> {
        path: &'a str,
        sha256: String,
        size_bytes: u64,
    }
    let mut digests = Vec::with_capacity(members.len());
    for (path, bytes) in members {
        let digest = if path == COMPONENT_RUNTIME_DESCRIPTOR_PATH {
            sha256(bytes)
        } else {
            assets
                .get(path.as_str())
                .ok_or_else(|| {
                    error(
                        ComponentRuntimePackageErrorKind::UnexpectedMember,
                        Some(path),
                    )
                })?
                .sha256
                .clone()
        };
        digests.push(MemberDigest {
            path,
            sha256: digest,
            size_bytes: bytes.len() as u64,
        });
    }
    let bytes = serde_json::to_vec(&digests)
        .map_err(|_| error(ComponentRuntimePackageErrorKind::DescriptorInvalid, None))?;
    Ok(sha256(&bytes))
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn error(
    kind: ComponentRuntimePackageErrorKind,
    path: Option<&str>,
) -> ComponentRuntimePackageError {
    ComponentRuntimePackageError {
        kind,
        path: path.map(str::to_owned),
    }
}

#[cfg(test)]
#[path = "runtime_package_tests.rs"]
mod tests;
