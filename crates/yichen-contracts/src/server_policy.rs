use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    ContractValidationError, SERVER_ROLE_ADMINISTRATOR_ID, SERVER_ROLE_CORE_ADMINISTRATOR_ID,
    SERVER_ROLE_MEMBER_ID,
};

pub const SERVER_POLICY_SCHEMA_VERSION: u16 = 1;
// Retained only for decoding legacy member cards. Content authorization is role-based.
pub const SERVER_POLICY_DEFAULT_GROUP_ID: &str = "all_members";
pub const SERVER_POLICY_MAX_RULES: usize = 512;
pub const SERVER_POLICY_MAX_RULE_ROLES: usize = 32;
pub const SERVER_POLICY_MAX_ROLES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerRoleKind {
    CoreAdministrator,
    Administrator,
    Member,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerRoleDefinition {
    pub role_id: String,
    pub display_name: String,
    pub kind: ServerRoleKind,
    pub rank: u16,
    pub system_role: bool,
}

impl ServerRoleDefinition {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_role_id(&self.role_id)?;
        validate_visible("display_name", &self.display_name, 128)?;
        if self.rank == 0 {
            return Err(ContractValidationError::new("rank", "must be non-zero"));
        }
        let builtin_matches = match self.kind {
            ServerRoleKind::CoreAdministrator => {
                self.role_id == SERVER_ROLE_CORE_ADMINISTRATOR_ID && self.system_role
            }
            ServerRoleKind::Administrator => {
                self.role_id == SERVER_ROLE_ADMINISTRATOR_ID && self.system_role
            }
            ServerRoleKind::Member => self.role_id == SERVER_ROLE_MEMBER_ID && self.system_role,
            ServerRoleKind::Custom => {
                !self.system_role
                    && !matches!(
                        self.role_id.as_str(),
                        SERVER_ROLE_CORE_ADMINISTRATOR_ID
                            | SERVER_ROLE_ADMINISTRATOR_ID
                            | SERVER_ROLE_MEMBER_ID
                    )
            }
        };
        if !builtin_matches {
            return Err(ContractValidationError::new(
                "role_id",
                "must match the role kind and system-role status",
            ));
        }
        Ok(())
    }
}

