use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, validation::validate_identifier};

pub const SERVER_AUTHORIZATION_SCHEMA_VERSION: u16 = 1;
pub const SERVER_AUTHORIZATION_MAX_GRANTS: usize = 512;
pub const SERVER_AUTHORIZATION_MAX_FILE_RULES: usize = 512;
pub const SERVER_AUTHORIZATION_MAX_OVERWRITE_MEMBERS: usize = 256;
pub const SERVER_AUTHORIZATION_MODIFY: &str = "server.authorization.modify";
pub const SERVER_AUTHORIZATION_MANAGE_OPERATION: &str = "server.authorization.manage";
pub const SERVER_RESOURCE_MANAGE: &str = "module:system.resource_manager:manage";
pub const SERVER_FORUM_MANAGE: &str = "module:server.forum:manage";
pub const SERVER_TRANSFER_VIEW_OWNER: &str = "module:system.download_center:view_owner";
pub const SERVER_AUTHORIZATION_CORE_GROUP: &str = "core_administrator";
pub const SERVER_AUTHORIZATION_ADMIN_GROUP: &str = "administrator";
pub const SERVER_AUTHORIZATION_USER_GROUP: &str = "member";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerFileAction {
    List,
    ReadPreview,
    Download,
    CreateFile,
    ModifyExisting,
    Mkdir,
    Delete,
    MoveRename,
}

