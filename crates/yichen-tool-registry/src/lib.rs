#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    YichenToolCallOrigin, YichenToolCallRequest, YichenToolCatalogBinding,
    YichenToolCatalogSnapshot, YichenToolDefinition, YichenToolDisclosure,
    YichenToolDisclosureBinding, YichenToolIdentityKind, YichenToolPackage,
    YichenToolPackageSummary, YichenToolSummary, YichenToolWorkspaceScope,
};

const DISCLOSURE_TTL_MS: u64 = 120_000;
const MAX_ACTIVE_DISCLOSURES: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryReloadOutcome {
    Unchanged,
    Replaced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRegistryErrorKind {
    InvalidContext,
    InvalidPackage,
    DuplicateTool,
    GenerationExhausted,
    SerializationFailed,
    RandomUnavailable,
    CatalogStale,
    ToolNotVisible,
    InvalidCall,
    ScopeMismatch,
    DisclosureInvalid,
    DisclosureExpired,
    DisclosureCapacityReached,
}

pub struct ToolRegistryError {
    kind: ToolRegistryErrorKind,
}

impl ToolRegistryError {
    const fn new(kind: ToolRegistryErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ToolRegistryErrorKind {
        self.kind
    }
}

impl fmt::Debug for ToolRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolRegistryError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ToolRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen tool registry error: {:?}", self.kind)
    }
}

impl std::error::Error for ToolRegistryError {}

/// Host-authenticated identity of the module invoking a standard tool.
///
/// This value is carried beside the public call DTO so tool arguments cannot
/// forge an ownership namespace.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct YichenToolCallerPrincipal {
    module_id: String,
    instance_id: String,
}

impl YichenToolCallerPrincipal {
    pub fn module(
        module_id: impl Into<String>,
        instance_id: impl Into<String>,
    ) -> Result<Self, ToolRegistryError> {
        let principal = Self {
            module_id: module_id.into(),
            instance_id: instance_id.into(),
        };
        principal.validate()?;
        Ok(principal)
    }

    pub fn system(module_id: impl Into<String>) -> Result<Self, ToolRegistryError> {
        Self::module(module_id, "system")
    }

    #[must_use]
    pub fn module_id(&self) -> &str {
        &self.module_id
    }