#[must_use]
pub fn default_server_roles() -> Vec<ServerRoleDefinition> {
    vec![
        ServerRoleDefinition {
            role_id: SERVER_ROLE_ADMINISTRATOR_ID.to_owned(),
            display_name: "管理员".to_owned(),
            kind: ServerRoleKind::Administrator,
            rank: 200,
            system_role: true,
        },
        ServerRoleDefinition {
            role_id: SERVER_ROLE_CORE_ADMINISTRATOR_ID.to_owned(),
            display_name: "核心管理员".to_owned(),
            kind: ServerRoleKind::CoreAdministrator,
            rank: 300,
            system_role: true,
        },
        ServerRoleDefinition {
            role_id: SERVER_ROLE_MEMBER_ID.to_owned(),
            display_name: "普通用户".to_owned(),
            kind: ServerRoleKind::Member,
            rank: 100,
            system_role: true,
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerVisibilityTargetKind {
    FixedModule,
    Component,
    ResourceFolder,
    ForumBoard,
    Repository,
    ServiceShortcut,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerVisibilityTarget {
    pub kind: ServerVisibilityTargetKind,
    pub target_id: String,
}

impl ServerVisibilityTarget {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_target_id("target_id", &self.target_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerVisibilityRule {
    pub target: ServerVisibilityTarget,
    pub allowed_role_ids: Vec<String>,
}

impl ServerVisibilityRule {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.target.validate()?;
        validate_role_list(&self.allowed_role_ids, SERVER_POLICY_MAX_RULE_ROLES)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPolicySnapshot {
    pub schema_version: u16,
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub policy_generation: u64,
    pub roles: Vec<ServerRoleDefinition>,
    pub visibility_rules: Vec<ServerVisibilityRule>,
}

impl ServerPolicySnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != SERVER_POLICY_SCHEMA_VERSION || self.policy_generation == 0 {
            return Err(ContractValidationError::new(
                "schema_version",
                "or policy_generation is invalid",
            ));
        }
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_roles(&self.roles)?;
        let role_ids = self
            .roles
            .iter()
            .map(|role| role.role_id.as_str())
            .collect::<BTreeSet<_>>();
        if self.visibility_rules.len() > SERVER_POLICY_MAX_RULES {
            return Err(ContractValidationError::new(
                "visibility_rules",
                "must contain a bounded rule list",
            ));
        }
        let mut previous_target = None;
        for rule in &self.visibility_rules {
            rule.validate()?;
            if previous_target.is_some_and(|value: &ServerVisibilityTarget| value >= &rule.target) {
                return Err(ContractValidationError::new(
                    "visibility_rules",
                    "must be sorted and unique",
                ));
            }
            for role_id in &rule.allowed_role_ids {
                if !role_ids.contains(role_id.as_str()) {
                    return Err(ContractValidationError::new(
                        "visibility_rules",
                        "must only reference existing roles",
                    ));
                }
            }
            previous_target = Some(&rule.target);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPolicyUpdateRequest {
    pub workspace_id: String,
    pub actor_person_id: String,
    pub actor_device_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_policy_generation: u64,
    pub role_upserts: Vec<ServerRoleDefinition>,
    pub role_deletes: Vec<String>,
    pub visibility_upserts: Vec<ServerVisibilityRule>,
    pub visibility_deletes: Vec<ServerVisibilityTarget>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPolicyUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_lower_hex("actor_person_id", &self.actor_person_id, 64)?;
        validate_lower_hex("actor_device_id", &self.actor_device_id, 32)?;
        if self.expected_policy_generation == 0 || self.updated_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "expected_policy_generation",
                "and updated_at_unix_ms must be non-zero",
            ));
        }
        if self.role_upserts.len() > SERVER_POLICY_MAX_ROLES
            || self.role_deletes.len() > SERVER_POLICY_MAX_ROLES
            || self.visibility_upserts.len() > SERVER_POLICY_MAX_RULES
            || self.visibility_deletes.len() > SERVER_POLICY_MAX_RULES
        {
            return Err(ContractValidationError::new(
                "policy_update",
                "must contain bounded change sets",
            ));
        }
        for role in &self.role_upserts {
            role.validate()?;
        }
        for role_id in &self.role_deletes {
            validate_role_id(role_id)?;
            if matches!(
                role_id.as_str(),
                SERVER_ROLE_CORE_ADMINISTRATOR_ID
                    | SERVER_ROLE_ADMINISTRATOR_ID
                    | SERVER_ROLE_MEMBER_ID
            ) {
                return Err(ContractValidationError::new(
                    "role_deletes",
                    "system roles cannot be deleted",
                ));
            }
        }
        for rule in &self.visibility_upserts {
            rule.validate()?;
        }
        for target in &self.visibility_deletes {
            target.validate()?;
        }
        Ok(())
    }
}

pub(crate) fn validate_roles(
    roles: &[ServerRoleDefinition],
) -> Result<(), ContractValidationError> {
    if roles.len() < 3 || roles.len() > SERVER_POLICY_MAX_ROLES {
        return Err(ContractValidationError::new(
            "roles",
            "must contain the bounded server role set",
        ));
    }
    let mut ids = BTreeSet::new();
    let mut previous = None;
    for role in roles {
        role.validate()?;
        if previous.is_some_and(|value: &String| value >= &role.role_id)
            || !ids.insert(role.role_id.clone())
        {
            return Err(ContractValidationError::new(
                "roles",
                "must be sorted and unique",
            ));
        }
        previous = Some(&role.role_id);
    }
    for required in [
        SERVER_ROLE_CORE_ADMINISTRATOR_ID,
        SERVER_ROLE_ADMINISTRATOR_ID,
        SERVER_ROLE_MEMBER_ID,
    ] {
        if !ids.contains(required) {
            return Err(ContractValidationError::new(
                "roles",
                "must include all system roles",
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerVisibilityDecisionKind {
    Allowed,
    StaleSessionPolicy,
    MemberInactive,
    TargetNotVisible,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerVisibilityDecisionRequest {
    pub workspace_id: String,
    pub session_id: String,
    pub member_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub session_policy_generation: u64,
    pub target: ServerVisibilityTarget,
}

impl ServerVisibilityDecisionRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_lower_hex("session_id", &self.session_id, 32)?;
        validate_lower_hex("member_id", &self.member_id, 32)?;
        if self.session_policy_generation == 0 {
            return Err(ContractValidationError::new(
                "session_policy_generation",
                "must be non-zero",
            ));
        }
        self.target.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerVisibilityDecision {
    pub allowed: bool,
    pub kind: ServerVisibilityDecisionKind,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub current_policy_generation: u64,
}

impl ServerVisibilityDecision {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.current_policy_generation == 0 {
            return Err(ContractValidationError::new(
                "current_policy_generation",
                "must be non-zero",
            ));
        }
        if self.allowed != (self.kind == ServerVisibilityDecisionKind::Allowed) {
            return Err(ContractValidationError::new(
                "allowed",
                "must match the decision kind",
            ));
        }
        Ok(())
    }
}

fn validate_role_list(
    role_ids: &[String],
    max_roles: usize,
) -> Result<(), ContractValidationError> {
    if role_ids.is_empty() || role_ids.len() > max_roles {
        return Err(ContractValidationError::new(
            "role_ids",
            "must contain a bounded non-empty role list",
        ));
    }
    let mut previous = None;
    for role_id in role_ids {
        validate_role_id(role_id)?;
        if previous.is_some_and(|value: &String| value >= role_id) {
            return Err(ContractValidationError::new(
                "role_ids",
                "must be sorted and unique",
            ));
        }
        previous = Some(role_id);
    }
    Ok(())
}

fn validate_role_id(role_id: &str) -> Result<(), ContractValidationError> {
    if role_id.is_empty()
        || role_id.len() > 64
        || !role_id.is_ascii()
        || !role_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(ContractValidationError::new(
            "role_id",
            "must contain stable lowercase role identifiers",
        ));
    }
    Ok(())
}

fn validate_target_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.bytes().any(|byte| {
            !(byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || byte == b'_'
                || byte == b'-'
                || byte == b'.')
        })
    {
        return Err(ContractValidationError::new(
            field,
            "must contain a bounded ASCII target identifier",
        ));
    }
    Ok(())
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0 || chars > max_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded visible text",
        ));
    }
    Ok(())
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ContractValidationError::new(
            field,
            "must contain non-zero lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_snapshot_maps_targets_to_roles_not_file_permissions() {
        let snapshot = ServerPolicySnapshot {
            schema_version: SERVER_POLICY_SCHEMA_VERSION,
            workspace_id: "1".repeat(32),
            policy_generation: 1,
            roles: default_server_roles(),
            visibility_rules: vec![ServerVisibilityRule {
                target: ServerVisibilityTarget {
                    kind: ServerVisibilityTargetKind::ResourceFolder,
                    target_id: "folder.novels".to_owned(),
                },
                allowed_role_ids: vec![SERVER_ROLE_MEMBER_ID.to_owned()],
            }],
        };
        snapshot.validate().expect("valid policy");
        let json = serde_json::to_string(&snapshot).expect("json");
        assert!(!json.contains("windows_acl"));
        assert!(!json.contains("absolute_path"));
    }

    #[test]
    fn system_roles_are_not_deletable() {
        let request = ServerPolicyUpdateRequest {
            workspace_id: "1".repeat(32),
            actor_person_id: "2".repeat(64),
            actor_device_id: "3".repeat(32),
            expected_policy_generation: 1,
            role_upserts: Vec::new(),
            role_deletes: vec![SERVER_ROLE_MEMBER_ID.to_owned()],
            visibility_upserts: Vec::new(),
            visibility_deletes: Vec::new(),
            updated_at_unix_ms: 100,
        };
        assert!(request.validate().is_err());
    }
}