/// A missing grant is not an explicit ancestor restriction. Directory
/// projection may skip the former, but never the latter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerFileActionDecision {
    Allow,
    NoGrant,
    ExplicitDeny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerPermissionGrant {
    pub permission_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub definition_version: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub security_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerFileAuthorizationRule {
    pub rule_id: String,
    pub root_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub root_security_generation: u64,
    pub directory_anchor: String,
    pub include_descendants: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub definition_version: u64,
    pub allow: Vec<ServerFileAction>,
    pub deny: Vec<ServerFileAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationSnapshot {
    pub schema_version: u16,
    pub grants: Vec<ServerPermissionGrant>,
    pub file_rules: Vec<ServerFileAuthorizationRule>,
}

impl Default for ServerAuthorizationSnapshot {
    fn default() -> Self {
        Self {
            schema_version: SERVER_AUTHORIZATION_SCHEMA_VERSION,
            grants: vec![],
            file_rules: vec![],
        }
    }
}

impl ServerAuthorizationSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != SERVER_AUTHORIZATION_SCHEMA_VERSION
            || self.grants.len() > SERVER_AUTHORIZATION_MAX_GRANTS
            || self.file_rules.len() > SERVER_AUTHORIZATION_MAX_FILE_RULES
        {
            return Err(invalid("snapshot"));
        }
        let mut ids = BTreeSet::new();
        for grant in &self.grants {
            validate_identifier("permission_id", &grant.permission_id)?;
            if !ids.insert(&grant.permission_id)
                || grant.definition_version == 0
                || grant.security_epoch == 0
            {
                return Err(invalid("grants"));
            }
        }
        let mut ids = BTreeSet::new();
        for rule in &self.file_rules {
            for (field, value) in [
                ("rule_id", &rule.rule_id),
                ("root_id", &rule.root_id),
                ("directory_anchor", &rule.directory_anchor),
            ] {
                validate_identifier(field, value)?;
            }
            let allow: BTreeSet<_> = rule.allow.iter().collect();
            let deny: BTreeSet<_> = rule.deny.iter().collect();
            if !ids.insert(&rule.rule_id)
                || rule.root_security_generation == 0
                || rule.definition_version == 0
                || allow.len() != rule.allow.len()
                || deny.len() != rule.deny.len()
                || !allow.is_disjoint(&deny)
            {
                return Err(invalid("file_rules"));
            }
        }
        Ok(())
    }

    pub fn has_authorization_modify(&self) -> bool {
        self.grants
            .iter()
            .any(|grant| grant.permission_id == SERVER_AUTHORIZATION_MODIFY)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationGroup {
    pub group_id: String,
    pub display_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub template_revision: u64,
    pub template: ServerAuthorizationSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerAuthorizationCopyKind {
    Join,
    Transfer,
    ManualOverwrite,
    PersonalEdit,
    Migration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationCopyOrigin {
    pub kind: ServerAuthorizationCopyKind,
    pub group_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub template_revision: u64,
    pub operation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerMemberAuthorization {
    pub member_id: String,
    pub group_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub snapshot: ServerAuthorizationSnapshot,
    pub copy_origin: ServerAuthorizationCopyOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationMemberRevision {
    pub member_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationOverwritePreview {
    pub preview_id: String,
    pub group_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub group_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub template_revision: u64,
    pub template: ServerAuthorizationSnapshot,
    pub members: Vec<ServerAuthorizationMemberRevision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerAuthorizationMutation {
    CreateGroup {
        group_id: String,
        display_name: String,
        template: ServerAuthorizationSnapshot,
    },
    RenameGroup {
        group_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        display_name: String,
    },
    SaveTemplate {
        group_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_template_revision: u64,
        template: ServerAuthorizationSnapshot,
    },
    DeleteGroup {
        group_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
    },
    JoinMember {
        member_id: String,
        group_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_template_revision: u64,
    },
    TransferMember {
        member_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        group_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_template_revision: u64,
    },
    EditMember {
        member_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        snapshot: ServerAuthorizationSnapshot,
    },
    CommitOverwrite {
        preview_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationWriteRequest {
    pub operation_id: String,
    pub trace_id: String,
    pub mutation: ServerAuthorizationMutation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationWriteReceipt {
    pub operation_id: String,
    pub changed: bool,
    pub members: Vec<ServerAuthorizationMemberRevision>,
    pub group: Option<ServerAuthorizationGroup>,
}

fn invalid(field: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, "has invalid authorization shape")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationMigrationMapping {
    pub member_id: String,
    pub group_id: String,
    pub snapshot: ServerAuthorizationSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationForumExposure {
    pub board_id: String,
    pub display_name: String,
    pub legacy_allowed_role_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub visible_thread_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationMigrationPlan {
    pub members: Vec<ServerAuthorizationMigrationMapping>,
    pub legacy_member_ids: Vec<String>,
    pub groups: Vec<ServerAuthorizationGroup>,
    pub forum_exposure: Vec<ServerAuthorizationForumExposure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationPermissionEntry {
    pub permission_id: String,
    pub display_name: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub definition_version: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub security_epoch: u64,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationManagedMember {
    pub member_id: String,
    pub display_name: String,
    pub status: crate::ServerMemberStatus,
    pub authorization: Option<ServerMemberAuthorization>,
    pub devices: Vec<crate::ServerMemberDeviceSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAuthorizationManagementSnapshot {
    pub schema_version: u16,
    pub workspace_id: String,
    pub initialized: bool,
    pub active: bool,
    pub local_owner: bool,
    pub groups: Vec<ServerAuthorizationGroup>,
    pub members: Vec<ServerAuthorizationManagedMember>,
    pub permissions: Vec<ServerAuthorizationPermissionEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerAuthorizationManagementRequest {
    Snapshot,
    OperationReceipt {
        operation_id: String,
    },
    Initialize {
        operation_id: String,
        trace_id: String,
    },
    Write {
        request: ServerAuthorizationWriteRequest,
    },
    PreviewOverwrite {
        group_id: String,
        preview_id: String,
    },
    MigrationDryRun {
        mappings: Vec<ServerAuthorizationMigrationMapping>,
    },
    ActivateMigration {
        plan: ServerAuthorizationMigrationPlan,
        operation_id: String,
        trace_id: String,
    },
    SetMemberStatus {
        member_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        expected_status: crate::ServerMemberStatus,
        status: crate::ServerMemberStatus,
        operation_id: String,
        trace_id: String,
    },
    RevokeMemberDevice {
        member_id: String,
        device_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        operation_id: String,
        trace_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerAuthorizationManagementResponse {
    Snapshot {
        snapshot: ServerAuthorizationManagementSnapshot,
    },
    Receipt {
        receipt: ServerAuthorizationWriteReceipt,
    },
    OperationReceipt {
        operation_id: String,
        receipt: Option<ServerAuthorizationWriteReceipt>,
    },
    OverwritePreview {
        preview: ServerAuthorizationOverwritePreview,
    },
    MigrationPlan {
        plan: ServerAuthorizationMigrationPlan,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceServerAuthorizationManageRequest {
    pub workspace_id: String,
    pub request: ServerAuthorizationManagementRequest,
}

impl WorkspaceServerAuthorizationManageRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        if matches!(
            self.request,
            ServerAuthorizationManagementRequest::Initialize { .. }
                | ServerAuthorizationManagementRequest::MigrationDryRun { .. }
                | ServerAuthorizationManagementRequest::ActivateMigration { .. }
        ) {
            return Err(invalid("request"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_authorization_rejects_duplicate_and_unknown_actions() {
        let grant = ServerPermissionGrant {
            permission_id: SERVER_RESOURCE_MANAGE.into(),
            definition_version: 1,
            security_epoch: 1,
        };
        let mut snapshot = ServerAuthorizationSnapshot::default();
        snapshot.grants = vec![grant.clone(), grant];
        assert!(snapshot.validate().is_err());
        assert!(serde_json::from_str::<ServerFileAction>("\"execute\"").is_err());
        assert!(
            serde_json::from_str::<ServerAuthorizationSnapshot>(
                r#"{"schema_version":1,"grants":[],"file_rules":[],"owner":true}"#
            )
            .is_err()
        );
    }
}