    #[must_use]
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn validate(&self) -> Result<(), ToolRegistryError> {
        if !valid_namespace(&self.module_id) || !valid_identifier(&self.instance_id) {
            return Err(ToolRegistryError::new(
                ToolRegistryErrorKind::InvalidContext,
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YichenToolVisibilityContext {
    pub actor_id: String,
    pub workspace_id: String,
    pub caller_principal: YichenToolCallerPrincipal,
    pub workspace_scope: YichenToolWorkspaceScope,
    pub identity_kind: YichenToolIdentityKind,
    pub visible_provider_modules: Option<BTreeSet<String>>,
    pub granted_permissions: BTreeSet<String>,
}

impl YichenToolVisibilityContext {
    pub fn validate(&self) -> Result<(), ToolRegistryError> {
        if !valid_identifier(&self.actor_id) || !valid_identifier(&self.workspace_id) {
            return Err(ToolRegistryError::new(
                ToolRegistryErrorKind::InvalidContext,
            ));
        }
        self.caller_principal.validate()?;
        if self
            .visible_provider_modules
            .as_ref()
            .is_some_and(|modules| modules.iter().any(|value| !valid_namespace(value)))
            || self
                .granted_permissions
                .iter()
                .any(|value| !valid_namespace(value))
        {
            return Err(ToolRegistryError::new(
                ToolRegistryErrorKind::InvalidContext,
            ));
        }
        Ok(())
    }
}

#[derive(Clone)]
struct DisclosureRecord {
    receipt: YichenToolDisclosureBinding,
    context_hash: String,
}

pub struct YichenToolRegistry {
    generation: u64,
    source_hash: String,
    packages: BTreeMap<String, YichenToolPackage>,
    tools: BTreeMap<String, YichenToolDefinition>,
    disclosures: HashMap<String, DisclosureRecord>,
}

impl Default for YichenToolRegistry {
    fn default() -> Self {
        Self {
            generation: 0,
            source_hash: hash_bytes(b"[]"),
            packages: BTreeMap::new(),
            tools: BTreeMap::new(),
            disclosures: HashMap::new(),
        }
    }
}

impl YichenToolRegistry {
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn replace_all(
        &mut self,
        mut packages: Vec<YichenToolPackage>,
    ) -> Result<RegistryReloadOutcome, ToolRegistryError> {
        packages.sort_by(|left, right| left.package_id.cmp(&right.package_id));
        if packages
            .windows(2)
            .any(|pair| pair[0].package_id == pair[1].package_id)
            || packages.iter().any(|package| {
                package.validate().is_err()
                    || package.tools.iter().any(|tool| {
                        jsonschema::validator_for(&tool.input_schema).is_err()
                            || jsonschema::validator_for(&tool.output_schema).is_err()
                    })
            })
        {
            return Err(ToolRegistryError::new(
                ToolRegistryErrorKind::InvalidPackage,
            ));
        }
        let mut tools = BTreeMap::new();
        for package in &packages {
            for tool in &package.tools {
                if tools.insert(tool.tool_id.clone(), tool.clone()).is_some() {
                    return Err(ToolRegistryError::new(ToolRegistryErrorKind::DuplicateTool));
                }
            }
        }
        let source_hash = hash_json(&packages)?;
        if source_hash == self.source_hash {
            return Ok(RegistryReloadOutcome::Unchanged);
        }
        let generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| ToolRegistryError::new(ToolRegistryErrorKind::GenerationExhausted))?;
        self.generation = generation;
        self.source_hash = source_hash;
        self.packages = packages
            .into_iter()
            .map(|package| (package.package_id.clone(), package))
            .collect();
        self.tools = tools;
        self.disclosures.clear();
        Ok(RegistryReloadOutcome::Replaced)
    }

    pub fn visible_catalog(
        &self,
        context: &YichenToolVisibilityContext,
    ) -> Result<YichenToolCatalogSnapshot, ToolRegistryError> {
        context.validate()?;
        let visible_tools = self
            .tools
            .values()
            .filter(|tool| is_visible(tool, context))
            .collect::<Vec<_>>();
        let tools = visible_tools
            .iter()
            .map(|tool| tool_summary(tool))
            .collect::<Vec<_>>();
        let packages = self
            .packages
            .values()
            .filter_map(|package| {
                let tool_ids = visible_tools
                    .iter()
                    .filter(|tool| tool.package_id == package.package_id)
                    .map(|tool| tool.tool_id.clone())
                    .collect::<Vec<_>>();
                (!tool_ids.is_empty()).then(|| package_summary(package, tool_ids))
            })
            .collect::<Vec<_>>();
        let context_hash = context_hash(context)?;
        let catalog_hash = hash_json(&json!({
            "generation": self.generation,
            "source_hash": self.source_hash,
            "context_hash": context_hash,
            "packages": packages,
            "tools": tools,
        }))?;
        let snapshot = YichenToolCatalogSnapshot {
            catalog: YichenToolCatalogBinding {
                generation: self.generation,
                catalog_hash,
            },
            packages,
            tools,
        };
        snapshot
            .validate()
            .map_err(|_| ToolRegistryError::new(ToolRegistryErrorKind::SerializationFailed))?;
        Ok(snapshot)
    }

    pub fn disclose(
        &mut self,
        context: &YichenToolVisibilityContext,
        catalog: &YichenToolCatalogBinding,
        tool_id: &str,
        now_unix_ms: u64,
    ) -> Result<YichenToolDisclosure, ToolRegistryError> {
        let current = self.visible_catalog(context)?;
        if &current.catalog != catalog {
            return Err(ToolRegistryError::new(ToolRegistryErrorKind::CatalogStale));
        }
        let definition = self
            .tools
            .get(tool_id)
            .filter(|tool| is_visible(tool, context))
            .cloned()
            .ok_or_else(|| ToolRegistryError::new(ToolRegistryErrorKind::ToolNotVisible))?;
        self.disclosures
            .retain(|_, record| record.receipt.expires_at_unix_ms > now_unix_ms);
        if self.disclosures.len() >= MAX_ACTIVE_DISCLOSURES {
            return Err(ToolRegistryError::new(
                ToolRegistryErrorKind::DisclosureCapacityReached,
            ));
        }
        let expires_at_unix_ms = now_unix_ms
            .checked_add(DISCLOSURE_TTL_MS)
            .ok_or_else(|| ToolRegistryError::new(ToolRegistryErrorKind::DisclosureInvalid))?;
        let receipt = YichenToolDisclosureBinding {
            disclosure_id: random_hex(16)?,
            tool_id: definition.tool_id.clone(),
            definition_hash: hash_json(&definition)?,
            catalog: catalog.clone(),
            issued_at_unix_ms: now_unix_ms,
            expires_at_unix_ms,
        };
        receipt
            .validate()
            .map_err(|_| ToolRegistryError::new(ToolRegistryErrorKind::DisclosureInvalid))?;
        let disclosure = YichenToolDisclosure {
            receipt: receipt.clone(),
            definition,
        };
        disclosure
            .validate()
            .map_err(|_| ToolRegistryError::new(ToolRegistryErrorKind::DisclosureInvalid))?;
        self.disclosures.insert(
            receipt.disclosure_id.clone(),
            DisclosureRecord {
                receipt,
                context_hash: context_hash(context)?,
            },
        );
        Ok(disclosure)
    }

    pub fn resolve_call(
        &self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolCallRequest,
        now_unix_ms: u64,
    ) -> Result<YichenToolDefinition, ToolRegistryError> {
        request
            .validate()
            .map_err(|_| ToolRegistryError::new(ToolRegistryErrorKind::InvalidCall))?;
        context.validate()?;
        if request.scope.actor_id != context.actor_id
            || request.scope.workspace_id != context.workspace_id
        {
            return Err(ToolRegistryError::new(ToolRegistryErrorKind::ScopeMismatch));
        }
        let current = self.visible_catalog(context)?;
        if current.catalog != request.catalog {
            return Err(ToolRegistryError::new(ToolRegistryErrorKind::CatalogStale));
        }
        let definition = self
            .tools
            .get(&request.tool_id)
            .filter(|tool| is_visible(tool, context))
            .ok_or_else(|| ToolRegistryError::new(ToolRegistryErrorKind::ToolNotVisible))?;
        if request.origin == YichenToolCallOrigin::BeichenGateway {
            let supplied = request
                .disclosure
                .as_ref()
                .ok_or_else(|| ToolRegistryError::new(ToolRegistryErrorKind::DisclosureInvalid))?;
            let stored = self
                .disclosures
                .get(&supplied.disclosure_id)
                .ok_or_else(|| ToolRegistryError::new(ToolRegistryErrorKind::DisclosureInvalid))?;
            if stored.receipt.expires_at_unix_ms <= now_unix_ms {
                return Err(ToolRegistryError::new(
                    ToolRegistryErrorKind::DisclosureExpired,
                ));
            }
            if stored.receipt != *supplied
                || stored.context_hash != context_hash(context)?
                || supplied.definition_hash != hash_json(definition)?
            {
                return Err(ToolRegistryError::new(
                    ToolRegistryErrorKind::DisclosureInvalid,
                ));
            }
        }
        Ok(definition.clone())
    }
}

fn is_visible(tool: &YichenToolDefinition, context: &YichenToolVisibilityContext) -> bool {
    tool.workspace_scopes.contains(&context.workspace_scope)
        && tool.identity_kinds.contains(&context.identity_kind)
        && context
            .visible_provider_modules
            .as_ref()
            .is_none_or(|modules| modules.contains(&tool.provider_module))
        && tool
            .required_permissions
            .iter()
            .all(|permission| context.granted_permissions.contains(permission))
}

fn tool_summary(tool: &YichenToolDefinition) -> YichenToolSummary {
    YichenToolSummary {
        tool_id: tool.tool_id.clone(),
        package_id: tool.package_id.clone(),
        version: tool.version.clone(),
        display_name: tool.display_name.clone(),
        summary: tool.summary.clone(),
        execution_mode: tool.execution_mode,
        side_effect: tool.side_effect,
        risk: tool.risk,
        confirmation_policy: tool.confirmation_policy,
    }
}

fn package_summary(package: &YichenToolPackage, tool_ids: Vec<String>) -> YichenToolPackageSummary {
    YichenToolPackageSummary {
        package_id: package.package_id.clone(),
        version: package.version.clone(),
        display_name: package.display_name.clone(),
        summary: package.summary.clone(),
        tool_ids,
    }
}

fn context_hash(context: &YichenToolVisibilityContext) -> Result<String, ToolRegistryError> {
    hash_json(&json!({
        "actor_id": context.actor_id,
        "workspace_id": context.workspace_id,
        "workspace_scope": context.workspace_scope,
        "identity_kind": context.identity_kind,
        "visible_provider_modules": context.visible_provider_modules,
        "granted_permissions": context.granted_permissions,
    }))
}

fn hash_json<T: serde::Serialize>(value: &T) -> Result<String, ToolRegistryError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| ToolRegistryError::new(ToolRegistryErrorKind::SerializationFailed))?;
    Ok(hash_bytes(&bytes))
}

fn hash_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn random_hex(byte_length: usize) -> Result<String, ToolRegistryError> {
    let mut bytes = vec![0_u8; byte_length];
    getrandom::fill(&mut bytes)
        .map_err(|_| ToolRegistryError::new(ToolRegistryErrorKind::RandomUnavailable))?;
    if bytes.iter().all(|byte| *byte == 0) {
        return Err(ToolRegistryError::new(
            ToolRegistryErrorKind::RandomUnavailable,
        ));
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

fn valid_namespace(value: &str) -> bool {
    valid_identifier(value)
        && value.split('.').count() >= 2
        && value.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use yichen_contracts::{
        ConfirmationRisk, YichenToolCallScope, YichenToolConfirmationPolicy,
        YichenToolExecutionLimits, YichenToolExecutionMode, YichenToolSideEffect,
    };

    use super::*;

    fn schema() -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn package(version: &str) -> YichenToolPackage {
        YichenToolPackage {
            package_id: "yichen.resource".to_owned(),
            version: version.to_owned(),
            display_name: "Resource tools".to_owned(),
            summary: "Deterministic resource operations.".to_owned(),
            manual_ref: "manual.resource".to_owned(),
            provider_module: "module.resource".to_owned(),
            tools: vec![YichenToolDefinition {
                tool_id: "yichen.resource.read".to_owned(),
                package_id: "yichen.resource".to_owned(),
                version: version.to_owned(),
                display_name: "Read resource".to_owned(),
                summary: "Read committed resource metadata.".to_owned(),
                input_schema: schema(),
                output_schema: schema(),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![
                    YichenToolWorkspaceScope::Personal,
                    YichenToolWorkspaceScope::Server,
                ],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["resource.view".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 5_000,
                    max_result_bytes: 65_536,
                    max_concurrency: 4,
                }),
                manual_ref: "manual.resource_read".to_owned(),
                provider_module: "module.resource".to_owned(),
            }],
        }
    }

    fn context(permission: bool) -> YichenToolVisibilityContext {
        YichenToolVisibilityContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: YichenToolCallerPrincipal::system("module.registry_test")
                .expect("test caller principal"),
            workspace_scope: YichenToolWorkspaceScope::Personal,
            identity_kind: YichenToolIdentityKind::FormalDevice,
            visible_provider_modules: None,
            granted_permissions: if permission {
                BTreeSet::from(["resource.view".to_owned()])
            } else {
                BTreeSet::new()
            },
        }
    }

    fn call(
        catalog: YichenToolCatalogBinding,
        disclosure: Option<YichenToolDisclosureBinding>,
    ) -> YichenToolCallRequest {
        YichenToolCallRequest {
            call_id: "call-01".to_owned(),
            tool_id: "yichen.resource.read".to_owned(),
            origin: YichenToolCallOrigin::BeichenGateway,
            scope: YichenToolCallScope {
                actor_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
            },
            catalog,
            disclosure,
            arguments: json!({}),
            idempotency: None,
            approved_confirmation: None,
        }
    }

    #[test]
    fn identical_reload_is_stable_and_real_change_advances_generation() {
        let mut registry = YichenToolRegistry::default();
        assert_eq!(
            registry.replace_all(vec![package("0.1.0")]).expect("load"),
            RegistryReloadOutcome::Replaced
        );
        let first = registry
            .visible_catalog(&context(true))
            .expect("first catalog");
        assert_eq!(registry.generation(), 1);
        assert_eq!(
            registry
                .replace_all(vec![package("0.1.0")])
                .expect("reload"),
            RegistryReloadOutcome::Unchanged
        );
        assert_eq!(
            registry
                .visible_catalog(&context(true))
                .expect("same catalog"),
            first
        );
        registry
            .replace_all(vec![package("0.1.1")])
            .expect("changed reload");
        assert_eq!(registry.generation(), 2);
        assert_ne!(
            registry
                .visible_catalog(&context(true))
                .expect("changed catalog")
                .catalog,
            first.catalog
        );
    }

    #[test]
    fn projection_filters_module_permission_workspace_and_identity() {
        let mut registry = YichenToolRegistry::default();
        registry.replace_all(vec![package("0.1.0")]).expect("load");
        assert!(
            registry
                .visible_catalog(&context(false))
                .expect("catalog")
                .tools
                .is_empty()
        );
        let mut hidden_module = context(true);
        hidden_module.visible_provider_modules = Some(BTreeSet::new());
        assert!(
            registry
                .visible_catalog(&hidden_module)
                .expect("catalog")
                .tools
                .is_empty()
        );
        let visible = registry.visible_catalog(&context(true)).expect("catalog");
        assert_eq!(visible.tools.len(), 1);
        assert_eq!(visible.packages[0].tool_ids, vec!["yichen.resource.read"]);
    }

    #[test]
    fn disclosure_is_required_current_scoped_and_expiring() {
        let mut registry = YichenToolRegistry::default();
        registry.replace_all(vec![package("0.1.0")]).expect("load");
        let context = context(true);
        let catalog = registry.visible_catalog(&context).expect("catalog").catalog;
        let disclosure = registry
            .disclose(&context, &catalog, "yichen.resource.read", 100)
            .expect("disclosure");
        assert!(
            registry
                .resolve_call(
                    &context,
                    &call(catalog.clone(), Some(disclosure.receipt.clone())),
                    101,
                )
                .is_ok()
        );
        assert_eq!(
            registry
                .resolve_call(&context, &call(catalog, Some(disclosure.receipt)), 120_100,)
                .expect_err("expired")
                .kind(),
            ToolRegistryErrorKind::DisclosureExpired
        );
    }

    #[test]
    fn changed_reload_rejects_old_catalog_and_disclosure() {
        let mut registry = YichenToolRegistry::default();
        registry.replace_all(vec![package("0.1.0")]).expect("load");
        let context = context(true);
        let old = registry.visible_catalog(&context).expect("catalog").catalog;
        let disclosure = registry
            .disclose(&context, &old, "yichen.resource.read", 100)
            .expect("disclosure");
        registry
            .replace_all(vec![package("0.1.1")])
            .expect("reload");
        assert_eq!(
            registry
                .resolve_call(&context, &call(old, Some(disclosure.receipt)), 101)
                .expect_err("stale")
                .kind(),
            ToolRegistryErrorKind::CatalogStale
        );
    }

    #[test]
    fn malformed_json_schema_rejects_the_complete_reload() {
        let mut invalid = package("0.1.0");
        invalid.tools[0].input_schema = json!({"type": "object", "required": "bad"});
        let mut registry = YichenToolRegistry::default();
        assert_eq!(
            registry
                .replace_all(vec![invalid])
                .expect_err("invalid schema")
                .kind(),
            ToolRegistryErrorKind::InvalidPackage
        );
        assert_eq!(registry.generation(), 0);
    }
}
